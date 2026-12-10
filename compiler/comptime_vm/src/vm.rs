//! Unified Two-Tier Direct `ComptimeVm`:
//! - **Tier 0** direct `&BodyIr` interpreter (`eval_body_tier0`) — zero compile latency.
//! - **Tier 1** compact 32-bit `ComptimeBytecode` register VM (`eval_body_tier1`) — cached once
//!   per `DeclId` across threads.
//! - Shared semantic op kernel (`ops_kernel.rs`), flat unit-local `ComptimeSlots` (zero
//!   comptime pointers, zero `Arc<Mutex<_>>`, zero runtime `Copy`/`Clone` requirements),
//!   cross-thread `SemanticPool` `MemoizedCall` with transitive `DepGraph` replay, direct
//!   `meta.*` reflection, transactional `StagedSynthDefs`, and CMTT `CodeStore`.

use std::sync::Arc;

use body_ir::{
    ArgumentPassing, BitSelection, BodyFlags, BodyIr, BuildNominalKind, ExprId, ExprView, FloatOp,
    FunctionPhase, IntegerOp, LocalFlags, LocalIdx, MatchArmRef, NfArgView, RawOp, TypeUnaryOp,
    UnaryConvOp,
};
use fcu::{AnalUnit, DeclFlags, Dependee};
use rustc_hash::FxHashMap;
use semantic_pool::{
    BigIntData, DeclId, MetaId, OptDeclId, ParamSpec, SemanticPool, SymId, TermData, TermId,
    TermKey, TypeRef,
};
use smallvec::SmallVec;

use crate::bytecode::{
    ComptimeBytecode, bc_op, compile_body_ir, decode_a, decode_b, decode_dst, decode_imm16,
    decode_op, read_wide_reg_list, unpack_wide_abc,
};
use crate::cmtt::{CodeStore, validate_runtime_interface};
use crate::cont::{
    BytecodeActivation, HostObserve, HostReply, HostRequest, ResumeAction, SuspendedVmFrame,
    VmStepOutcome,
};
use crate::error::{
    DiagnosticSeverity, EmittedDiagnostic, ImplicitCallSite, VmBudget, VmError, VmResult,
};
use crate::memo::{is_memo_eligible, lookup_pure_memo, publish_pure_memo};
use crate::ops_kernel::{
    eval_bit_concat, eval_bit_eq, eval_bit_index, eval_bit_replace, eval_bit_slice,
    eval_bit_window, eval_error_convert, eval_field_read, eval_float_binary, eval_float_neg,
    eval_function_type, eval_int_binary, eval_int_neg, eval_list_concat, eval_match_plan_dag,
    eval_named_field_read, eval_normal_form_type, eval_optional_absent, eval_optional_present,
    eval_pending_num, eval_scalar_cmp, eval_scalar_eq, eval_tuple_append, eval_type_equal,
    eval_type_list_index, eval_type_unary, eval_unary_conv, extract_message_text, match_pattern,
    parse_build_enum_packet, parse_build_newtype_packet, parse_build_struct_packet,
    reject_pointer_op,
};
use crate::reflection::{
    eval_enum_structure, eval_field_type, eval_implicit_query, eval_object_edit, eval_object_query,
    eval_reflect_unary, eval_text_query, eval_type_has_field, eval_type_kind, eval_type_layout,
    eval_type_qualified, eval_variant_field_type, nominal_or_record_fields, term_to_usize,
};
use crate::slots::{
    CellState, ComptimeSlots, FieldPathSeg, FreezeMode, SlotCellId, SlotsCheckpoint,
};
use crate::synth::{StagedSynthDefs, SynthDeclKind, is_staged_decl};
use crate::value::{SlotRefId, VmVal, VmValTag};
use crate::world::ComptimeHost;

/// Store tag distinguishing VM-local live closures stored via `TermKey::ValStoreHandle`.
pub const CLOSURE_STORE_TAG: u64 = 0x434C_4F53_5552_455F;

/// Well-known intrinsic operation IDs for in-place comptime list/slot operations.
pub mod comptime_intrinsic {
    pub const LIST_PUSH: u32 = 1;

    pub const LIST_POP: u32 = 2;

    pub const LIST_LEN: u32 = 3;

    pub const LIST_SET: u32 = 4;

    pub const TYPE_SIZE_OF: u32 = 101;

    pub const TYPE_ALIGN_OF: u32 = 102;

    pub const TYPE_STRIDE_OF: u32 = 103;

    pub const TYPE_BIT_WIDTH_OF: u32 = 104;

    pub const TYPE_FIELD_OFFSET_OF: u32 = 105;

    pub const TYPE_VARIANT_TAG_OFFSET_OF: u32 = 106;

    pub const TYPE_HAS_NICHE: u32 = 107;

    pub const TYPE_NEEDS_DROP: u32 = 108;

    pub const TYPE_OF: u32 = 109;

    /// Suspendable host observation: query an active unit-local `MetaId` (`input 0 = meta_id`).
    pub const HOST_OBSERVE_INFER_VAR: u32 = 201;

    /// Suspendable host observation: query a clause/type-input slot (`input 0 = slot` or `(call_site, slot[, label])`).
    pub const HOST_OBSERVE_TYPE_INPUT: u32 = 202;

    /// Suspendable host observation: query a trait obligation (`(trait_decl, subject[, member])`).
    pub const HOST_OBSERVE_TRAIT_OBLIGATION: u32 = 203;

    /// Suspendable host observation: query a pending declaration (`input 0 = decl_id`).
    pub const HOST_OBSERVE_PENDING_DECL: u32 = 204;

    /// Suspendable host observation: query a local slot's inferred type/value (`input 0 = local_idx`).
    pub const HOST_OBSERVE_LOCAL_VALUE: u32 = 205;

    /// Suspendable host observation: extensible custom query (`(tag[, payload])`).
    pub const HOST_OBSERVE_CUSTOM: u32 = 206;

    #[inline]
    pub const fn is_host_observe(op_id: u32) -> bool {
        matches!(
            op_id,
            HOST_OBSERVE_INFER_VAR
                | HOST_OBSERVE_TYPE_INPUT
                | HOST_OBSERVE_TRAIT_OBLIGATION
                | HOST_OBSERVE_PENDING_DECL
                | HOST_OBSERVE_LOCAL_VALUE
                | HOST_OBSERVE_CUSTOM
        )
    }
}

/// Controls Tier-0 vs Tier-1 execution strategy (used for production auto-promotion
/// and for strict Tier-0 vs Tier-1 parity testing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionTier {
    /// Default: Tier 0 for one-shot/acyclic bodies; promotes to Tier 1 when
    /// `BodyFlags::HAS_LOOPS` is set or `call_count >= tier1_threshold`.
    Auto { tier1_threshold: u32 },
    /// Always run Tier-0 direct `&BodyIr` interpreter.
    Tier0Only,
    /// Always compile and run Tier-1 compact 32-bit `ComptimeBytecode`.
    Tier1Only,
}

impl Default for ExecutionTier {
    fn default() -> Self {
        Self::Auto { tier1_threshold: 2 }
    }
}

/// Binding of a single `LocalIdx` inside an active [`VmFrame`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum LocalBinding {
    Val(VmVal),
    Cell(SlotCellId),
}

/// Active call frame shared by Tier 0 and Tier 1.
#[derive(Clone, Debug)]
pub(crate) struct VmFrame {
    locals: Vec<LocalBinding>,
    frame_depth: u16,
    slots_cp: SlotsCheckpoint,
}

/// Control-flow transfer signal inside Tier-0 evaluation.
#[derive(Clone, Copy, Debug)]
enum EvalFlow {
    Value(VmVal),
    Break(LocalIdx),
    Continue(LocalIdx),
    Return(VmVal),
}

/// Live comptime closure value captured during evaluation.
#[derive(Clone, Debug)]
pub(crate) struct LiveClosure {
    source_body: Arc<BodyIr>,
    body_expr: ExprId,
    parameters: SmallVec<[LocalIdx; 4]>,
    captures: SmallVec<[(LocalIdx, VmVal); 4]>,
}

/// Active algebraic effect handler installed by `Op::EffectHandle`.
#[derive(Clone, Debug)]
pub(crate) struct ActiveEffectHandler {
    source_body: Arc<BodyIr>,
    op_decl: DeclId,
    arms: SmallVec<[MatchArmRef; 4]>,
    /// Snapshot of enclosing frame locals visible to the handler arms.
    enclosing_locals: Vec<LocalBinding>,
}

/// Unified Direct Comptime VM (`03-body-ir-and-comptime.md` §三.4).
///
/// Operates directly on `ComptimeHost` (`Fcu` + `PerThread<'fcu>`), `SemanticPool`, and
/// `BodyIr` with ZERO `nir::Package` construction.
pub struct ComptimeVm<'a, H: ComptimeHost + ?Sized> {
    pub host: &'a mut H,
    pub owner_unit: AnalUnit,
    pub budget: VmBudget,
    pub slots: ComptimeSlots,
    pub staged_synth: &'a mut StagedSynthDefs,
    pub diagnostics: &'a mut Vec<EmittedDiagnostic>,
    pub code_store: CodeStore,
    pub implicit_call_site: Option<ImplicitCallSite>,
    pub tier: ExecutionTier,

    frames: Vec<VmFrame>,
    closures: Vec<LiveClosure>,
    effect_handlers: Vec<ActiveEffectHandler>,
    call_counts: FxHashMap<DeclId, u32>,
    /// Tracks whether the current evaluation remains pure & eligible for `MemoizedCall`.
    allow_memoize: bool,
    /// Tracks whether the current evaluation touched target-dependent layout / `usize`/`isize`.
    target_sensitive: bool,
    /// Collected `Dependee`s for nested memoized calls.
    recorded_deps_stack: Vec<Vec<Dependee>>,
}

impl<'a, H: ComptimeHost + ?Sized> ComptimeVm<'a, H> {
    pub fn new(
        host: &'a mut H,
        owner_unit: AnalUnit,
        budget: VmBudget,
        staged_synth: &'a mut StagedSynthDefs,
        diagnostics: &'a mut Vec<EmittedDiagnostic>,
    ) -> Self {
        Self {
            host,
            owner_unit,
            budget,
            slots: ComptimeSlots::new(),
            staged_synth,
            diagnostics,
            code_store: CodeStore::new(),
            implicit_call_site: None,
            tier: ExecutionTier::default(),
            frames: Vec::new(),
            closures: Vec::new(),
            effect_handlers: Vec::new(),
            call_counts: FxHashMap::default(),
            allow_memoize: true,
            target_sensitive: false,
            recorded_deps_stack: Vec::new(),
        }
    }

    pub fn with_tier(mut self, tier: ExecutionTier) -> Self {
        self.tier = tier;
        self
    }

    pub fn with_implicit_call_site(mut self, site: ImplicitCallSite) -> Self {
        self.implicit_call_site = Some(site);
        self.allow_memoize = false;
        self
    }

    #[inline]
    pub fn pool(&self) -> &SemanticPool {
        self.host.pool()
    }

    #[inline]
    pub fn is_target_sensitive(&self) -> bool {
        self.target_sensitive
    }

    #[inline]
    pub fn is_memoize_allowed(&self) -> bool {
        self.allow_memoize
    }

    /// Strict freeze boundary converting a [`VmVal`] to an immutable [`TermId`].
    pub fn freeze_to_term(&mut self, val: VmVal, mode: FreezeMode) -> VmResult<TermId> {
        let tid = self.host.tid();
        let pool = self.host.pool();
        self.slots.freeze_to_term(pool, tid, val, mode)
    }

    /// Evaluate a `BodyIr` with explicit argument `VmVal`s according to `self.tier`,
    /// returning the frozen closed `TermId`.
    pub fn eval_body(&mut self, body: &Arc<BodyIr>, args: &[VmVal]) -> VmResult<TermId> {
        let val = self.eval_body_val(body, args)?;
        self.freeze_to_term(val, FreezeMode::StrictClosed)
    }

    /// Evaluate a `BodyIr` and return its raw [`VmVal`] (preserving `Code` or `SlotRef` if
    /// needed by CMTT or reference-returning helpers; callers crossing a `TermId` boundary MUST
    /// call [`Self::freeze_to_term`]).
    pub fn eval_body_val(&mut self, body: &Arc<BodyIr>, args: &[VmVal]) -> VmResult<VmVal> {
        let use_tier1 = match self.tier {
            ExecutionTier::Tier0Only => false,
            ExecutionTier::Tier1Only => true,
            ExecutionTier::Auto { tier1_threshold } => {
                body.header.flags.contains(BodyFlags::HAS_LOOPS) || tier1_threshold == 0
            }
        };
        if use_tier1 {
            let tid = self.host.tid();
            let bc = compile_body_ir(Arc::clone(body), self.host.pool(), tid)?;
            self.exec_bytecode_val(&bc, args)
        } else {
            self.eval_body_tier0_val(body, args)
        }
    }

    /// Explicitly evaluate a `BodyIr` using **Tier 0** (direct `&BodyIr` interpreter).
    pub fn eval_body_tier0(&mut self, body: &Arc<BodyIr>, args: &[VmVal]) -> VmResult<TermId> {
        let val = self.eval_body_tier0_val(body, args)?;
        self.freeze_to_term(val, FreezeMode::StrictClosed)
    }

    /// Explicitly evaluate a compiled [`ComptimeBytecode`] using **Tier 1** (compact 32-bit VM).
    pub fn eval_body_tier1(&mut self, bc: &ComptimeBytecode, args: &[VmVal]) -> VmResult<TermId> {
        let val = self.exec_bytecode_val(bc, args)?;
        self.freeze_to_term(val, FreezeMode::StrictClosed)
    }

    // ── Suspendable Continuation Execution (`HostRequest` / `HostReply`) ────

    /// Evaluate a `BodyIr` with full suspension/resumption support, freezing the completed
    /// result to a closed [`TermId`].
    ///
    /// If comptime evaluation encounters an unresolved host dependency (inference variable,
    /// sibling type-input, trait obligation, or pending declaration), returns
    /// [`VmStepOutcome::Suspended`] capturing the full call stack, registers, and `ComptimeSlots`
    /// without restarting or re-executing earlier side effects!
    pub fn eval_body_step(
        &mut self,
        body: &Arc<BodyIr>,
        args: &[VmVal],
    ) -> VmResult<VmStepOutcome<TermId>> {
        match self.eval_body_val_step(body, args)? {
            VmStepOutcome::Completed(val) => {
                let term = self.freeze_to_term(val, FreezeMode::StrictClosed)?;
                Ok(VmStepOutcome::Completed(term))
            }
            VmStepOutcome::Suspended { frame, request } => {
                Ok(VmStepOutcome::Suspended { frame, request })
            }
        }
    }

    /// Evaluate a `BodyIr` with full suspension/resumption support, returning raw [`VmVal`].
    pub fn eval_body_val_step(
        &mut self,
        body: &Arc<BodyIr>,
        args: &[VmVal],
    ) -> VmResult<VmStepOutcome<VmVal>> {
        let tid = self.host.tid();
        let bc = Arc::new(compile_body_ir(Arc::clone(body), self.host.pool(), tid)?);
        self.push_frame(body, args)?;
        let activation = BytecodeActivation {
            regs: vec![VmVal::UNINIT; bc.reg_count as usize],
            bytecode: bc,
            pc: 0,
            return_dst: 0,
            callee_decl: None,
        };
        self.step_bytecode_activations(vec![activation], 0)
    }

    /// Invoke a `comptime fn` declaration with full suspension/resumption support.
    pub fn call_decl_step(
        &mut self,
        decl: DeclId,
        args: &[VmVal],
    ) -> VmResult<VmStepOutcome<TermId>> {
        match self.call_decl_val_step(decl, args)? {
            VmStepOutcome::Completed(val) => {
                let term = self.freeze_to_term(val, FreezeMode::StrictClosed)?;
                Ok(VmStepOutcome::Completed(term))
            }
            VmStepOutcome::Suspended { frame, request } => {
                Ok(VmStepOutcome::Suspended { frame, request })
            }
        }
    }

    /// Invoke a `comptime fn` declaration with full suspension/resumption support, returning raw [`VmVal`].
    pub fn call_decl_val_step(
        &mut self,
        decl: DeclId,
        args: &[VmVal],
    ) -> VmResult<VmStepOutcome<VmVal>> {
        let body = match self.host.ensure_comptime_body(decl) {
            Ok(b) => b,
            Err(VmError::Suspended(req)) => {
                // Build a minimal 1-instruction trampoline calling `decl`? Or let host retry directly:
                // Synthesize a single-call body so resuming with `Ready` retries `decl` transparently.
                let mut builder = body_ir::BodyIrBuilder::new(
                    body_ir::AnalUnitId(self.owner_unit.pack_u64()),
                    decl,
                    FunctionPhase::Comptime,
                    body_ir::SafetyLevel::Safe,
                    body_ir::ContractBoundary::Private,
                    body_ir::SourceRange::DUMMY,
                );
                let mut arg_exprs: SmallVec<[ExprId; 8]> = SmallVec::with_capacity(args.len());
                for (idx, _) in args.iter().enumerate() {
                    let loc = builder.push_param(
                        TypeRef::from_closed(TermId::ANY_TYPE),
                        fcu::OptSymId::NONE,
                        false,
                    );
                    debug_assert_eq!(loc.index(), idx);
                    arg_exprs.push(builder.emit_local(
                        loc,
                        TypeRef::from_closed(TermId::ANY_TYPE),
                        body_ir::SourceRange::DUMMY,
                    ));
                }
                let callee = builder.emit_function(
                    decl,
                    TypeRef::from_closed(TermId::ANY_TYPE),
                    body_ir::SourceRange::DUMMY,
                );
                let call = builder.emit_call_simple(
                    callee,
                    &arg_exprs,
                    TypeRef::from_closed(TermId::ANY_TYPE),
                    body_ir::SourceRange::DUMMY,
                );
                let trampoline = Arc::new(builder.finish(call));
                let tid = self.host.tid();
                let bc = Arc::new(compile_body_ir(
                    Arc::clone(&trampoline),
                    self.host.pool(),
                    tid,
                )?);
                self.push_frame(&trampoline, args)?;
                let activation = BytecodeActivation {
                    regs: vec![VmVal::UNINIT; bc.reg_count as usize],
                    bytecode: bc,
                    pc: 0,
                    return_dst: 0,
                    callee_decl: Some(decl),
                };
                let frame = self.capture_suspended_frame(
                    vec![activation],
                    ResumeAction::RetryInstruction {
                        inst_pc: 0,
                        dst: None,
                    },
                    1,
                );
                return Ok(VmStepOutcome::Suspended {
                    frame,
                    request: *req,
                });
            }
            Err(e) => return Err(e),
        };
        let tid = self.host.tid();
        let bc = if let Some(cache) = self.host.bytecode_cache() {
            cache.get_or_compile(decl, &body, self.host.pool(), tid)?
        } else {
            Arc::new(compile_body_ir(Arc::clone(&body), self.host.pool(), tid)?)
        };
        self.push_frame(&body, args)?;
        let activation = BytecodeActivation {
            regs: vec![VmVal::UNINIT; bc.reg_count as usize],
            bytecode: bc,
            pc: 0,
            return_dst: 0,
            callee_decl: Some(decl),
        };
        self.step_bytecode_activations(vec![activation], 0)
    }

    /// Resume a previously [`SuspendedVmFrame`] with `reply`, continuing from the exact suspended
    /// instruction without re-executing earlier side effects!
    pub fn resume_step(
        &mut self,
        frame: SuspendedVmFrame,
        reply: HostReply,
    ) -> VmResult<VmStepOutcome<TermId>> {
        match self.resume_val_step(frame, reply)? {
            VmStepOutcome::Completed(val) => {
                let term = self.freeze_to_term(val, FreezeMode::StrictClosed)?;
                Ok(VmStepOutcome::Completed(term))
            }
            VmStepOutcome::Suspended { frame, request } => {
                Ok(VmStepOutcome::Suspended { frame, request })
            }
        }
    }

    /// Resume a previously [`SuspendedVmFrame`] with `reply`, returning raw [`VmVal`].
    pub fn resume_val_step(
        &mut self,
        mut frame: SuspendedVmFrame,
        reply: HostReply,
    ) -> VmResult<VmStepOutcome<VmVal>> {
        if let HostReply::Failed(err) = reply {
            return Err(err);
        }
        if frame.activations.is_empty() {
            return Err(VmError::InvalidOperation(
                "cannot resume empty SuspendedVmFrame".into(),
            ));
        }

        // Restore full VM state captured at suspension (zero re-execution of prefix!).
        self.frames = frame.frames;
        self.slots = frame.slots;
        self.budget = frame.budget;
        self.code_store = frame.code_store;
        self.closures = frame.closures;
        self.effect_handlers = frame.effect_handlers;
        self.allow_memoize = frame.allow_memoize;
        self.target_sensitive = frame.target_sensitive;

        let top = frame.activations.last_mut().expect("non-empty activations");
        match frame.resume_action {
            ResumeAction::DeliverToReg { dst } => match reply {
                HostReply::Term(t) => top.regs[dst] = VmVal::term(t),
                HostReply::Val(v) => top.regs[dst] = v,
                HostReply::Decl(d) => {
                    let tid = self.host.tid();
                    let fn_t = self
                        .pool()
                        .intern_term(tid, &TermKey::ValFunction { decl: d, args: &[] });
                    top.regs[dst] = VmVal::term(fn_t);
                }
                HostReply::Ready => {
                    // Re-run the `HOST_OBSERVE` instruction so it queries the now-ready host.
                    top.pc = top.pc.saturating_sub(1);
                }
                HostReply::Failed(_) => unreachable!(),
            },
            ResumeAction::RetryInstruction { inst_pc, dst } => match (reply, dst) {
                (HostReply::Term(t), Some(d)) => {
                    top.regs[d] = VmVal::term(t);
                    top.pc = inst_pc + 1;
                }
                (HostReply::Val(v), Some(d)) => {
                    top.regs[d] = v;
                    top.pc = inst_pc + 1;
                }
                (HostReply::Decl(decl), Some(d)) => {
                    let tid = self.host.tid();
                    let fn_t = self
                        .pool()
                        .intern_term(tid, &TermKey::ValFunction { decl, args: &[] });
                    top.regs[d] = VmVal::term(fn_t);
                    top.pc = inst_pc + 1;
                }
                _ => {
                    top.pc = inst_pc;
                }
            },
        }

        self.step_bytecode_activations(frame.activations, frame.suspend_count)
    }

    /// Call a `comptime fn` declaration by `DeclId` with automatic `PerThread::ensure_comptime_body`,
    /// `DepGraph` edge tracking, Tier-0/Tier-1 dispatch, and `SemanticPool` `MemoizedCall` caching!
    pub fn call_decl(&mut self, decl: DeclId, args: &[VmVal]) -> VmResult<TermId> {
        let val = self.call_decl_val(decl, args)?;
        self.freeze_to_term(val, FreezeMode::StrictClosed)
    }

    /// Call a `comptime fn` declaration by `DeclId`, returning raw [`VmVal`] (supports
    /// `ComptimeReference*` arguments and CMTT `Code` returns).
    pub fn call_decl_val(&mut self, decl: DeclId, args: &[VmVal]) -> VmResult<VmVal> {
        // Check if `decl` is a `const` rather than a callable function.
        if let Ok(meta) = self.host.ensure_decl_meta(decl) {
            if meta.kind == fcu::DeclKind::Const {
                let cval = self.host.ensure_const_val(decl)?;
                if !args.is_empty() {
                    if let TermData::ValFunction {
                        decl: fn_decl,
                        args: bound_args,
                    } = self.pool().view(cval.val)
                    {
                        let bargs: SmallVec<[TermId; 4]> = bound_args.into_iter().collect();
                        if fn_decl == decl {
                            if let Some(&first) = bargs.first() {
                                if let TermData::ValSymbol(bsym) = self.pool().view(first) {
                                    let bname = self.pool().sym_str(bsym).to_string();
                                    let mut frozen_args: SmallVec<[TermId; 8]> =
                                        SmallVec::with_capacity(args.len());
                                    for &a in args {
                                        frozen_args.push(
                                            self.freeze_to_term(a, FreezeMode::MaterializeClosed)?,
                                        );
                                    }
                                    let mut sig_cur = cval.ty;
                                    let ret_ty = loop {
                                        match self.pool().view(sig_cur) {
                                            TermData::ComptimeFunction(i)
                                            | TermData::PureFunction(i)
                                            | TermData::UnsafeFunction(i)
                                            | TermData::NormalFormFunction { inner: i, .. } => {
                                                sig_cur = i
                                            }
                                            TermData::Function { result, .. } => break result,
                                            _ => break TermId::ANY_TYPE,
                                        }
                                    };
                                    let res = self.eval_named_builtin_intrinsic(
                                        &bname,
                                        &frozen_args,
                                        ret_ty,
                                    )?;
                                    return Ok(VmVal::term(res));
                                }
                            }
                        } else {
                            return self.call_decl_val(fn_decl, args);
                        }
                    }
                }
                return Ok(VmVal::term(cval.val));
            }
        }

        let is_pure_comptime_decl = self
            .host
            .ensure_decl_meta(decl)
            .map(|m| {
                m.flags.contains(DeclFlags::IS_PURE) && m.flags.contains(DeclFlags::IS_COMPTIME)
            })
            .unwrap_or(false);

        // Extract closed `TermId`s if all arguments are closed `Term`s (no `SlotRef`/`Code`).
        let mut closed_args: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len());
        let mut all_closed = true;
        for &a in args {
            match a.tag {
                VmValTag::Term => closed_args.push(TermId(a.payload)),
                _ => {
                    all_closed = false;
                    break;
                }
            }
        }

        let can_try_memo = is_memo_eligible(
            is_pure_comptime_decl,
            all_closed,
            self.implicit_call_site.is_some(),
            self.allow_memoize,
        );

        // 1. Fast lock-free cross-thread `SemanticPool::get_memoized_call` probe!
        if can_try_memo {
            let host_tag = self.host.target_tag();
            let mut replayed_deps: SmallVec<[Dependee; 8]> = SmallVec::new();
            let hit = lookup_pure_memo(
                self.host.pool(),
                self.host.memo_dep_store(),
                &mut self.budget,
                decl,
                &closed_args,
                host_tag,
                0,
                |dep| replayed_deps.push(dep),
            )?;
            if let Some(result_term) = hit {
                for dep in replayed_deps {
                    self.record_dep(dep);
                }
                return Ok(VmVal::term(result_term));
            }
        }

        // 2. Load `BodyIr` on-demand via `ComptimeHost` (`pt.ensure_comptime_body`)
        //    or staged `PublishLocalDef` (falling back to template body + binding captures).
        let (body, staged_captures) = if is_staged_decl(decl) {
            let local_def = self
                .staged_synth
                .lookup_local(decl)
                .cloned()
                .ok_or(VmError::UnresolvedDecl(decl))?;
            let resolved_body = match local_def.body {
                Some(b) => b,
                None => self.host.ensure_comptime_body(local_def.template)?,
            };
            (resolved_body, local_def.captures)
        } else {
            (self.host.ensure_comptime_body(decl)?, Vec::new())
        };

        let body_is_pure_comptime = !is_staged_decl(decl)
            && (is_pure_comptime_decl
                || (body.header.phase() == Some(FunctionPhase::Comptime)
                    && body.header.flags.contains(BodyFlags::PURE)));
        let memo_eligible_body = is_memo_eligible(
            body_is_pure_comptime,
            all_closed,
            self.implicit_call_site.is_some(),
            self.allow_memoize,
        );

        // Re-check memo if purity came from `BodyFlags::PURE`.
        if memo_eligible_body && !can_try_memo {
            let host_tag = self.host.target_tag();
            let mut replayed_deps: SmallVec<[Dependee; 8]> = SmallVec::new();
            let hit = lookup_pure_memo(
                self.host.pool(),
                self.host.memo_dep_store(),
                &mut self.budget,
                decl,
                &closed_args,
                host_tag,
                0,
                |dep| replayed_deps.push(dep),
            )?;
            if let Some(result_term) = hit {
                for dep in replayed_deps {
                    self.record_dep(dep);
                }
                return Ok(VmVal::term(result_term));
            }
        }

        // Track call count and decide Tier 0 vs Tier 1.
        let count = self.call_counts.entry(decl).or_insert(0);
        *count = count.saturating_add(1);
        let call_count = *count;

        let use_tier1 = match self.tier {
            ExecutionTier::Tier0Only => false,
            ExecutionTier::Tier1Only => true,
            ExecutionTier::Auto { tier1_threshold } => {
                body.header.flags.contains(BodyFlags::HAS_LOOPS) || call_count >= tier1_threshold
            }
        };

        // Snapshot purity/target-sensitivity/steps/deps for memo publication.
        let outer_allow_memo = self.allow_memoize;
        let outer_target_sens = self.target_sensitive;
        let start_steps = self.budget.steps_spent;
        if memo_eligible_body {
            self.recorded_deps_stack
                .push(vec![Dependee::SrcBodyHash(decl)]);
        }

        let eval_res = if use_tier1 {
            let tid = self.host.tid();
            let bc = if !is_staged_decl(decl)
                && let Some(cache) = self.host.bytecode_cache()
            {
                cache.get_or_compile(decl, &body, self.host.pool(), tid)?
            } else {
                Arc::new(compile_body_ir(Arc::clone(&body), self.host.pool(), tid)?)
            };
            self.exec_bytecode_val_with_captures(&bc, args, &staged_captures)
        } else {
            self.eval_body_tier0_val_with_captures(&body, args, &staged_captures)
        };

        let collected_deps = if memo_eligible_body {
            self.recorded_deps_stack.pop().unwrap_or_default()
        } else {
            Vec::new()
        };

        // Propagate collected deps to any outer memoizing call.
        if let Some(parent_deps) = self.recorded_deps_stack.last_mut() {
            parent_deps.extend_from_slice(&collected_deps);
        }

        let call_allow_memo = self.allow_memoize;
        let call_target_sens = self.target_sensitive;
        self.allow_memoize = outer_allow_memo && call_allow_memo;
        self.target_sensitive = outer_target_sens || call_target_sens;

        let result_val = eval_res?;

        // 3. Publish pure result into cross-thread `SemanticPool::put_memoized_call`!
        if memo_eligible_body && call_allow_memo {
            if let Ok(closed_res) = self.freeze_to_term(result_val, FreezeMode::StrictClosed) {
                let steps = self.budget.steps_spent.saturating_sub(start_steps);
                let tid = self.host.tid();
                let host_tag = self.host.target_tag();
                publish_pure_memo(
                    self.host.pool(),
                    self.host.memo_dep_store(),
                    tid,
                    decl,
                    &closed_args,
                    call_target_sens,
                    host_tag,
                    0,
                    closed_res,
                    steps,
                    &collected_deps,
                );
            }
        }

        Ok(result_val)
    }

    #[inline]
    fn record_dep(&mut self, dep: Dependee) {
        if let Some(top) = self.recorded_deps_stack.last_mut() {
            top.push(dep);
        }
        self.host.record_dep(dep);
    }

    // ========================================================================
    // Frame Management & Local Access (No-Pointer ComptimeSlots Integration)
    // ========================================================================

    fn push_frame(&mut self, body: &BodyIr, args: &[VmVal]) -> VmResult<()> {
        self.budget.enter_call()?;
        let frame_depth = self.frames.len() as u16;
        let slots_cp = self.slots.checkpoint();
        let local_count = body.locals.len().max(args.len());
        let mut locals = vec![LocalBinding::Val(VmVal::UNINIT); local_count];

        for (i, &arg) in args.iter().enumerate() {
            let meta = body.locals.get(i).copied();
            let is_mut = meta.is_some_and(|m| m.flags.contains(LocalFlags::MUTABLE));
            match arg.tag {
                // Incoming `SlotRef` stays directly bound as a value-reference to caller's cell!
                VmValTag::SlotRef => {
                    locals[i] = LocalBinding::Val(arg);
                }
                VmValTag::Term if is_mut => {
                    let ty = meta.map_or(TypeRef::from_closed(TermId::ANY_TYPE), |m| m.ty);
                    let cell = self.slots.alloc_cell(
                        CellState::Frozen(TermId(arg.payload)),
                        ty,
                        frame_depth,
                        self.budget.max_slots,
                    )?;
                    locals[i] = LocalBinding::Cell(cell);
                }
                _ => {
                    locals[i] = LocalBinding::Val(arg);
                }
            }
        }

        self.frames.push(VmFrame {
            locals,
            frame_depth,
            slots_cp,
        });
        Ok(())
    }

    fn pop_frame(&mut self) {
        if let Some(frame) = self.frames.pop() {
            self.slots.rollback_frame(frame.slots_cp);
        }
        self.budget.exit_call();
    }

    fn ensure_local_capacity(&mut self, local: LocalIdx) {
        let frame = self.frames.last_mut().expect("active frame");
        let idx = local.index();
        if idx >= frame.locals.len() {
            frame
                .locals
                .resize(idx + 1, LocalBinding::Val(VmVal::UNINIT));
        }
    }

    /// Read a local variable by value (materializing `SlotCell` or `SlotRef` to a `TermId`).
    fn read_local_val(&mut self, local: LocalIdx) -> VmResult<VmVal> {
        let binding = {
            let frame = self.frames.last().expect("active frame");
            frame
                .locals
                .get(local.index())
                .copied()
                .ok_or(VmError::UninitLocal(local))?
        };
        match binding {
            LocalBinding::Val(v) => match v.tag {
                VmValTag::Uninit => Err(VmError::UninitLocal(local)),
                VmValTag::SlotRef => {
                    let tid = self.host.tid();
                    let pool = self.host.pool();
                    let term = self.slots.read_ref_term(pool, tid, SlotRefId(v.payload))?;
                    Ok(VmVal::term(term))
                }
                _ => Ok(v),
            },
            LocalBinding::Cell(cell_id) => {
                let tid = self.host.tid();
                let pool = self.host.pool();
                let term = self.slots.read_cell_term(pool, tid, cell_id, local)?;
                Ok(VmVal::term(term))
            }
        }
    }

    /// Obtain a [`SlotRefId`] pointing to `local` (promoting an immutable local cell lazily
    /// when passed via `ArgumentPassing::ComptimeReference*`, or forwarding an existing `SlotRef`!).
    fn borrow_local_as_ref(
        &mut self,
        body: &BodyIr,
        local: LocalIdx,
        rebind: bool,
    ) -> VmResult<SlotRefId> {
        self.ensure_local_capacity(local);
        let (binding, frame_depth) = {
            let frame = self.frames.last().expect("active frame");
            (frame.locals[local.index()], frame.frame_depth)
        };
        match binding {
            LocalBinding::Cell(cell_id) => Ok(self.slots.make_root_ref(cell_id, rebind)),
            LocalBinding::Val(v) => match v.tag {
                VmValTag::SlotRef => {
                    // Forward caller's SlotRef, tightening `rebind` permission if needed.
                    let existing = SlotRefId(v.payload);
                    let meta = self.slots.ref_meta(existing)?;
                    let effective_rebind = meta.rebind && rebind;
                    self.slots.project_ref(existing, &[], effective_rebind)
                }
                VmValTag::Term => {
                    let ty = body
                        .locals
                        .get(local.index())
                        .map_or(TypeRef::from_closed(TermId::ANY_TYPE), |m| m.ty);
                    let cell = self.slots.alloc_cell(
                        CellState::Frozen(TermId(v.payload)),
                        ty,
                        frame_depth,
                        self.budget.max_slots,
                    )?;
                    self.frames.last_mut().expect("active frame").locals[local.index()] =
                        LocalBinding::Cell(cell);
                    Ok(self.slots.make_root_ref(cell, rebind))
                }
                VmValTag::Uninit => Err(VmError::UninitLocal(local)),
                VmValTag::Code => Err(VmError::EscapedCodeHandle),
                VmValTag::AbstractParam => {
                    Err(VmError::AbstractParameterNotClosed(DeclId(v.payload)))
                }
            },
        }
    }

    /// Initialize a `let` local binding in the current frame.
    fn init_local(&mut self, body: &BodyIr, local: LocalIdx, val: VmVal) -> VmResult<()> {
        self.ensure_local_capacity(local);
        let meta = body.locals.get(local.index()).copied();
        let is_mut = meta.is_some_and(|m| m.flags.contains(LocalFlags::MUTABLE));
        let frame_depth = self.frames.last().expect("active frame").frame_depth;

        let binding = match val.tag {
            VmValTag::Term if is_mut => {
                let ty = meta.map_or(TypeRef::from_closed(TermId::ANY_TYPE), |m| m.ty);
                let cell = self.slots.alloc_cell(
                    CellState::Frozen(TermId(val.payload)),
                    ty,
                    frame_depth,
                    self.budget.max_slots,
                )?;
                LocalBinding::Cell(cell)
            }
            _ => LocalBinding::Val(val),
        };
        self.frames.last_mut().expect("active frame").locals[local.index()] = binding;
        Ok(())
    }

    /// Assign `value` to `local` (supporting both local `SlotCell` and incoming `SlotRef`
    /// with strict `rebind` permission enforcement!).
    fn assign_local(&mut self, body: &BodyIr, local: LocalIdx, val: VmVal) -> VmResult<()> {
        self.ensure_local_capacity(local);
        let term = self.freeze_to_term(val, FreezeMode::MaterializeClosed)?;
        let (binding, frame_depth) = {
            let frame = self.frames.last().expect("active frame");
            (frame.locals[local.index()], frame.frame_depth)
        };
        match binding {
            LocalBinding::Cell(cell_id) => self.slots.write_cell_term(cell_id, term),
            LocalBinding::Val(v) if v.tag == VmValTag::SlotRef => {
                let pool = self.host.pool();
                self.slots
                    .write_ref(pool, SlotRefId(v.payload), &[], term, local)
            }
            LocalBinding::Val(_) => {
                let ty = body
                    .locals
                    .get(local.index())
                    .map_or(TypeRef::from_closed(TermId::ANY_TYPE), |m| m.ty);
                let cell = self.slots.alloc_cell(
                    CellState::Frozen(term),
                    ty,
                    frame_depth,
                    self.budget.max_slots,
                )?;
                self.frames.last_mut().expect("active frame").locals[local.index()] =
                    LocalBinding::Cell(cell);
                Ok(())
            }
        }
    }

    /// Assign `value` to a nested field path `(root, fields)` in-place via `ComptimeSlots`!
    fn assign_place(
        &mut self,
        body: &BodyIr,
        root: LocalIdx,
        fields: &[FieldPathSeg],
        val: VmVal,
    ) -> VmResult<()> {
        if fields.is_empty() {
            return self.assign_local(body, root, val);
        }
        self.ensure_local_capacity(root);
        let term = self.freeze_to_term(val, FreezeMode::MaterializeClosed)?;
        let (binding, frame_depth) = {
            let frame = self.frames.last().expect("active frame");
            (frame.locals[root.index()], frame.frame_depth)
        };
        match binding {
            LocalBinding::Cell(cell_id) => {
                let pool = self.host.pool();
                self.slots.write_cell_path(pool, cell_id, fields, term)
            }
            LocalBinding::Val(v) if v.tag == VmValTag::SlotRef => {
                let pool = self.host.pool();
                self.slots
                    .write_ref(pool, SlotRefId(v.payload), fields, term, root)
            }
            LocalBinding::Val(v) if v.tag == VmValTag::Term => {
                let ty = body
                    .locals
                    .get(root.index())
                    .map_or(TypeRef::from_closed(TermId::ANY_TYPE), |m| m.ty);
                let cell = self.slots.alloc_cell(
                    CellState::Frozen(TermId(v.payload)),
                    ty,
                    frame_depth,
                    self.budget.max_slots,
                )?;
                self.frames.last_mut().expect("active frame").locals[root.index()] =
                    LocalBinding::Cell(cell);
                let pool = self.host.pool();
                self.slots.write_cell_path(pool, cell, fields, term)
            }
            _ => Err(VmError::UninitLocal(root)),
        }
    }

    /// Read a nested place `(root, fields)` as an immutable `TermId`.
    fn read_place_term(&mut self, root: LocalIdx, fields: &[FieldPathSeg]) -> VmResult<TermId> {
        let binding = {
            let frame = self.frames.last().expect("active frame");
            frame
                .locals
                .get(root.index())
                .copied()
                .ok_or(VmError::UninitLocal(root))?
        };
        let tid = self.host.tid();
        let pool = self.host.pool();
        match binding {
            LocalBinding::Cell(cell_id) => {
                if fields.is_empty() {
                    self.slots.read_cell_term(pool, tid, cell_id, root)
                } else {
                    self.slots.read_cell_path_term(pool, tid, cell_id, fields)
                }
            }
            LocalBinding::Val(v) if v.tag == VmValTag::SlotRef => {
                let mut cur = self.slots.read_ref_term(pool, tid, SlotRefId(v.payload))?;
                for &seg in fields {
                    cur = eval_field_read(pool, cur, seg.field_index, seg.owner_opt())?;
                }
                Ok(cur)
            }
            LocalBinding::Val(v) if v.tag == VmValTag::Term => {
                let mut cur = TermId(v.payload);
                for &seg in fields {
                    cur = eval_field_read(pool, cur, seg.field_index, seg.owner_opt())?;
                }
                Ok(cur)
            }
            _ => Err(VmError::UninitLocal(root)),
        }
    }

    // ========================================================================
    // TIER 0: Direct `&BodyIr` Interpreter (Zero Compile Latency)
    // ========================================================================

    fn eval_body_tier0_val(&mut self, body: &Arc<BodyIr>, args: &[VmVal]) -> VmResult<VmVal> {
        self.eval_body_tier0_val_with_captures(body, args, &[])
    }

    fn eval_body_tier0_val_with_captures(
        &mut self,
        body: &Arc<BodyIr>,
        args: &[VmVal],
        captures: &[(LocalIdx, TermId)],
    ) -> VmResult<VmVal> {
        self.push_frame(body, args)?;
        for &(loc, term) in captures {
            self.init_local(body, loc, VmVal::term(term))?;
        }
        let res = if body.root.is_none() {
            Ok(VmVal::UNIT)
        } else {
            match self.eval_expr_tier0(body, body.root)? {
                EvalFlow::Value(v) | EvalFlow::Return(v) => Ok(v),
                EvalFlow::Break(_) => Err(VmError::InvalidControlFlow("uncaught break")),
                EvalFlow::Continue(_) => Err(VmError::InvalidControlFlow("uncaught continue")),
            }
        };
        self.pop_frame();
        res
    }

    fn eval_expr_tier0(&mut self, body: &Arc<BodyIr>, expr: ExprId) -> VmResult<EvalFlow> {
        self.budget.charge(1)?;
        let raw_op = body.op(expr);
        if raw_op.is_runtime_pointer_op() {
            return Err(reject_pointer_op(raw_op));
        }

        match raw_op.0 {
            0x00..=0x11 => self.eval_tier0_lit(body, expr),
            0x12..=0x19 => self.eval_tier0_opt_err_eff(body, expr),
            0x1A..=0x2C => self.eval_tier0_control(body, expr),
            0x2D..=0x3E | 0x9B | 0x9C => self.eval_tier0_aggregates(body, expr),
            0x3F..=0x63 | 0x75 => self.eval_tier0_ops(body, expr),
            0x6B..=0x74 => self.eval_tier0_types(body, expr),
            0x76..=0x8F => self.eval_tier0_reflect_synth(body, expr),
            0x90..=0x9A => self.eval_tier0_spec_cmtt(body, expr),
            _ => Err(VmError::UnsupportedOp(raw_op)),
        }
    }

    #[inline(never)]
    fn eval_tier0_lit(&mut self, body: &Arc<BodyIr>, expr: ExprId) -> VmResult<EvalFlow> {
        let ty = body.ty(expr).core;
        let tid = self.host.tid();
        match body.expr_view(expr) {
            // --- A. Literals, locals, functions, frozen/staged values ---
            ExprView::Unit => Ok(EvalFlow::Value(VmVal::UNIT)),
            ExprView::LitBool(b) => Ok(EvalFlow::Value(VmVal::bool(b))),
            ExprView::LitChar(c) => Ok(EvalFlow::Value(VmVal::term(
                self.pool().intern_term(tid, &TermKey::ValChar(c)),
            ))),
            ExprView::LitF16(b) => Ok(EvalFlow::Value(VmVal::term(
                self.pool().intern_term(tid, &TermKey::ValFloat16(b)),
            ))),
            ExprView::LitBf16(b) => Ok(EvalFlow::Value(VmVal::term(
                self.pool().intern_term(tid, &TermKey::ValBFloat16(b)),
            ))),
            ExprView::LitF32(b) => Ok(EvalFlow::Value(VmVal::term(
                self.pool().intern_term(tid, &TermKey::ValFloat32(b)),
            ))),
            ExprView::LitF64(b) => Ok(EvalFlow::Value(VmVal::term(
                self.pool().intern_term(tid, &TermKey::ValFloat64(b)),
            ))),
            ExprView::LitI64(v) => {
                let term = if let Ok(i) = i32::try_from(v) {
                    self.pool().intern_term(tid, &TermKey::ValIntI32(i))
                } else {
                    let big = BigIntData::from_i128(i128::from(v));
                    self.pool().intern_term(
                        tid,
                        &TermKey::ValIntBig {
                            negative: big.negative,
                            limbs: &big.limbs,
                        },
                    )
                };
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            ExprView::LitU64(v) => {
                let term = if let Ok(i) = i32::try_from(v) {
                    self.pool().intern_term(tid, &TermKey::ValIntI32(i))
                } else {
                    let big = BigIntData::from_u128(u128::from(v));
                    self.pool().intern_term(
                        tid,
                        &TermKey::ValIntBig {
                            negative: false,
                            limbs: &big.limbs,
                        },
                    )
                };
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            ExprView::LitStr(s) => Ok(EvalFlow::Value(VmVal::term(
                self.pool().intern_term(tid, &TermKey::ValString(s)),
            ))),
            ExprView::LitSym(s) => Ok(EvalFlow::Value(VmVal::term(
                self.pool().intern_term(tid, &TermKey::ValSymbol(s)),
            ))),
            ExprView::LitTerm(t) => Ok(EvalFlow::Value(VmVal::term(t))),
            ExprView::LitPendingNum {
                is_float,
                negative,
                spelling,
            } => {
                let term = eval_pending_num(
                    self.host.pool(),
                    tid,
                    &mut self.budget,
                    is_float,
                    negative,
                    spelling,
                    ty,
                )?;
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            ExprView::Local(local) => Ok(EvalFlow::Value(self.read_local_val(local)?)),
            ExprView::Function(decl) => {
                // If `decl` is a `const`, resolve its constant value on demand!
                if let Ok(meta) = self.host.ensure_decl_meta(decl) {
                    if meta.kind == fcu::DeclKind::Const {
                        let cval = self.host.ensure_const_val(decl)?;
                        return Ok(EvalFlow::Value(VmVal::term(cval.val)));
                    }
                }
                let term = self
                    .pool()
                    .intern_term(tid, &TermKey::ValFunction { decl, args: &[] });
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            ExprView::TypeValue(tr) | ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) => {
                Ok(EvalFlow::Value(VmVal::term(tr.core)))
            }
            _ => Err(VmError::UnsupportedOp(body.op(expr))),
        }
    }

    #[inline(never)]
    fn eval_tier0_opt_err_eff(&mut self, body: &Arc<BodyIr>, expr: ExprId) -> VmResult<EvalFlow> {
        let ty = body.ty(expr).core;
        let tid = self.host.tid();
        match body.expr_view(expr) {
            // --- B. Optional, error results & algebraic effects ---
            ExprView::OptionalPresent(inner) => {
                let v = match self.eval_expr_tier0(body, inner)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                Ok(EvalFlow::Value(VmVal::term(eval_optional_present(
                    self.pool(),
                    tid,
                    ty,
                    v,
                ))))
            }
            ExprView::OptionalAbsent => Ok(EvalFlow::Value(VmVal::term(eval_optional_absent(
                self.pool(),
                tid,
                ty,
            )))),
            ExprView::ErrorConvert { conversion, value } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_error_convert(self.pool(), tid, conversion, v, ty)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::EffectResume(inner) => self.eval_expr_tier0(body, inner),
            ExprView::EffectComputation {
                body: comp_body, ..
            } => self.eval_expr_tier0(body, comp_body),
            ExprView::EffectRun { computation, .. } => self.eval_expr_tier0(body, computation),
            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                let enclosing_locals = self.frames.last().expect("active frame").locals.clone();
                let pushed = handlers.len();
                for h in handlers.iter() {
                    self.effect_handlers.push(ActiveEffectHandler {
                        source_body: Arc::clone(body),
                        op_decl: h.operation.declaration,
                        arms: h.arms().collect(),
                        enclosing_locals: enclosing_locals.clone(),
                    });
                }
                let res = self.eval_expr_tier0(body, computation);
                self.effect_handlers
                    .truncate(self.effect_handlers.len().saturating_sub(pushed));
                res
            }
            ExprView::EffectRequest {
                operation,
                arguments,
                ..
            } => {
                let mut arg_terms: SmallVec<[TermId; 4]> = SmallVec::with_capacity(arguments.len());
                for a in arguments.iter() {
                    let v = match self.eval_expr_tier0(body, a)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    arg_terms.push(v);
                }
                let scrutinee = if arg_terms.len() == 1 {
                    arg_terms[0]
                } else {
                    self.pool().intern_term(tid, &TermKey::ValTuple(&arg_terms))
                };
                let handler = self
                    .effect_handlers
                    .iter()
                    .rev()
                    .find(|h| h.op_decl == operation.declaration)
                    .cloned()
                    .ok_or(VmError::UnhandledEffect(operation.declaration))?;

                let result = self.invoke_effect_handler(&handler, scrutinee)?;
                Ok(EvalFlow::Value(result))
            }
            _ => Err(VmError::UnsupportedOp(body.op(expr))),
        }
    }

    #[inline(never)]
    fn eval_tier0_control(&mut self, body: &Arc<BodyIr>, expr: ExprId) -> VmResult<EvalFlow> {
        let raw_op = body.op(expr);
        let ty = body.ty(expr).core;
        match body.expr_view(expr) {
            // --- C. Bindings, assignment, control flow, match & calls ---
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                for stmt in statements.iter() {
                    match self.eval_expr_tier0(body, stmt)? {
                        EvalFlow::Value(_) => {}
                        flow => return Ok(flow),
                    }
                }
                if result.is_none() {
                    Ok(EvalFlow::Value(VmVal::UNIT))
                } else {
                    self.eval_expr_tier0(body, result)
                }
            }
            ExprView::Let { binding, value } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => v,
                    flow => return Ok(flow),
                };
                self.init_local(body, binding, v)?;
                Ok(EvalFlow::Value(VmVal::UNIT))
            }
            ExprView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let mut bindings: SmallVec<[(LocalIdx, TermId); 8]> = SmallVec::new();
                let matched = self.match_pat_in_body(body, pattern, v, &mut bindings)?;
                let passed = if matched && !guard.is_none() {
                    self.eval_guard_with_bindings(body, guard, &bindings)?
                } else {
                    matched
                };
                if passed {
                    for (local, bval) in bindings {
                        self.init_local(body, local, VmVal::term(bval))?;
                    }
                    Ok(EvalFlow::Value(VmVal::UNIT))
                } else if !otherwise.is_none() {
                    self.eval_expr_tier0(body, otherwise)
                } else {
                    Err(VmError::NonExhaustiveMatch)
                }
            }
            ExprView::AssignLocal { root, value } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => v,
                    flow => return Ok(flow),
                };
                self.assign_local(body, root, v)?;
                Ok(EvalFlow::Value(VmVal::UNIT))
            }
            ExprView::AssignPlace { place, value } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => v,
                    flow => return Ok(flow),
                };
                let segs: SmallVec<[FieldPathSeg; 8]> =
                    place.fields().map(FieldPathSeg::from_place_field).collect();
                self.assign_place(body, place.root, &segs, v)?;
                Ok(EvalFlow::Value(VmVal::UNIT))
            }
            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond = match self.eval_expr_tier0(body, condition)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                if cond == TermId::VAL_TRUE {
                    self.eval_expr_tier0(body, then_branch)
                } else if cond == TermId::VAL_FALSE {
                    if else_branch.is_none() {
                        Ok(EvalFlow::Value(VmVal::UNIT))
                    } else {
                        self.eval_expr_tier0(body, else_branch)
                    }
                } else {
                    Err(VmError::TypeMismatch {
                        expected: "bool",
                        detail: format!("if condition was {:?}", self.pool().view(cond)),
                    })
                }
            }
            ExprView::Match {
                value,
                match_plan,
                arms_raw,
            } => {
                let scrutinee = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let arms: SmallVec<[MatchArmRef; 8]> = ExprView::match_arms(arms_raw).collect();
                self.eval_match_arms_or_plan(body, scrutinee, match_plan, &arms)
            }
            ExprView::Loop {
                identity,
                body: loop_body,
            } => loop {
                self.budget.charge(1)?;
                match self.eval_expr_tier0(body, loop_body)? {
                    EvalFlow::Value(_) => {}
                    EvalFlow::Continue(lbl) if lbl.is_none() || lbl == identity => {}
                    EvalFlow::Continue(other) => return Ok(EvalFlow::Continue(other)),
                    EvalFlow::Break(lbl) if lbl.is_none() || lbl == identity => {
                        return Ok(EvalFlow::Value(VmVal::UNIT));
                    }
                    EvalFlow::Break(other) => return Ok(EvalFlow::Break(other)),
                    EvalFlow::Return(v) => return Ok(EvalFlow::Return(v)),
                }
            },
            ExprView::Break(lbl) => Ok(EvalFlow::Break(lbl)),
            ExprView::Continue(lbl) => Ok(EvalFlow::Continue(lbl)),
            ExprView::Return(opt_val) => {
                if opt_val.is_none() {
                    Ok(EvalFlow::Return(VmVal::UNIT))
                } else {
                    match self.eval_expr_tier0(body, opt_val)? {
                        EvalFlow::Value(v) => Ok(EvalFlow::Return(v)),
                        flow => Ok(flow),
                    }
                }
            }
            ExprView::Discard(inner) => match self.eval_expr_tier0(body, inner)? {
                EvalFlow::Value(_) => Ok(EvalFlow::Value(VmVal::UNIT)),
                flow => Ok(flow),
            },
            ExprView::UnsafeScope(inner) => self.eval_expr_tier0(body, inner),
            ExprView::CallSimple { callee, arguments } => {
                let callee_val = match self.eval_expr_tier0(body, callee)? {
                    EvalFlow::Value(v) => v,
                    flow => return Ok(flow),
                };
                let mut arg_vals: SmallVec<[VmVal; 8]> = SmallVec::with_capacity(arguments.len());
                for a in arguments.iter() {
                    let v = match self.eval_expr_tier0(body, a)? {
                        EvalFlow::Value(v) => v,
                        flow => return Ok(flow),
                    };
                    arg_vals.push(v);
                }
                let res = self.call_vm_value(callee_val, &arg_vals)?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::Call {
                callee, arguments, ..
            } => {
                let callee_val = match self.eval_expr_tier0(body, callee)? {
                    EvalFlow::Value(v) => v,
                    flow => return Ok(flow),
                };
                let mut arg_vals: SmallVec<[VmVal; 8]> = SmallVec::with_capacity(arguments.len());
                for arg in arguments.iter() {
                    let v = match arg.passing {
                        ArgumentPassing::Value => match self.eval_expr_tier0(body, arg.value)? {
                            EvalFlow::Value(v) => v,
                            flow => return Ok(flow),
                        },
                        ArgumentPassing::ComptimeReference => {
                            let ref_id = self.eval_expr_as_slot_ref(body, arg.value, true)?;
                            VmVal::slot_ref(ref_id)
                        }
                        ArgumentPassing::ComptimeReferenceNoRebind => {
                            let ref_id = self.eval_expr_as_slot_ref(body, arg.value, false)?;
                            VmVal::slot_ref(ref_id)
                        }
                    };
                    arg_vals.push(v);
                }
                let res = self.call_vm_value(callee_val, &arg_vals)?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
                ..
            } => {
                if family == DeclId(0x4249_4C54) {
                    let bname = self.pool().sym_str(SymId(variant)).to_string();
                    let mut arg_terms: SmallVec<[TermId; 4]> =
                        SmallVec::with_capacity(inputs.len());
                    for a in inputs.iter() {
                        let v = match self.eval_expr_tier0(body, a)? {
                            EvalFlow::Value(v) => {
                                self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                            }
                            flow => return Ok(flow),
                        };
                        arg_terms.push(v);
                    }
                    let res = self.eval_named_builtin_intrinsic(&bname, &arg_terms, ty)?;
                    return Ok(EvalFlow::Value(VmVal::term(res)));
                }
                let op_id = if family == DeclId(0xFFFF_FFFE) {
                    0x2000_0000 | (variant & 0x0FFF_FFFF)
                } else {
                    binding.map_or(variant, |b| b.operation_id)
                };
                self.eval_intrinsic_op(body, op_id, inputs, ty)
            }
            ExprView::DynCast { .. } | ExprView::DynCall { .. } => Err(VmError::PhaseMismatch {
                op: raw_op.mnemonic(),
                detail: "dynamic trait objects are runtime-only",
            }),
            _ => Err(VmError::UnsupportedOp(raw_op)),
        }
    }

    #[inline(never)]
    fn eval_tier0_aggregates(&mut self, body: &Arc<BodyIr>, expr: ExprId) -> VmResult<EvalFlow> {
        let ty = body.ty(expr).core;
        let tid = self.host.tid();
        match body.expr_view(expr) {
            // --- D. Aggregates, field projection, closures & callable instances ---
            ExprView::Tuple(items) => {
                let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(items.len());
                for e in items.iter() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    vals.push(v);
                }
                Ok(EvalFlow::Value(VmVal::term(
                    self.pool().intern_term(tid, &TermKey::ValTuple(&vals)),
                )))
            }
            ExprView::Array(items) | ExprView::TypeList(items) => {
                let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(items.len());
                for e in items.iter() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    vals.push(v);
                }
                Ok(EvalFlow::Value(VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat { ty, parts: &vals },
                ))))
            }
            ExprView::Record { fields, .. } => {
                let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(fields.len());
                for e in fields.iter() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    vals.push(v);
                }
                Ok(EvalFlow::Value(VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty,
                        variant: None,
                        fields: &vals,
                    },
                ))))
            }
            ExprView::AnonRecord(fields) => {
                let names: SmallVec<[SymId; 8]> = match self.pool().view(ty) {
                    TermData::Record(entries) => entries.into_iter().map(|(n, _)| n).collect(),
                    _ => SmallVec::new(),
                };
                let mut pairs: SmallVec<[(SymId, TermId); 8]> =
                    SmallVec::with_capacity(fields.len());
                for (i, e) in fields.iter().enumerate() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    let name = names.get(i).copied().unwrap_or(SymId::EMPTY);
                    pairs.push((name, v));
                }
                Ok(EvalFlow::Value(VmVal::term(
                    self.pool().intern_term(tid, &TermKey::ValRecord(&pairs)),
                )))
            }
            ExprView::Object(entries) => {
                let mut pairs: SmallVec<[(SymId, TermId); 8]> =
                    SmallVec::with_capacity(entries.len());
                for entry in entries.iter() {
                    let v = match self.eval_expr_tier0(body, entry.value)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    pairs.push((entry.name.get().unwrap_or(SymId::EMPTY), v));
                }
                Ok(EvalFlow::Value(VmVal::term(
                    self.pool().intern_term(tid, &TermKey::ValRecord(&pairs)),
                )))
            }
            ExprView::VariantUnit { index, .. } => {
                Ok(EvalFlow::Value(VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty,
                        variant: Some(index),
                        fields: &[],
                    },
                ))))
            }
            ExprView::Variant { index, fields, .. } => {
                let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(fields.len());
                for e in fields.iter() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    vals.push(v);
                }
                Ok(EvalFlow::Value(VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty,
                        variant: Some(index),
                        fields: &vals,
                    },
                ))))
            }
            ExprView::Field {
                value,
                declaration,
                index,
            } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let f = eval_field_read(self.pool(), v, index, declaration.get())?;
                Ok(EvalFlow::Value(VmVal::term(f)))
            }
            ExprView::AnonField { value, index, .. } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let f = eval_field_read(self.pool(), v, index, None)?;
                Ok(EvalFlow::Value(VmVal::term(f)))
            }
            ExprView::NamedField { value, name } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let field_val = self.read_named_field_resolved(v, name)?;
                Ok(EvalFlow::Value(VmVal::term(field_val)))
            }
            ExprView::Closure {
                body: cl_body,
                parameters,
                captures,
            } => {
                let mut cap_vals: SmallVec<[(LocalIdx, VmVal); 4]> =
                    SmallVec::with_capacity(captures.len());
                for cap in captures.iter() {
                    let v = if cap.initializer.is_none() {
                        self.read_local_val(cap.binding)?
                    } else {
                        match self.eval_expr_tier0(body, cap.initializer)? {
                            EvalFlow::Value(v) => v,
                            flow => return Ok(flow),
                        }
                    };
                    cap_vals.push((cap.binding, v));
                }
                let cl_idx = self.closures.len() as u64;
                self.closures.push(LiveClosure {
                    source_body: Arc::clone(body),
                    body_expr: cl_body,
                    parameters: parameters.iter().collect(),
                    captures: cap_vals,
                });
                let handle = self.pool().intern_term(
                    tid,
                    &TermKey::ValStoreHandle {
                        store: CLOSURE_STORE_TAG,
                        index: cl_idx,
                    },
                );
                Ok(EvalFlow::Value(VmVal::term(handle)))
            }
            ExprView::FunctionInstance {
                declaration,
                arguments,
            } => {
                let args = self.pool().term_slice(arguments);
                let term = self.pool().intern_term(
                    tid,
                    &TermKey::ValFunction {
                        decl: declaration,
                        args: &args,
                    },
                );
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            ExprView::TraitMethod {
                interface,
                member,
                interface_arguments,
                method_arguments,
                subject,
            } => {
                if let Some(resolved_decl) =
                    self.host
                        .resolve_trait_method(interface, member, subject.core)?
                {
                    let m_args = self.pool().term_slice(method_arguments);
                    let term = self.pool().intern_term(
                        tid,
                        &TermKey::ValFunction {
                            decl: resolved_decl,
                            args: &m_args,
                        },
                    );
                    Ok(EvalFlow::Value(VmVal::term(term)))
                } else {
                    let i_args = self.pool().term_slice(interface_arguments);
                    let m_args = self.pool().term_slice(method_arguments);
                    let term = self.pool().intern_term(
                        tid,
                        &TermKey::ValMethod {
                            interface,
                            member,
                            subject: subject.core,
                            interface_args: &i_args,
                            method_args: &m_args,
                        },
                    );
                    Ok(EvalFlow::Value(VmVal::term(term)))
                }
            }
            ExprView::AssociatedValue {
                interface,
                member,
                subject,
                ..
            } => {
                let recipe = self
                    .host
                    .resolve_associated_value(interface, member, subject.core)?
                    .ok_or(VmError::UnresolvedDecl(member))?;
                if let Some(eq_term) = recipe.equation_term.get() {
                    return Ok(EvalFlow::Value(VmVal::term(eq_term)));
                }
                if recipe.init_body.is_live() {
                    if let Some(fcu) = self.host.fcu() {
                        if let Some(init_ir) = fcu.body_store.get(recipe.init_body) {
                            let val = self.eval_body_val(&init_ir, &[])?;
                            return Ok(EvalFlow::Value(val));
                        }
                    }
                }
                Err(VmError::UnresolvedDecl(member))
            }
            ExprView::ComptimeFnInstance {
                declaration,
                inputs,
            } => {
                for stmt in inputs.statements.iter() {
                    match self.eval_expr_tier0(body, stmt)? {
                        EvalFlow::Value(_) => {}
                        flow => return Ok(flow),
                    }
                }
                let mut arg_terms: SmallVec<[TermId; 8]> =
                    SmallVec::with_capacity(inputs.arguments.len());
                for a in inputs.arguments.iter() {
                    let v = match self.eval_expr_tier0(body, a)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    arg_terms.push(v);
                }
                let term = self.pool().intern_term(
                    tid,
                    &TermKey::ValFunction {
                        decl: declaration,
                        args: &arg_terms,
                    },
                );
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            ExprView::PlannedFnInstance {
                declaration,
                arguments,
                ..
            } => {
                let mut arg_terms: SmallVec<[TermId; 8]> = SmallVec::with_capacity(arguments.len());
                for a in arguments.iter() {
                    arg_terms.push(self.eval_nf_arg(body, a)?);
                }
                let term = self.pool().intern_term(
                    tid,
                    &TermKey::ValFunction {
                        decl: declaration,
                        args: &arg_terms,
                    },
                );
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            ExprView::BuildMetadata {
                selector, entries, ..
            } => {
                let sel = match self.eval_expr_tier0(body, selector)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let key = crate::reflection::extract_sym(self.pool(), sel)?;
                for entry in entries.iter() {
                    if entry.key == key {
                        if let Some(t) = entry.term.get() {
                            return Ok(EvalFlow::Value(VmVal::term(t)));
                        }
                    }
                }
                Err(VmError::UnknownField(key))
            }
            _ => Err(VmError::UnsupportedOp(body.op(expr))),
        }
    }

    #[inline(never)]
    fn eval_tier0_ops(&mut self, body: &Arc<BodyIr>, expr: ExprId) -> VmResult<EvalFlow> {
        let raw_op = body.op(expr);
        let ty = body.ty(expr).core;
        let tid = self.host.tid();
        match body.expr_view(expr) {
            // --- E. Scalar arithmetic, comparisons, logic & bit vectors ---
            ExprView::IntNeg(inner) => {
                let v = match self.eval_expr_tier0(body, inner)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let target = self.host.target_data();
                let res = eval_int_neg(
                    self.host.pool(),
                    tid,
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    v,
                    ty,
                )?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::IntBinary { op, left, right } => {
                let l = match self.eval_expr_tier0(body, left)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let r = match self.eval_expr_tier0(body, right)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let target = self.host.target_data();
                let res = eval_int_binary(
                    self.host.pool(),
                    tid,
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    op,
                    l,
                    r,
                    ty,
                )?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::FloatNeg(inner) => {
                let v = match self.eval_expr_tier0(body, inner)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_float_neg(self.host.pool(), tid, &mut self.budget, v)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::FloatBinary { op, left, right } => {
                let l = match self.eval_expr_tier0(body, left)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let r = match self.eval_expr_tier0(body, right)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_float_binary(self.host.pool(), tid, &mut self.budget, op, l, r)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::ScalarEq(l_e, r_e) => {
                let (l, r) = match self.eval_pair_terms(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let res = eval_scalar_eq(self.host.pool(), &mut self.budget, l, r)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::TemplateEq(l_e, r_e) | ExprView::TypeEqual(l_e, r_e) => {
                let (l, r) = match self.eval_pair_terms(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                Ok(EvalFlow::Value(VmVal::term(eval_type_equal(l, r))))
            }
            ExprView::ScalarLe(l_e, r_e)
            | ExprView::ScalarLt(l_e, r_e)
            | ExprView::ScalarGt(l_e, r_e)
            | ExprView::ScalarGe(l_e, r_e) => {
                let (l, r) = match self.eval_pair_terms(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let ord = eval_scalar_cmp(self.host.pool(), &mut self.budget, l, r)?;
                let res = match (raw_op, ord) {
                    (RawOp::SCALAR_LE, Some(o)) => o != std::cmp::Ordering::Greater,
                    (RawOp::SCALAR_LT, Some(o)) => o == std::cmp::Ordering::Less,
                    (RawOp::SCALAR_GT, Some(o)) => o == std::cmp::Ordering::Greater,
                    (RawOp::SCALAR_GE, Some(o)) => o != std::cmp::Ordering::Less,
                    _ => false,
                };
                Ok(EvalFlow::Value(VmVal::bool(res)))
            }
            ExprView::BitEq(l_e, r_e) => {
                let (l, r) = match self.eval_pair_terms(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                Ok(EvalFlow::Value(VmVal::term(eval_bit_eq(
                    self.pool(),
                    l,
                    r,
                )?)))
            }
            ExprView::Not(inner) => {
                let v = match self.eval_expr_tier0(body, inner)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                if v == TermId::VAL_TRUE {
                    Ok(EvalFlow::Value(VmVal::FALSE))
                } else if v == TermId::VAL_FALSE {
                    Ok(EvalFlow::Value(VmVal::TRUE))
                } else {
                    let bv =
                        crate::ops_kernel::term_to_bitvec(self.host.pool(), v, &mut self.budget)?;
                    let inv = self.budget.with_runtime_budget(|b| bv.not(b))?;
                    Ok(EvalFlow::Value(VmVal::term(
                        crate::ops_kernel::bitvec_to_term(self.pool(), tid, &inv),
                    )))
                }
            }
            ExprView::And(l_e, r_e) => {
                let l = match self.eval_expr_tier0(body, l_e)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                if l == TermId::VAL_FALSE {
                    return Ok(EvalFlow::Value(VmVal::FALSE));
                }
                if l == TermId::VAL_TRUE {
                    return self.eval_expr_tier0(body, r_e);
                }
                let r = match self.eval_expr_tier0(body, r_e)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let lbv = crate::ops_kernel::term_to_bitvec(self.host.pool(), l, &mut self.budget)?;
                let rbv = crate::ops_kernel::term_to_bitvec(self.host.pool(), r, &mut self.budget)?;
                let res = self.budget.with_runtime_budget(|b| lbv.and(&rbv, b))?;
                Ok(EvalFlow::Value(VmVal::term(
                    crate::ops_kernel::bitvec_to_term(self.pool(), tid, &res),
                )))
            }
            ExprView::Or(l_e, r_e) => {
                let l = match self.eval_expr_tier0(body, l_e)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                if l == TermId::VAL_TRUE {
                    return Ok(EvalFlow::Value(VmVal::TRUE));
                }
                if l == TermId::VAL_FALSE {
                    return self.eval_expr_tier0(body, r_e);
                }
                let r = match self.eval_expr_tier0(body, r_e)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let lbv = crate::ops_kernel::term_to_bitvec(self.host.pool(), l, &mut self.budget)?;
                let rbv = crate::ops_kernel::term_to_bitvec(self.host.pool(), r, &mut self.budget)?;
                let res = self.budget.with_runtime_budget(|b| lbv.or(&rbv, b))?;
                Ok(EvalFlow::Value(VmVal::term(
                    crate::ops_kernel::bitvec_to_term(self.pool(), tid, &res),
                )))
            }
            ExprView::UnaryConv { op, operand } => {
                let v = match self.eval_expr_tier0(body, operand)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let target = self.host.target_data();
                let res = eval_unary_conv(
                    self.host.pool(),
                    tid,
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    op,
                    v,
                    ty,
                )?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::BitIndex(v_e, i_e) => {
                let (v, i) = match self.eval_pair_terms(body, v_e, i_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let res = eval_bit_index(self.host.pool(), tid, &mut self.budget, v, i)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::BitConcat(l_e, r_e) => {
                let (l, r) = match self.eval_pair_terms(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let res = eval_bit_concat(self.host.pool(), tid, &mut self.budget, l, r)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::BitSlice { value, start, end } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_bit_slice(self.host.pool(), tid, &mut self.budget, v, start, end)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::BitWindow { value, start, end } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let s = match self.eval_expr_tier0(body, start)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let e = match self.eval_expr_tier0(body, end)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_bit_window(self.host.pool(), tid, &mut self.budget, v, s, e)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::BitAssign {
                place,
                start,
                value,
                ..
            } => {
                let rhs = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let segs: SmallVec<[FieldPathSeg; 8]> =
                    place.fields().map(FieldPathSeg::from_place_field).collect();
                let cur = self.read_place_term(place.root, &segs)?;
                let updated = eval_bit_replace(
                    self.host.pool(),
                    tid,
                    &mut self.budget,
                    cur,
                    start as usize,
                    rhs,
                )?;
                self.assign_place(body, place.root, &segs, VmVal::term(updated))?;
                Ok(EvalFlow::Value(VmVal::UNIT))
            }
            ExprView::BitUpdate {
                place,
                selections,
                value,
                ..
            } => {
                let rhs = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let mut total_start = 0usize;
                for sel in selections {
                    match sel {
                        BitSelection::Static { start, .. } => total_start += start as usize,
                        BitSelection::Index(idx_e) => {
                            let iv = match self.eval_expr_tier0(body, idx_e)? {
                                EvalFlow::Value(v) => {
                                    self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                                }
                                flow => return Ok(flow),
                            };
                            total_start += term_to_usize(self.pool(), iv)?;
                        }
                        BitSelection::Window { start, .. } => {
                            let sv = match self.eval_expr_tier0(body, start)? {
                                EvalFlow::Value(v) => {
                                    self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                                }
                                flow => return Ok(flow),
                            };
                            total_start += term_to_usize(self.pool(), sv)?;
                        }
                    }
                }
                let segs: SmallVec<[FieldPathSeg; 8]> =
                    place.fields().map(FieldPathSeg::from_place_field).collect();
                let cur = self.read_place_term(place.root, &segs)?;
                let updated = eval_bit_replace(
                    self.host.pool(),
                    tid,
                    &mut self.budget,
                    cur,
                    total_start,
                    rhs,
                )?;
                self.assign_place(body, place.root, &segs, VmVal::term(updated))?;
                Ok(EvalFlow::Value(VmVal::UNIT))
            }
            _ => Err(VmError::UnsupportedOp(body.op(expr))),
        }
    }

    #[inline(never)]
    fn eval_tier0_types(&mut self, body: &Arc<BodyIr>, expr: ExprId) -> VmResult<EvalFlow> {
        let tid = self.host.tid();
        match body.expr_view(expr) {
            // --- G. Type constructors & generic normal forms (ZERO Tuple/List special-casing!) ---
            ExprView::TypeUnary { op, operand } => {
                let v = match self.eval_expr_tier0(body, operand)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                Ok(EvalFlow::Value(VmVal::term(eval_type_unary(
                    self.pool(),
                    tid,
                    op,
                    v,
                )?)))
            }
            ExprView::TraitObjectType {
                interface,
                arguments,
            } => {
                let mut args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(arguments.len());
                for a in arguments.iter() {
                    let v = match self.eval_expr_tier0(body, a)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    args.push(v);
                }
                Ok(EvalFlow::Value(VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::TraitObject {
                        interface,
                        args: &args,
                    },
                ))))
            }
            ExprView::ClosureType {
                environment,
                signature,
            } => {
                let mut envs: SmallVec<[TermId; 4]> = SmallVec::with_capacity(environment.len());
                for e in environment.iter() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    envs.push(v);
                }
                let sig = match self.eval_expr_tier0(body, signature)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                Ok(EvalFlow::Value(VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::Closure {
                        environment: &envs,
                        signature: sig,
                    },
                ))))
            }
            ExprView::FunctionType {
                comptime,
                comptime_parameters,
                parameters,
            } => {
                let cp: SmallVec<[bool; 8]> = comptime_parameters.iter().collect();
                let mut ptys: SmallVec<[TermId; 8]> = SmallVec::with_capacity(parameters.len());
                for p in parameters.iter() {
                    let v = match self.eval_expr_tier0(body, p)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    ptys.push(v);
                }
                Ok(EvalFlow::Value(VmVal::term(eval_function_type(
                    self.pool(),
                    tid,
                    comptime,
                    &cp,
                    &ptys,
                    TermId::VOID,
                ))))
            }
            ExprView::FunctionResultType { signature, result } => {
                let sig = match self.eval_expr_tier0(body, signature)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = match self.eval_expr_tier0(body, result)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let rebuilt = match self.pool().view(sig) {
                    TermData::Function { params, .. } => self.pool().intern_term(
                        tid,
                        &TermKey::Function {
                            params: &params,
                            result: res,
                        },
                    ),
                    TermData::ComptimeFunction(inner) => match self.pool().view(inner) {
                        TermData::Function { params, .. } => {
                            let f = self.pool().intern_term(
                                tid,
                                &TermKey::Function {
                                    params: &params,
                                    result: res,
                                },
                            );
                            self.pool().intern_term(tid, &TermKey::ComptimeFunction(f))
                        }
                        _ => sig,
                    },
                    _ => {
                        let empty: &[ParamSpec] = &[];
                        self.pool().intern_term(
                            tid,
                            &TermKey::Function {
                                params: empty,
                                result: res,
                            },
                        )
                    }
                };
                Ok(EvalFlow::Value(VmVal::term(rebuilt)))
            }
            ExprView::NominalType {
                declaration,
                preparations,
                arguments,
                ..
            } => {
                for prep in preparations.iter() {
                    match self.eval_expr_tier0(body, prep.expression)? {
                        EvalFlow::Value(_) => {}
                        flow => return Ok(flow),
                    }
                }
                let mut args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(arguments.len());
                for a in arguments.iter() {
                    args.push(self.eval_nf_arg(body, a)?);
                }
                Ok(EvalFlow::Value(VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::Nominal {
                        decl: declaration,
                        args: &args,
                    },
                ))))
            }
            ExprView::WithTypeInputs {
                preparations,
                body: inner,
                ..
            } => {
                for prep in preparations.iter() {
                    match self.eval_expr_tier0(body, prep.expression)? {
                        EvalFlow::Value(_) => {}
                        flow => return Ok(flow),
                    }
                }
                self.eval_expr_tier0(body, inner)
            }
            ExprView::CheckTypeAlias {
                declaration,
                preparations,
                body: alias_body,
                ..
            } => {
                for prep in preparations.iter() {
                    match self.eval_expr_tier0(body, prep.expression)? {
                        EvalFlow::Value(_) => {}
                        flow => return Ok(flow),
                    }
                }
                if !alias_body.is_none() {
                    self.eval_expr_tier0(body, alias_body)
                } else {
                    let alias_def = self.host.ensure_alias_def(declaration)?;
                    Ok(EvalFlow::Value(VmVal::term(alias_def.target_ty)))
                }
            }
            ExprView::NormalFormType {
                head,
                arguments,
                plan,
            } => {
                if let Some(p) = plan {
                    for prep in p.preparations.iter() {
                        match self.eval_expr_tier0(body, prep.expression)? {
                            EvalFlow::Value(_) => {}
                            flow => return Ok(flow),
                        }
                    }
                }
                let mut args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(arguments.len());
                for a in arguments.iter() {
                    args.push(self.eval_nf_arg(body, a)?);
                }
                let canon_args = self.canonicalize_variadic_nf_args(head, &args);
                Ok(EvalFlow::Value(VmVal::term(eval_normal_form_type(
                    self.pool(),
                    tid,
                    head,
                    &canon_args,
                ))))
            }
            ExprView::ApplyNormalForm {
                callee,
                arguments,
                plan,
                ..
            } => {
                if let Some(p) = plan {
                    for prep in p.preparations.iter() {
                        match self.eval_expr_tier0(body, prep.expression)? {
                            EvalFlow::Value(_) => {}
                            flow => return Ok(flow),
                        }
                    }
                }
                let callee_v = match self.eval_expr_tier0(body, callee)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let mut args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(arguments.len());
                for a in arguments.iter() {
                    args.push(self.eval_nf_arg(body, a)?);
                }
                match self.pool().view(callee_v) {
                    TermData::ValFunction { decl, .. } => {
                        let canon_args = self.canonicalize_variadic_nf_args(decl, &args);
                        Ok(EvalFlow::Value(VmVal::term(eval_normal_form_type(
                            self.pool(),
                            tid,
                            decl,
                            &canon_args,
                        ))))
                    }
                    _ => Ok(EvalFlow::Value(VmVal::term(callee_v))),
                }
            }
            _ => Err(VmError::UnsupportedOp(body.op(expr))),
        }
    }

    /// Canonicalize variadic collector arguments of any `NormalFormFunction` (e.g.
    /// `F<.Es = list>` vs `F<A, B, C>`) so both forms intern to the exact same `TermId`.
    fn canonicalize_variadic_nf_args(
        &mut self,
        head: DeclId,
        args: &[TermId],
    ) -> SmallVec<[TermId; 8]> {
        let mut collector_idx: Option<usize> = None;
        let mut is_nf_fn = false;
        if let Ok(sig) = self.host.ensure_decl_sig(head) {
            let mut cur = sig.sig;
            loop {
                match self.pool().view(cur) {
                    TermData::PureFunction(i)
                    | TermData::UnsafeFunction(i)
                    | TermData::ComptimeFunction(i) => cur = i,
                    TermData::NormalFormFunction {
                        collector_index, ..
                    } => {
                        is_nf_fn = true;
                        collector_idx = collector_index.map(|c| c as usize);
                        break;
                    }
                    _ => break,
                }
            }
        }
        let target_idx = collector_idx.or_else(|| {
            if is_nf_fn
                && args.len() == 1
                && matches!(
                    self.pool().view(args[0]),
                    TermData::ValListConcat { .. } | TermData::ValNominal { variant: None, .. }
                )
            {
                Some(0)
            } else {
                None
            }
        });
        let Some(ci) = target_idx else {
            return SmallVec::from_slice(args);
        };
        if ci >= args.len()
            || !matches!(
                self.pool().view(args[ci]),
                TermData::ValListConcat { .. } | TermData::ValNominal { variant: None, .. }
            )
        {
            return SmallVec::from_slice(args);
        }
        let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len() + 4);
        out.extend_from_slice(&args[..ci]);
        let mut flat = Vec::new();
        if crate::reflection::flatten_list_term(self.pool(), args[ci], &mut flat).is_ok() {
            out.extend(flat);
        } else {
            out.push(args[ci]);
        }
        if ci + 1 < args.len() {
            out.extend_from_slice(&args[ci + 1..]);
        }
        out
    }

    #[inline(never)]
    fn eval_tier0_reflect_synth(&mut self, body: &Arc<BodyIr>, expr: ExprId) -> VmResult<EvalFlow> {
        let raw_op = body.op(expr);
        let ty = body.ty(expr).core;
        let tid = self.host.tid();
        match body.expr_view(expr) {
            // --- H. Reflection, diagnostics, comptime construction & list/object/text ---
            ExprView::ReflectUnary { op, operand } => {
                let v = match self.eval_expr_tier0(body, operand)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    op,
                    v,
                    ty,
                )?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::ImplicitQuery { kind, .. } => {
                self.allow_memoize = false;
                let res = eval_implicit_query(self.host, self.implicit_call_site, kind)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::EnumStructure { subject, query } => {
                let v = match self.eval_expr_tier0(body, subject)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_enum_structure(self.host, self.staged_synth, v, query, ty)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::TypeKind { kind, operand } => {
                let v = match self.eval_expr_tier0(body, operand)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_type_kind(self.host, self.staged_synth, kind, v)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::TypeQualified { qualifier, operand } => {
                let v = match self.eval_expr_tier0(body, operand)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                Ok(EvalFlow::Value(VmVal::term(eval_type_qualified(
                    self.pool(),
                    qualifier,
                    v,
                ))))
            }
            ExprView::TypeLayout { query, operand } => {
                let v = match self.eval_expr_tier0(body, operand)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_type_layout(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    query,
                    v,
                )?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::ObjectEdit { subject, operation } => {
                let v = match self.eval_expr_tier0(body, subject)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_object_edit(self.pool(), tid, v, operation)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::ObjectQuery { subject, query } => {
                let v = match self.eval_expr_tier0(body, subject)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_object_query(self.pool(), tid, v, query)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::TextQuery { subject, query } => {
                let v = match self.eval_expr_tier0(body, subject)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_text_query(self.pool(), tid, v, query)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::TypeListIndex(l_e, i_e) => {
                let (l, i) = match self.eval_pair_terms(body, l_e, i_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                Ok(EvalFlow::Value(VmVal::term(eval_type_list_index(
                    self.pool(),
                    l,
                    i,
                )?)))
            }
            ExprView::ListConcat(l_e, r_e) => {
                let (l, r) = match self.eval_pair_terms(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                Ok(EvalFlow::Value(VmVal::term(eval_list_concat(
                    self.pool(),
                    tid,
                    l,
                    r,
                    ty,
                )?)))
            }
            ExprView::TupleAppend { tuple, element } => {
                let (t, e) = match self.eval_pair_terms(body, tuple, element)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                Ok(EvalFlow::Value(VmVal::term(eval_tuple_append(
                    self.pool(),
                    tid,
                    t,
                    e,
                )?)))
            }
            ExprView::TypeHasField { subject, field } => {
                let (s, f) = match self.eval_pair_terms(body, subject, field)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let res = eval_type_has_field(self.host, self.staged_synth, s, f)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::TypeFieldType { subject, field }
            | ExprView::StructFieldType { subject, field } => {
                let (s, f) = match self.eval_pair_terms(body, subject, field)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let res = eval_field_type(self.host, self.staged_synth, s, f)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::FieldPtr { .. } | ExprView::EnumVariantFieldPtr { .. } => {
                Err(reject_pointer_op(raw_op))
            }
            ExprView::FieldValue { value, field } => {
                let (v, f) = match self.eval_pair_terms(body, value, field)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let sym = crate::reflection::extract_sym(self.pool(), f)?;
                let res = self.read_named_field_resolved(v, sym)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::ConstructStruct { fields } => {
                let f_term = match self.eval_expr_tier0(body, fields)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let mut vals = Vec::new();
                crate::reflection::flatten_list_term(self.pool(), f_term, &mut vals)?;
                Ok(EvalFlow::Value(VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty,
                        variant: None,
                        fields: &vals,
                    },
                ))))
            }
            ExprView::ConstructEnum { variant, fields } => {
                let (v_term, f_term) = match self.eval_pair_terms(body, variant, fields)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let v_idx = term_to_usize(self.pool(), v_term)? as u32;
                let mut vals = Vec::new();
                crate::reflection::flatten_list_term(self.pool(), f_term, &mut vals)?;
                Ok(EvalFlow::Value(VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty,
                        variant: Some(v_idx),
                        fields: &vals,
                    },
                ))))
            }
            ExprView::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                let s = match self.eval_expr_tier0(body, subject)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let var = match self.eval_expr_tier0(body, variant)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let f = match self.eval_expr_tier0(body, field)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let res = eval_variant_field_type(self.host, self.staged_synth, s, var, f)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::ComptimeFieldEntry { value, field, .. } => {
                let (v, f) = match self.eval_pair_terms(body, value, field)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let sym = crate::reflection::extract_sym(self.pool(), f)?;
                let res = self.read_named_field_resolved(v, sym)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            ExprView::CompileError(msg_e) => {
                self.allow_memoize = false;
                let msg_t = match self.eval_expr_tier0(body, msg_e)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let msg = extract_message_text(self.pool(), msg_t);
                Err(VmError::CompileError(msg))
            }
            ExprView::EmitDiagnostic(pkt_e) => {
                self.allow_memoize = false;
                let pkt = match self.eval_expr_tier0(body, pkt_e)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let message = extract_message_text(self.pool(), pkt);
                self.diagnostics.push(EmittedDiagnostic {
                    severity: DiagnosticSeverity::Warning,
                    message,
                    span: body.span(expr),
                });
                Ok(EvalFlow::Value(VmVal::UNIT))
            }
            ExprView::BuildNominal { kind, packet } => {
                self.allow_memoize = false;
                let pkt = match self.eval_expr_tier0(body, packet)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let max_synth = self.budget.max_synth_defs;
                let staged_decl = match kind {
                    BuildNominalKind::Struct => {
                        let (name, fields, packed, align, ct_only) =
                            parse_build_struct_packet(self.pool(), tid, pkt)?;
                        self.staged_synth.stage_struct(
                            self.host.pool(),
                            name,
                            fields,
                            packed,
                            align,
                            ct_only,
                            max_synth,
                        )?
                    }
                    BuildNominalKind::Newtype => {
                        let (name, rep, align, ct_only) =
                            parse_build_newtype_packet(self.pool(), tid, pkt)?;
                        self.staged_synth.stage_newtype(
                            self.host.pool(),
                            name,
                            rep,
                            align,
                            ct_only,
                            max_synth,
                        )?
                    }
                    BuildNominalKind::Enum => {
                        let (name, variants, align, ct_only) =
                            parse_build_enum_packet(self.pool(), tid, pkt)?;
                        self.staged_synth.stage_enum(
                            self.host.pool(),
                            name,
                            variants,
                            align,
                            ct_only,
                            max_synth,
                        )?
                    }
                };
                let nom_ty = self.pool().intern_term(
                    tid,
                    &TermKey::Nominal {
                        decl: staged_decl,
                        args: &[],
                    },
                );
                Ok(EvalFlow::Value(VmVal::term(nom_ty)))
            }
            ExprView::PublishLocalDef { template, captures } => {
                self.allow_memoize = false;
                let mut cap_vals = Vec::with_capacity(captures.len());
                for (local, expr_id) in captures.iter() {
                    let v = match self.eval_expr_tier0(body, expr_id)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    cap_vals.push((local, v));
                }
                let staged_decl = self.staged_synth.stage_local_def(
                    self.host.pool(),
                    SynthDeclKind::LocalFn,
                    template,
                    cap_vals,
                    None,
                    self.budget.max_synth_defs,
                )?;
                let fn_val = self.pool().intern_term(
                    tid,
                    &TermKey::ValFunction {
                        decl: staged_decl,
                        args: &[],
                    },
                );
                Ok(EvalFlow::Value(VmVal::term(fn_val)))
            }
            _ => Err(VmError::UnsupportedOp(raw_op)),
        }
    }

    #[inline(never)]
    fn eval_tier0_spec_cmtt(&mut self, body: &Arc<BodyIr>, expr: ExprId) -> VmResult<EvalFlow> {
        match body.expr_view(expr) {
            // --- I. Verification predicates, memory spec & CMTT boundaries ---
            ExprView::Predicate { condition, .. } => {
                let v = match self.eval_expr_tier0(body, condition)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                if v != TermId::VAL_TRUE {
                    return Err(VmError::CompileError("comptime predicate failed".into()));
                }
                Ok(EvalFlow::Value(VmVal::UNIT))
            }
            ExprView::AssertReachability { value, .. } => self.eval_expr_tier0(body, value),
            ExprView::MemoryViewRoot(_)
            | ExprView::MemoryViewEmpty
            | ExprView::MemSpecUnary { .. }
            | ExprView::MemRefCellView { .. }
            | ExprView::MemViewUnion(_)
            | ExprView::MemEffectAtomic { .. }
            | ExprView::MemEffectJoin(..)
            | ExprView::MemSeparated(..) => Ok(EvalFlow::Value(VmVal::UNIT)),
            ExprView::QuoteExpr { fragment, .. } => {
                let frag = body
                    .quote_fragments
                    .get(fragment.index())
                    .cloned()
                    .ok_or_else(|| {
                        VmError::CmttError(format!("invalid quote fragment index {}", fragment.0))
                    })?;
                validate_runtime_interface(self.host, self.staged_synth, &frag)?;
                let handle = self.code_store.insert_expr(Arc::new(frag));
                Ok(EvalFlow::Value(VmVal::code(handle)))
            }
            ExprView::SpliceExpr { code, .. } => {
                let code_val = match self.eval_expr_tier0(body, code)? {
                    EvalFlow::Value(v) => v,
                    flow => return Ok(flow),
                };
                let handle = code_val.as_code().ok_or_else(|| {
                    VmError::CmttError("splice operand is not a CMTT code handle".into())
                })?;
                let frag = Arc::clone(self.code_store.get_expr(handle)?);
                let val = self.eval_body_val(&Arc::new(frag.ir.clone()), &[])?;
                Ok(EvalFlow::Value(val))
            }
            _ => Err(VmError::UnsupportedOp(body.op(expr))),
        }
    }

    // ========================================================================
    // TIER 1: Compact 32-bit `ComptimeBytecode` Register VM Loop
    // ========================================================================

    fn exec_bytecode_val(&mut self, bc: &ComptimeBytecode, args: &[VmVal]) -> VmResult<VmVal> {
        self.exec_bytecode_val_with_captures(bc, args, &[])
    }

    fn exec_bytecode_val_with_captures(
        &mut self,
        bc: &ComptimeBytecode,
        args: &[VmVal],
        captures: &[(LocalIdx, TermId)],
    ) -> VmResult<VmVal> {
        let body = Arc::clone(&bc.source_body);
        self.push_frame(&body, args)?;
        for &(loc, term) in captures {
            self.init_local(&body, loc, VmVal::term(term))?;
        }
        let res = self.exec_bytecode_loop(bc, &body);
        self.pop_frame();
        res
    }

    fn exec_bytecode_loop(&mut self, bc: &ComptimeBytecode, body: &Arc<BodyIr>) -> VmResult<VmVal> {
        let mut regs: Vec<VmVal> = vec![VmVal::UNINIT; bc.reg_count as usize];
        let mut pc: usize = 0;
        let code = &bc.code;
        let wide = &bc.wide_imm;
        let consts = &bc.const_terms;
        let tid = self.host.tid();

        while pc < code.len() {
            self.budget.charge(1)?;
            let word = code[pc];
            pc += 1;

            let raw_op = decode_op(word);
            let (op, dst, a, b, imm16) = if raw_op == bc_op::WIDE_OP {
                let is_ad = decode_dst(word) != 0;
                let widx = decode_imm16(word) as usize;
                let (real_op, r_dst, r_a, r_b) = unpack_wide_abc(wide[widx]);
                if is_ad {
                    (real_op, r_dst as usize, 0usize, 0usize, r_a)
                } else {
                    (real_op, r_dst as usize, r_a as usize, r_b as usize, 0u16)
                }
            } else {
                (
                    raw_op,
                    decode_dst(word) as usize,
                    decode_a(word) as usize,
                    decode_b(word) as usize,
                    decode_imm16(word),
                )
            };

            match op {
                bc_op::NOP => {}
                bc_op::LOAD_CONST => {
                    regs[dst] = VmVal::term(consts[imm16 as usize]);
                }
                bc_op::LOAD_UNIT => {
                    regs[dst] = VmVal::UNIT;
                }
                bc_op::LOAD_BOOL => {
                    regs[dst] = VmVal::bool(imm16 != 0);
                }
                bc_op::LOAD_LOCAL => {
                    regs[dst] = self.read_local_val(LocalIdx(u32::from(imm16)))?;
                }
                bc_op::STORE_LOCAL => {
                    self.init_local(body, LocalIdx(u32::from(imm16)), regs[dst])?;
                }
                bc_op::ASSIGN_LOCAL => {
                    self.assign_local(body, LocalIdx(u32::from(imm16)), regs[dst])?;
                }
                bc_op::MOV => {
                    regs[dst] = regs[a];
                }
                bc_op::JUMP => {
                    pc = wide[imm16 as usize] as usize;
                }
                bc_op::JUMP_IF_FALSE => {
                    let cond = self.freeze_to_term(regs[dst], FreezeMode::MaterializeClosed)?;
                    if cond == TermId::VAL_FALSE {
                        pc = wide[imm16 as usize] as usize;
                    } else if cond != TermId::VAL_TRUE {
                        return Err(VmError::TypeMismatch {
                            expected: "bool",
                            detail: format!("branch condition was {:?}", self.pool().view(cond)),
                        });
                    }
                }
                bc_op::JUMP_IF_TRUE => {
                    let cond = self.freeze_to_term(regs[dst], FreezeMode::MaterializeClosed)?;
                    if cond == TermId::VAL_TRUE {
                        pc = wide[imm16 as usize] as usize;
                    } else if cond != TermId::VAL_FALSE {
                        return Err(VmError::TypeMismatch {
                            expected: "bool",
                            detail: format!("branch condition was {:?}", self.pool().view(cond)),
                        });
                    }
                }
                bc_op::RET => {
                    return Ok(regs[dst]);
                }
                bc_op::RET_UNIT => {
                    return Ok(VmVal::UNIT);
                }
                bc_op::INT_NEG => {
                    let w = wide[imm16 as usize];
                    let src = (w & 0xFFFF) as usize;
                    let ty = TermId((w >> 32) as u32);
                    let v = self.freeze_to_term(regs[src], FreezeMode::MaterializeClosed)?;
                    let target = self.host.target_data();
                    let r = eval_int_neg(
                        self.host.pool(),
                        tid,
                        target,
                        &mut self.budget,
                        &mut self.target_sensitive,
                        v,
                        ty,
                    )?;
                    regs[dst] = VmVal::term(r);
                }
                bc_op::INT_BIN => {
                    let idx = imm16 as usize;
                    let w0 = wide[idx];
                    let ty = TermId(wide[idx + 1] as u32);
                    let int_op =
                        IntegerOp::from_raw_op(RawOp(RawOp::INT_ADD.0 + (w0 & 0xFF) as u8))
                            .ok_or(VmError::UnsupportedOp(RawOp::INT_ADD))?;
                    let lr = ((w0 >> 8) & 0xFFFF) as usize;
                    let rr = ((w0 >> 24) & 0xFFFF) as usize;
                    let l = self.freeze_to_term(regs[lr], FreezeMode::MaterializeClosed)?;
                    let r = self.freeze_to_term(regs[rr], FreezeMode::MaterializeClosed)?;
                    let target = self.host.target_data();
                    let res = eval_int_binary(
                        self.host.pool(),
                        tid,
                        target,
                        &mut self.budget,
                        &mut self.target_sensitive,
                        int_op,
                        l,
                        r,
                        ty,
                    )?;
                    regs[dst] = VmVal::term(res);
                }
                bc_op::FLOAT_NEG => {
                    let v = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                    let res = eval_float_neg(self.host.pool(), tid, &mut self.budget, v)?;
                    regs[dst] = VmVal::term(res);
                }
                bc_op::FLOAT_BIN => {
                    let w0 = wide[imm16 as usize];
                    let flt_op =
                        FloatOp::from_raw_op(RawOp(RawOp::FLOAT_ADD.0 + (w0 & 0xFF) as u8))
                            .ok_or(VmError::UnsupportedOp(RawOp::FLOAT_ADD))?;
                    let lr = ((w0 >> 8) & 0xFFFF) as usize;
                    let rr = ((w0 >> 24) & 0xFFFF) as usize;
                    let l = self.freeze_to_term(regs[lr], FreezeMode::MaterializeClosed)?;
                    let r = self.freeze_to_term(regs[rr], FreezeMode::MaterializeClosed)?;
                    let res =
                        eval_float_binary(self.host.pool(), tid, &mut self.budget, flt_op, l, r)?;
                    regs[dst] = VmVal::term(res);
                }
                bc_op::SCALAR_EQ => {
                    let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                    let r = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                    let res = eval_scalar_eq(self.host.pool(), &mut self.budget, l, r)?;
                    regs[dst] = VmVal::term(res);
                }
                bc_op::TEMPLATE_EQ | bc_op::TYPE_EQUAL => {
                    let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                    let r = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                    regs[dst] = VmVal::term(eval_type_equal(l, r));
                }
                bc_op::SCALAR_LE | bc_op::SCALAR_LT | bc_op::SCALAR_GT | bc_op::SCALAR_GE => {
                    let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                    let r = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                    let ord = eval_scalar_cmp(self.host.pool(), &mut self.budget, l, r)?;
                    let hit = match (op, ord) {
                        (bc_op::SCALAR_LE, Some(o)) => o != std::cmp::Ordering::Greater,
                        (bc_op::SCALAR_LT, Some(o)) => o == std::cmp::Ordering::Less,
                        (bc_op::SCALAR_GT, Some(o)) => o == std::cmp::Ordering::Greater,
                        (bc_op::SCALAR_GE, Some(o)) => o != std::cmp::Ordering::Less,
                        _ => false,
                    };
                    regs[dst] = VmVal::bool(hit);
                }
                bc_op::BIT_EQ => {
                    let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                    let r = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                    regs[dst] = VmVal::term(eval_bit_eq(self.pool(), l, r)?);
                }
                bc_op::NOT => {
                    let v = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                    if v == TermId::VAL_TRUE {
                        regs[dst] = VmVal::FALSE;
                    } else if v == TermId::VAL_FALSE {
                        regs[dst] = VmVal::TRUE;
                    } else {
                        let bv = crate::ops_kernel::term_to_bitvec(
                            self.host.pool(),
                            v,
                            &mut self.budget,
                        )?;
                        let inv = self.budget.with_runtime_budget(|bud| bv.not(bud))?;
                        regs[dst] =
                            VmVal::term(crate::ops_kernel::bitvec_to_term(self.pool(), tid, &inv));
                    }
                }
                bc_op::BIT_INDEX => {
                    let v = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                    let i = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                    let res = eval_bit_index(self.host.pool(), tid, &mut self.budget, v, i)?;
                    regs[dst] = VmVal::term(res);
                }
                bc_op::BIT_CONCAT => {
                    let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                    let r = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                    let res = eval_bit_concat(self.host.pool(), tid, &mut self.budget, l, r)?;
                    regs[dst] = VmVal::term(res);
                }
                bc_op::BIT_SLICE => {
                    let idx = imm16 as usize;
                    let vr = wide[idx] as usize;
                    let bounds = wide[idx + 1];
                    let start = bounds as u32;
                    let end = (bounds >> 32) as u32;
                    let v = self.freeze_to_term(regs[vr], FreezeMode::MaterializeClosed)?;
                    let res =
                        eval_bit_slice(self.host.pool(), tid, &mut self.budget, v, start, end)?;
                    regs[dst] = VmVal::term(res);
                }
                bc_op::BIT_WINDOW => {
                    let w = wide[imm16 as usize];
                    let vr = (w & 0xFFFF) as usize;
                    let sr = ((w >> 16) & 0xFFFF) as usize;
                    let er = ((w >> 32) & 0xFFFF) as usize;
                    let v = self.freeze_to_term(regs[vr], FreezeMode::MaterializeClosed)?;
                    let s = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                    let e = self.freeze_to_term(regs[er], FreezeMode::MaterializeClosed)?;
                    let res = eval_bit_window(self.host.pool(), tid, &mut self.budget, v, s, e)?;
                    regs[dst] = VmVal::term(res);
                }
                bc_op::OPT_PRESENT => {
                    let w = wide[imm16 as usize];
                    let sr = (w & 0xFFFF) as usize;
                    let ty = TermId((w >> 32) as u32);
                    let v = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                    regs[dst] = VmVal::term(eval_optional_present(self.pool(), tid, ty, v));
                }
                bc_op::OPT_ABSENT => {
                    let ty = consts[imm16 as usize];
                    regs[dst] = VmVal::term(eval_optional_absent(self.pool(), tid, ty));
                }
                bc_op::ERR_CONVERT => {
                    let w = wide[imm16 as usize];
                    let conv = body_ir::ErrorConversion::from_u8((w & 0xFF) as u8)
                        .ok_or(VmError::UnsupportedOp(RawOp::ERROR_CONVERT))?;
                    let sr = ((w >> 8) & 0xFFFF) as usize;
                    let ty = TermId((w >> 32) as u32);
                    let v = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                    let res = eval_error_convert(self.pool(), tid, conv, v, ty)?;
                    regs[dst] = VmVal::term(res);
                }
                bc_op::MAKE_TUPLE => {
                    let (_, arg_regs) = read_wide_reg_list(wide, imm16 as usize);
                    let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(arg_regs.len());
                    for r in arg_regs {
                        vals.push(
                            self.freeze_to_term(regs[r as usize], FreezeMode::MaterializeClosed)?,
                        );
                    }
                    regs[dst] =
                        VmVal::term(self.pool().intern_term(tid, &TermKey::ValTuple(&vals)));
                }
                bc_op::MAKE_LIST => {
                    let (ty_raw, arg_regs) = read_wide_reg_list(wide, imm16 as usize);
                    let ty = TermId(ty_raw as u32);
                    let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(arg_regs.len());
                    for r in arg_regs {
                        vals.push(
                            self.freeze_to_term(regs[r as usize], FreezeMode::MaterializeClosed)?,
                        );
                    }
                    regs[dst] = VmVal::term(
                        self.pool()
                            .intern_term(tid, &TermKey::ValListConcat { ty, parts: &vals }),
                    );
                }
                bc_op::MAKE_RECORD => {
                    let (ty_raw, arg_regs) = read_wide_reg_list(wide, imm16 as usize);
                    let ty = TermId(ty_raw as u32);
                    let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(arg_regs.len());
                    for r in arg_regs {
                        vals.push(
                            self.freeze_to_term(regs[r as usize], FreezeMode::MaterializeClosed)?,
                        );
                    }
                    regs[dst] = VmVal::term(self.pool().intern_term(
                        tid,
                        &TermKey::ValNominal {
                            ty,
                            variant: None,
                            fields: &vals,
                        },
                    ));
                }
                bc_op::MAKE_VARIANT => {
                    let (meta, arg_regs) = read_wide_reg_list(wide, imm16 as usize);
                    let ty = TermId(meta as u32);
                    let index = (meta >> 32) as u32;
                    let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(arg_regs.len());
                    for r in arg_regs {
                        vals.push(
                            self.freeze_to_term(regs[r as usize], FreezeMode::MaterializeClosed)?,
                        );
                    }
                    regs[dst] = VmVal::term(self.pool().intern_term(
                        tid,
                        &TermKey::ValNominal {
                            ty,
                            variant: Some(index),
                            fields: &vals,
                        },
                    ));
                }
                bc_op::FIELD => {
                    let idx = imm16 as usize;
                    let w0 = wide[idx];
                    let sr = (w0 & 0xFFFF) as usize;
                    let field_idx = (w0 >> 32) as u32;
                    let opt_decl = OptDeclId(wide[idx + 1] as u32);
                    let v = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                    let f = eval_field_read(self.pool(), v, field_idx, opt_decl.get())?;
                    regs[dst] = VmVal::term(f);
                }
                bc_op::NAMED_FIELD => {
                    let w = wide[imm16 as usize];
                    let sr = (w & 0xFFFF) as usize;
                    let sym = SymId((w >> 32) as u32);
                    let v = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                    let f = self.read_named_field_resolved(v, sym)?;
                    regs[dst] = VmVal::term(f);
                }
                bc_op::LIST_INDEX => {
                    let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                    let i = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                    regs[dst] = VmVal::term(eval_type_list_index(self.pool(), l, i)?);
                }
                bc_op::LIST_CONCAT => {
                    let w = wide[imm16 as usize];
                    let lr = (w & 0xFFFF) as usize;
                    let rr = ((w >> 16) & 0xFFFF) as usize;
                    let ty = TermId((w >> 32) as u32);
                    let l = self.freeze_to_term(regs[lr], FreezeMode::MaterializeClosed)?;
                    let r = self.freeze_to_term(regs[rr], FreezeMode::MaterializeClosed)?;
                    regs[dst] = VmVal::term(eval_list_concat(self.pool(), tid, l, r, ty)?);
                }
                bc_op::TUPLE_APPEND => {
                    let t = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                    let e = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                    regs[dst] = VmVal::term(eval_tuple_append(self.pool(), tid, t, e)?);
                }
                bc_op::UNARY_CONV => {
                    let w = wide[imm16 as usize];
                    let conv = UnaryConvOp::from_u8((w & 0xFF) as u8)
                        .ok_or(VmError::UnsupportedOp(RawOp::UNARY_CONV))?;
                    let sr = ((w >> 8) & 0xFFFF) as usize;
                    let ty = TermId((w >> 32) as u32);
                    let v = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                    let target = self.host.target_data();
                    let res = eval_unary_conv(
                        self.host.pool(),
                        tid,
                        target,
                        &mut self.budget,
                        &mut self.target_sensitive,
                        conv,
                        v,
                        ty,
                    )?;
                    regs[dst] = VmVal::term(res);
                }
                bc_op::CALL_SIMPLE => {
                    let (callee_reg, arg_regs) = read_wide_reg_list(wide, imm16 as usize);
                    let callee_val = regs[callee_reg as usize];
                    let mut call_args: SmallVec<[VmVal; 8]> =
                        SmallVec::with_capacity(arg_regs.len());
                    for r in arg_regs {
                        call_args.push(regs[r as usize]);
                    }
                    regs[dst] = self.call_vm_value(callee_val, &call_args)?;
                }
                bc_op::EVAL_EXPR_NODE => {
                    let inst_pc = (pc - 1) as u32;
                    let expr_id = ExprId(wide[imm16 as usize] as u32);
                    match self.eval_expr_tier0(body, expr_id)? {
                        EvalFlow::Value(v) => regs[dst] = v,
                        EvalFlow::Return(v) => return Ok(v),
                        EvalFlow::Break(lbl) => {
                            if let Some(desc) = bc.find_enclosing_loop(inst_pc, lbl) {
                                pc = desc.exit_pc as usize;
                            } else {
                                return Err(VmError::InvalidControlFlow("break from bridged node"));
                            }
                        }
                        EvalFlow::Continue(lbl) => {
                            if let Some(desc) = bc.find_enclosing_loop(inst_pc, lbl) {
                                pc = desc.header_pc as usize;
                            } else {
                                return Err(VmError::InvalidControlFlow(
                                    "continue from bridged node",
                                ));
                            }
                        }
                    }
                }
                bc_op::REJECT_PTR => {
                    return Err(reject_pointer_op(RawOp(imm16 as u8)));
                }
                bc_op::HOST_OBSERVE => {
                    let (op_id_raw, arg_regs) = read_wide_reg_list(wide, imm16 as usize);
                    let mut arg_terms: SmallVec<[TermId; 4]> =
                        SmallVec::with_capacity(arg_regs.len());
                    for r in arg_regs {
                        arg_terms.push(
                            self.freeze_to_term(regs[r as usize], FreezeMode::MaterializeClosed)?,
                        );
                    }
                    let req = self.decode_host_request(op_id_raw as u32, &arg_terms)?;
                    match self.host.observe_host_request(&req) {
                        HostObserve::Ready(reply) => {
                            regs[dst] = self.apply_host_reply_to_val(reply)?;
                        }
                        HostObserve::Suspend(sreq) => {
                            return Err(VmError::Suspended(Box::new(sreq)));
                        }
                    }
                }
                other => {
                    return Err(VmError::UnsupportedOp(RawOp(other)));
                }
            }
        }

        Ok(VmVal::UNIT)
    }

    /// Capture the full active VM state into an owned `'static` [`SuspendedVmFrame`]
    /// (zero-copy moves of `frames`, `slots`, `code_store`, `closures`, `effect_handlers`).
    fn capture_suspended_frame(
        &mut self,
        activations: Vec<BytecodeActivation>,
        resume_action: ResumeAction,
        suspend_count: u32,
    ) -> SuspendedVmFrame {
        SuspendedVmFrame {
            activations,
            frames: std::mem::take(&mut self.frames),
            slots: std::mem::take(&mut self.slots),
            budget: self.budget.clone(),
            code_store: std::mem::take(&mut self.code_store),
            closures: std::mem::take(&mut self.closures),
            effect_handlers: std::mem::take(&mut self.effect_handlers),
            allow_memoize: self.allow_memoize,
            target_sensitive: self.target_sensitive,
            resume_action,
            suspend_count,
        }
    }

    /// Decode a `comptime_intrinsic::HOST_OBSERVE_*` call into a typed [`HostRequest`].
    fn decode_host_request(&self, op_id: u32, arg_terms: &[TermId]) -> VmResult<HostRequest> {
        let read_u32 = |idx: usize, label: &str| -> VmResult<u32> {
            let t = *arg_terms.get(idx).ok_or_else(|| {
                VmError::InvalidOperation(format!("host observe missing {label} argument"))
            })?;
            Ok(term_to_usize(self.pool(), t)? as u32)
        };
        match op_id {
            comptime_intrinsic::HOST_OBSERVE_INFER_VAR => {
                let meta_id = read_u32(0, "meta_id")?;
                Ok(HostRequest::ResolveInferVar {
                    meta: MetaId(meta_id),
                })
            }
            comptime_intrinsic::HOST_OBSERVE_TYPE_INPUT => {
                let (call_site, slot, label) = if arg_terms.len() == 1 {
                    (0u32, read_u32(0, "slot")?, None)
                } else {
                    let cs = read_u32(0, "call_site")?;
                    let sl = read_u32(1, "slot")?;
                    let lbl = arg_terms.get(2).and_then(|&t| match self.pool().view(t) {
                        TermData::ValSymbol(sym) => Some(sym),
                        _ => None,
                    });
                    (cs, sl, lbl)
                };
                Ok(HostRequest::ResolveTypeInput {
                    call_site,
                    slot,
                    label,
                })
            }
            comptime_intrinsic::HOST_OBSERVE_TRAIT_OBLIGATION => {
                let trait_decl = DeclId(read_u32(0, "trait_decl")?);
                let subject = *arg_terms.get(1).ok_or_else(|| {
                    VmError::InvalidOperation(
                        "host observe trait obligation missing subject".into(),
                    )
                })?;
                let member = if arg_terms.len() >= 3 {
                    Some(DeclId(read_u32(2, "member")?))
                } else {
                    None
                };
                Ok(HostRequest::ResolveTraitObligation {
                    trait_decl,
                    subject,
                    member,
                })
            }
            comptime_intrinsic::HOST_OBSERVE_PENDING_DECL => {
                let decl = DeclId(read_u32(0, "decl")?);
                Ok(HostRequest::ResolvePendingDecl { decl })
            }
            comptime_intrinsic::HOST_OBSERVE_LOCAL_VALUE => {
                let local = LocalIdx(read_u32(0, "local")?);
                Ok(HostRequest::ResolveLocalValue { local })
            }
            comptime_intrinsic::HOST_OBSERVE_CUSTOM => {
                let tag = read_u32(0, "tag")?;
                let payload = arg_terms.get(1).copied().unwrap_or(TermId::VAL_UNIT);
                Ok(HostRequest::Custom { tag, payload })
            }
            _ => Err(VmError::InvalidOperation(format!(
                "unknown host observe op_id {op_id}"
            ))),
        }
    }

    fn apply_host_reply_to_val(&self, reply: HostReply) -> VmResult<VmVal> {
        match reply {
            HostReply::Term(t) => Ok(VmVal::term(t)),
            HostReply::Val(v) => Ok(v),
            HostReply::Decl(decl) => {
                let tid = self.host.tid();
                let fn_t = self
                    .pool()
                    .intern_term(tid, &TermKey::ValFunction { decl, args: &[] });
                Ok(VmVal::term(fn_t))
            }
            HostReply::Ready => Ok(VmVal::UNIT),
            HostReply::Failed(e) => Err(e),
        }
    }

    /// Execute one non-control-flow bytecode instruction on `regs`.
    #[allow(clippy::too_many_arguments)]
    fn exec_bc_data_inst(
        &mut self,
        op: u8,
        dst: usize,
        a: usize,
        b: usize,
        imm16: u16,
        body: &Arc<BodyIr>,
        wide: &[u64],
        consts: &[TermId],
        regs: &mut [VmVal],
    ) -> VmResult<()> {
        let tid = self.host.tid();
        match op {
            bc_op::NOP => {}
            bc_op::LOAD_CONST => {
                regs[dst] = VmVal::term(consts[imm16 as usize]);
            }
            bc_op::LOAD_UNIT => {
                regs[dst] = VmVal::UNIT;
            }
            bc_op::LOAD_BOOL => {
                regs[dst] = VmVal::bool(imm16 != 0);
            }
            bc_op::LOAD_LOCAL => {
                regs[dst] = self.read_local_val(LocalIdx(u32::from(imm16)))?;
            }
            bc_op::STORE_LOCAL => {
                self.init_local(body, LocalIdx(u32::from(imm16)), regs[dst])?;
            }
            bc_op::ASSIGN_LOCAL => {
                self.assign_local(body, LocalIdx(u32::from(imm16)), regs[dst])?;
            }
            bc_op::MOV => {
                regs[dst] = regs[a];
            }
            bc_op::INT_NEG => {
                let w = wide[imm16 as usize];
                let src = (w & 0xFFFF) as usize;
                let ty = TermId((w >> 32) as u32);
                let v = self.freeze_to_term(regs[src], FreezeMode::MaterializeClosed)?;
                let target = self.host.target_data();
                let r = eval_int_neg(
                    self.host.pool(),
                    tid,
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    v,
                    ty,
                )?;
                regs[dst] = VmVal::term(r);
            }
            bc_op::INT_BIN => {
                let idx = imm16 as usize;
                let w0 = wide[idx];
                let ty = TermId(wide[idx + 1] as u32);
                let int_op = IntegerOp::from_raw_op(RawOp(RawOp::INT_ADD.0 + (w0 & 0xFF) as u8))
                    .ok_or(VmError::UnsupportedOp(RawOp::INT_ADD))?;
                let lr = ((w0 >> 8) & 0xFFFF) as usize;
                let rr = ((w0 >> 24) & 0xFFFF) as usize;
                let l = self.freeze_to_term(regs[lr], FreezeMode::MaterializeClosed)?;
                let r = self.freeze_to_term(regs[rr], FreezeMode::MaterializeClosed)?;
                let target = self.host.target_data();
                let res = eval_int_binary(
                    self.host.pool(),
                    tid,
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    int_op,
                    l,
                    r,
                    ty,
                )?;
                regs[dst] = VmVal::term(res);
            }
            bc_op::FLOAT_NEG => {
                let v = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                let res = eval_float_neg(self.host.pool(), tid, &mut self.budget, v)?;
                regs[dst] = VmVal::term(res);
            }
            bc_op::FLOAT_BIN => {
                let w0 = wide[imm16 as usize];
                let flt_op = FloatOp::from_raw_op(RawOp(RawOp::FLOAT_ADD.0 + (w0 & 0xFF) as u8))
                    .ok_or(VmError::UnsupportedOp(RawOp::FLOAT_ADD))?;
                let lr = ((w0 >> 8) & 0xFFFF) as usize;
                let rr = ((w0 >> 24) & 0xFFFF) as usize;
                let l = self.freeze_to_term(regs[lr], FreezeMode::MaterializeClosed)?;
                let r = self.freeze_to_term(regs[rr], FreezeMode::MaterializeClosed)?;
                let res = eval_float_binary(self.host.pool(), tid, &mut self.budget, flt_op, l, r)?;
                regs[dst] = VmVal::term(res);
            }
            bc_op::SCALAR_EQ => {
                let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                let r = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                let res = eval_scalar_eq(self.host.pool(), &mut self.budget, l, r)?;
                regs[dst] = VmVal::term(res);
            }
            bc_op::TEMPLATE_EQ | bc_op::TYPE_EQUAL => {
                let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                let r = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                regs[dst] = VmVal::term(eval_type_equal(l, r));
            }
            bc_op::SCALAR_LE | bc_op::SCALAR_LT | bc_op::SCALAR_GT | bc_op::SCALAR_GE => {
                let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                let r = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                let ord = eval_scalar_cmp(self.host.pool(), &mut self.budget, l, r)?;
                let hit = match (op, ord) {
                    (bc_op::SCALAR_LE, Some(o)) => o != std::cmp::Ordering::Greater,
                    (bc_op::SCALAR_LT, Some(o)) => o == std::cmp::Ordering::Less,
                    (bc_op::SCALAR_GT, Some(o)) => o == std::cmp::Ordering::Greater,
                    (bc_op::SCALAR_GE, Some(o)) => o != std::cmp::Ordering::Less,
                    _ => false,
                };
                regs[dst] = VmVal::bool(hit);
            }
            bc_op::BIT_EQ => {
                let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                let r = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                regs[dst] = VmVal::term(eval_bit_eq(self.pool(), l, r)?);
            }
            bc_op::NOT => {
                let v = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                if v == TermId::VAL_TRUE {
                    regs[dst] = VmVal::FALSE;
                } else if v == TermId::VAL_FALSE {
                    regs[dst] = VmVal::TRUE;
                } else {
                    let bv =
                        crate::ops_kernel::term_to_bitvec(self.host.pool(), v, &mut self.budget)?;
                    let inv = self.budget.with_runtime_budget(|bud| bv.not(bud))?;
                    regs[dst] =
                        VmVal::term(crate::ops_kernel::bitvec_to_term(self.pool(), tid, &inv));
                }
            }
            bc_op::BIT_INDEX => {
                let v = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                let i = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                let res = eval_bit_index(self.host.pool(), tid, &mut self.budget, v, i)?;
                regs[dst] = VmVal::term(res);
            }
            bc_op::BIT_CONCAT => {
                let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                let r = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                let res = eval_bit_concat(self.host.pool(), tid, &mut self.budget, l, r)?;
                regs[dst] = VmVal::term(res);
            }
            bc_op::BIT_SLICE => {
                let idx = imm16 as usize;
                let vr = wide[idx] as usize;
                let bounds = wide[idx + 1];
                let start = bounds as u32;
                let end = (bounds >> 32) as u32;
                let v = self.freeze_to_term(regs[vr], FreezeMode::MaterializeClosed)?;
                let res = eval_bit_slice(self.host.pool(), tid, &mut self.budget, v, start, end)?;
                regs[dst] = VmVal::term(res);
            }
            bc_op::BIT_WINDOW => {
                let w = wide[imm16 as usize];
                let vr = (w & 0xFFFF) as usize;
                let sr = ((w >> 16) & 0xFFFF) as usize;
                let er = ((w >> 32) & 0xFFFF) as usize;
                let v = self.freeze_to_term(regs[vr], FreezeMode::MaterializeClosed)?;
                let s = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                let e = self.freeze_to_term(regs[er], FreezeMode::MaterializeClosed)?;
                let res = eval_bit_window(self.host.pool(), tid, &mut self.budget, v, s, e)?;
                regs[dst] = VmVal::term(res);
            }
            bc_op::OPT_PRESENT => {
                let w = wide[imm16 as usize];
                let sr = (w & 0xFFFF) as usize;
                let ty = TermId((w >> 32) as u32);
                let v = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                regs[dst] = VmVal::term(eval_optional_present(self.pool(), tid, ty, v));
            }
            bc_op::OPT_ABSENT => {
                let ty = consts[imm16 as usize];
                regs[dst] = VmVal::term(eval_optional_absent(self.pool(), tid, ty));
            }
            bc_op::ERR_CONVERT => {
                let w = wide[imm16 as usize];
                let conv = body_ir::ErrorConversion::from_u8((w & 0xFF) as u8)
                    .ok_or(VmError::UnsupportedOp(RawOp::ERROR_CONVERT))?;
                let sr = ((w >> 8) & 0xFFFF) as usize;
                let ty = TermId((w >> 32) as u32);
                let v = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                let res = eval_error_convert(self.pool(), tid, conv, v, ty)?;
                regs[dst] = VmVal::term(res);
            }
            bc_op::MAKE_TUPLE => {
                let (_, arg_regs) = read_wide_reg_list(wide, imm16 as usize);
                let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(arg_regs.len());
                for r in arg_regs {
                    vals.push(
                        self.freeze_to_term(regs[r as usize], FreezeMode::MaterializeClosed)?,
                    );
                }
                regs[dst] = VmVal::term(self.pool().intern_term(tid, &TermKey::ValTuple(&vals)));
            }
            bc_op::MAKE_LIST => {
                let (ty_raw, arg_regs) = read_wide_reg_list(wide, imm16 as usize);
                let ty = TermId(ty_raw as u32);
                let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(arg_regs.len());
                for r in arg_regs {
                    vals.push(
                        self.freeze_to_term(regs[r as usize], FreezeMode::MaterializeClosed)?,
                    );
                }
                regs[dst] = VmVal::term(
                    self.pool()
                        .intern_term(tid, &TermKey::ValListConcat { ty, parts: &vals }),
                );
            }
            bc_op::MAKE_RECORD => {
                let (ty_raw, arg_regs) = read_wide_reg_list(wide, imm16 as usize);
                let ty = TermId(ty_raw as u32);
                let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(arg_regs.len());
                for r in arg_regs {
                    vals.push(
                        self.freeze_to_term(regs[r as usize], FreezeMode::MaterializeClosed)?,
                    );
                }
                regs[dst] = VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty,
                        variant: None,
                        fields: &vals,
                    },
                ));
            }
            bc_op::MAKE_VARIANT => {
                let (meta, arg_regs) = read_wide_reg_list(wide, imm16 as usize);
                let ty = TermId(meta as u32);
                let index = (meta >> 32) as u32;
                let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(arg_regs.len());
                for r in arg_regs {
                    vals.push(
                        self.freeze_to_term(regs[r as usize], FreezeMode::MaterializeClosed)?,
                    );
                }
                regs[dst] = VmVal::term(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty,
                        variant: Some(index),
                        fields: &vals,
                    },
                ));
            }
            bc_op::FIELD => {
                let idx = imm16 as usize;
                let w0 = wide[idx];
                let sr = (w0 & 0xFFFF) as usize;
                let field_idx = (w0 >> 32) as u32;
                let opt_decl = OptDeclId(wide[idx + 1] as u32);
                let v = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                let f = eval_field_read(self.pool(), v, field_idx, opt_decl.get())?;
                regs[dst] = VmVal::term(f);
            }
            bc_op::NAMED_FIELD => {
                let w = wide[imm16 as usize];
                let sr = (w & 0xFFFF) as usize;
                let sym = SymId((w >> 32) as u32);
                let v = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                let f = self.read_named_field_resolved(v, sym)?;
                regs[dst] = VmVal::term(f);
            }
            bc_op::LIST_INDEX => {
                let l = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                let i = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                regs[dst] = VmVal::term(eval_type_list_index(self.pool(), l, i)?);
            }
            bc_op::LIST_CONCAT => {
                let w = wide[imm16 as usize];
                let lr = (w & 0xFFFF) as usize;
                let rr = ((w >> 16) & 0xFFFF) as usize;
                let ty = TermId((w >> 32) as u32);
                let l = self.freeze_to_term(regs[lr], FreezeMode::MaterializeClosed)?;
                let r = self.freeze_to_term(regs[rr], FreezeMode::MaterializeClosed)?;
                regs[dst] = VmVal::term(eval_list_concat(self.pool(), tid, l, r, ty)?);
            }
            bc_op::TUPLE_APPEND => {
                let t = self.freeze_to_term(regs[a], FreezeMode::MaterializeClosed)?;
                let e = self.freeze_to_term(regs[b], FreezeMode::MaterializeClosed)?;
                regs[dst] = VmVal::term(eval_tuple_append(self.pool(), tid, t, e)?);
            }
            bc_op::UNARY_CONV => {
                let w = wide[imm16 as usize];
                let conv = UnaryConvOp::from_u8((w & 0xFF) as u8)
                    .ok_or(VmError::UnsupportedOp(RawOp::UNARY_CONV))?;
                let sr = ((w >> 8) & 0xFFFF) as usize;
                let ty = TermId((w >> 32) as u32);
                let v = self.freeze_to_term(regs[sr], FreezeMode::MaterializeClosed)?;
                let target = self.host.target_data();
                let res = eval_unary_conv(
                    self.host.pool(),
                    tid,
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    conv,
                    v,
                    ty,
                )?;
                regs[dst] = VmVal::term(res);
            }
            bc_op::REJECT_PTR => {
                return Err(reject_pointer_op(RawOp(imm16 as u8)));
            }
            other => {
                return Err(VmError::UnsupportedOp(RawOp(other)));
            }
        }
        Ok(())
    }

    /// Resumable multi-frame bytecode execution loop.
    ///
    /// Maintains an explicit heap-owned `Vec<BytecodeActivation>` call stack so nested
    /// `comptime fn` calls, mutable `ComptimeSlots`, and `HostRequest` observations can suspend
    /// cleanly at any depth and resume later with zero re-execution of earlier prefixes!
    fn step_bytecode_activations(
        &mut self,
        mut activations: Vec<BytecodeActivation>,
        suspend_count: u32,
    ) -> VmResult<VmStepOutcome<VmVal>> {
        loop {
            let Some(top_idx) = activations.len().checked_sub(1) else {
                return Ok(VmStepOutcome::Completed(VmVal::UNIT));
            };

            let bc = Arc::clone(&activations[top_idx].bytecode);
            let body = Arc::clone(&bc.source_body);
            let pc = activations[top_idx].pc;

            if pc >= bc.code.len() {
                // Implicit fallthrough return `()` from current activation.
                let finished = activations.pop().expect("top activation");
                self.pop_frame();
                if let Some(caller) = activations.last_mut() {
                    caller.regs[finished.return_dst] = VmVal::UNIT;
                    continue;
                } else {
                    return Ok(VmStepOutcome::Completed(VmVal::UNIT));
                }
            }

            if let Err(err) = self.budget.charge(1) {
                while activations.pop().is_some() {
                    self.pop_frame();
                }
                return Err(err);
            }

            let inst_pc = pc;
            let word = bc.code[inst_pc];
            activations[top_idx].pc = inst_pc + 1;

            let raw_op = decode_op(word);
            let (op, dst, a, b, imm16) = if raw_op == bc_op::WIDE_OP {
                let is_ad = decode_dst(word) != 0;
                let widx = decode_imm16(word) as usize;
                let (real_op, r_dst, r_a, r_b) = unpack_wide_abc(bc.wide_imm[widx]);
                if is_ad {
                    (real_op, r_dst as usize, 0usize, 0usize, r_a)
                } else {
                    (real_op, r_dst as usize, r_a as usize, r_b as usize, 0u16)
                }
            } else {
                (
                    raw_op,
                    decode_dst(word) as usize,
                    decode_a(word) as usize,
                    decode_b(word) as usize,
                    decode_imm16(word),
                )
            };

            match op {
                bc_op::JUMP => {
                    activations[top_idx].pc = bc.wide_imm[imm16 as usize] as usize;
                }
                bc_op::JUMP_IF_FALSE => {
                    let val = activations[top_idx].regs[dst];
                    let cond = self.freeze_to_term(val, FreezeMode::MaterializeClosed)?;
                    if cond == TermId::VAL_FALSE {
                        activations[top_idx].pc = bc.wide_imm[imm16 as usize] as usize;
                    } else if cond != TermId::VAL_TRUE {
                        return Err(VmError::TypeMismatch {
                            expected: "bool",
                            detail: format!("branch condition was {:?}", self.pool().view(cond)),
                        });
                    }
                }
                bc_op::JUMP_IF_TRUE => {
                    let val = activations[top_idx].regs[dst];
                    let cond = self.freeze_to_term(val, FreezeMode::MaterializeClosed)?;
                    if cond == TermId::VAL_TRUE {
                        activations[top_idx].pc = bc.wide_imm[imm16 as usize] as usize;
                    } else if cond != TermId::VAL_FALSE {
                        return Err(VmError::TypeMismatch {
                            expected: "bool",
                            detail: format!("branch condition was {:?}", self.pool().view(cond)),
                        });
                    }
                }
                bc_op::RET => {
                    let ret_val = activations[top_idx].regs[dst];
                    let finished = activations.pop().expect("top activation");
                    self.pop_frame();
                    if let Some(caller) = activations.last_mut() {
                        caller.regs[finished.return_dst] = ret_val;
                    } else {
                        return Ok(VmStepOutcome::Completed(ret_val));
                    }
                }
                bc_op::RET_UNIT => {
                    let finished = activations.pop().expect("top activation");
                    self.pop_frame();
                    if let Some(caller) = activations.last_mut() {
                        caller.regs[finished.return_dst] = VmVal::UNIT;
                    } else {
                        return Ok(VmStepOutcome::Completed(VmVal::UNIT));
                    }
                }
                bc_op::HOST_OBSERVE => {
                    let (op_id_raw, arg_regs) = read_wide_reg_list(&bc.wide_imm, imm16 as usize);
                    let mut arg_terms: SmallVec<[TermId; 4]> =
                        SmallVec::with_capacity(arg_regs.len());
                    for r in arg_regs {
                        let rv = activations[top_idx].regs[r as usize];
                        arg_terms.push(self.freeze_to_term(rv, FreezeMode::MaterializeClosed)?);
                    }
                    let req = self.decode_host_request(op_id_raw as u32, &arg_terms)?;
                    match self.host.observe_host_request(&req) {
                        HostObserve::Ready(reply) => {
                            let val = self.apply_host_reply_to_val(reply)?;
                            activations[top_idx].regs[dst] = val;
                        }
                        HostObserve::Suspend(sreq) => {
                            // `pc` already advanced past `HOST_OBSERVE`; resume delivers directly to `dst`!
                            let frame = self.capture_suspended_frame(
                                activations,
                                ResumeAction::DeliverToReg { dst },
                                suspend_count + 1,
                            );
                            return Ok(VmStepOutcome::Suspended {
                                frame,
                                request: sreq,
                            });
                        }
                    }
                }
                bc_op::CALL_SIMPLE => {
                    let (callee_reg, arg_regs) = read_wide_reg_list(&bc.wide_imm, imm16 as usize);
                    let callee_val = activations[top_idx].regs[callee_reg as usize];
                    let mut call_args: SmallVec<[VmVal; 8]> =
                        SmallVec::with_capacity(arg_regs.len());
                    for r in arg_regs {
                        call_args.push(activations[top_idx].regs[r as usize]);
                    }

                    // For ordinary `comptime fn` declarations, push a resumable nested
                    // `BytecodeActivation` so suspensions inside callees preserve the entire stack!
                    let direct_fn_decl =
                        callee_val
                            .as_term()
                            .and_then(|t| match self.pool().view(t) {
                                TermData::ValFunction { decl, args } if args.is_empty() => {
                                    let is_fn = self
                                        .host
                                        .ensure_decl_meta(decl)
                                        .map(|m| m.kind != fcu::DeclKind::Const)
                                        .unwrap_or(true);
                                    is_fn.then_some(decl)
                                }
                                _ => None,
                            });

                    if let Some(callee_decl) = direct_fn_decl {
                        match self.host.ensure_comptime_body(callee_decl) {
                            Ok(callee_body) => {
                                let tid = self.host.tid();
                                let callee_bc = if let Some(cache) = self.host.bytecode_cache() {
                                    cache.get_or_compile(
                                        callee_decl,
                                        &callee_body,
                                        self.host.pool(),
                                        tid,
                                    )?
                                } else {
                                    Arc::new(compile_body_ir(
                                        Arc::clone(&callee_body),
                                        self.host.pool(),
                                        tid,
                                    )?)
                                };
                                self.push_frame(&callee_body, &call_args)?;
                                activations.push(BytecodeActivation {
                                    regs: vec![VmVal::UNINIT; callee_bc.reg_count as usize],
                                    bytecode: callee_bc,
                                    pc: 0,
                                    return_dst: dst,
                                    callee_decl: Some(callee_decl),
                                });
                            }
                            Err(VmError::Suspended(req)) => {
                                let frame = self.capture_suspended_frame(
                                    activations,
                                    ResumeAction::RetryInstruction {
                                        inst_pc,
                                        dst: Some(dst),
                                    },
                                    suspend_count + 1,
                                );
                                return Ok(VmStepOutcome::Suspended {
                                    frame,
                                    request: *req,
                                });
                            }
                            Err(e) => return Err(e),
                        }
                    } else {
                        match self.call_vm_value(callee_val, &call_args) {
                            Ok(val) => activations[top_idx].regs[dst] = val,
                            Err(VmError::Suspended(req)) => {
                                let frame = self.capture_suspended_frame(
                                    activations,
                                    ResumeAction::RetryInstruction {
                                        inst_pc,
                                        dst: Some(dst),
                                    },
                                    suspend_count + 1,
                                );
                                return Ok(VmStepOutcome::Suspended {
                                    frame,
                                    request: *req,
                                });
                            }
                            Err(e) => return Err(e),
                        }
                    }
                }
                bc_op::EVAL_EXPR_NODE => {
                    let expr_id = ExprId(bc.wide_imm[imm16 as usize] as u32);
                    match self.eval_expr_tier0(&body, expr_id) {
                        Ok(EvalFlow::Value(v)) => activations[top_idx].regs[dst] = v,
                        Ok(EvalFlow::Return(v)) => {
                            let finished = activations.pop().expect("top activation");
                            self.pop_frame();
                            if let Some(caller) = activations.last_mut() {
                                caller.regs[finished.return_dst] = v;
                            } else {
                                return Ok(VmStepOutcome::Completed(v));
                            }
                        }
                        Ok(EvalFlow::Break(lbl)) => {
                            if let Some(desc) = bc.find_enclosing_loop(inst_pc as u32, lbl) {
                                activations[top_idx].pc = desc.exit_pc as usize;
                            } else {
                                return Err(VmError::InvalidControlFlow("break from bridged node"));
                            }
                        }
                        Ok(EvalFlow::Continue(lbl)) => {
                            if let Some(desc) = bc.find_enclosing_loop(inst_pc as u32, lbl) {
                                activations[top_idx].pc = desc.header_pc as usize;
                            } else {
                                return Err(VmError::InvalidControlFlow(
                                    "continue from bridged node",
                                ));
                            }
                        }
                        Err(VmError::Suspended(req)) => {
                            let frame = self.capture_suspended_frame(
                                activations,
                                ResumeAction::RetryInstruction {
                                    inst_pc,
                                    dst: Some(dst),
                                },
                                suspend_count + 1,
                            );
                            return Ok(VmStepOutcome::Suspended {
                                frame,
                                request: *req,
                            });
                        }
                        Err(e) => return Err(e),
                    }
                }
                _ => {
                    let res = self.exec_bc_data_inst(
                        op,
                        dst,
                        a,
                        b,
                        imm16,
                        &body,
                        &bc.wide_imm,
                        &bc.const_terms,
                        &mut activations[top_idx].regs,
                    );
                    if let Err(err) = res {
                        match err {
                            VmError::Suspended(req) => {
                                let frame = self.capture_suspended_frame(
                                    activations,
                                    ResumeAction::RetryInstruction {
                                        inst_pc,
                                        dst: Some(dst),
                                    },
                                    suspend_count + 1,
                                );
                                return Ok(VmStepOutcome::Suspended {
                                    frame,
                                    request: *req,
                                });
                            }
                            other => return Err(other),
                        }
                    }
                }
            }
        }
    }

    // ========================================================================
    // Shared Helper Kernels (Used by Both Tier 0 and Tier 1)
    // ========================================================================

    fn eval_pair_terms(
        &mut self,
        body: &Arc<BodyIr>,
        left: ExprId,
        right: ExprId,
    ) -> VmResult<Result<(TermId, TermId), EvalFlow>> {
        let l = match self.eval_expr_tier0(body, left)? {
            EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
            flow => return Ok(Err(flow)),
        };
        let r = match self.eval_expr_tier0(body, right)? {
            EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
            flow => return Ok(Err(flow)),
        };
        Ok(Ok((l, r)))
    }

    fn eval_expr_as_slot_ref(
        &mut self,
        body: &Arc<BodyIr>,
        expr: ExprId,
        rebind: bool,
    ) -> VmResult<SlotRefId> {
        let mut path: SmallVec<[FieldPathSeg; 8]> = SmallVec::new();
        let mut cur = expr;
        loop {
            match body.expr_view(cur) {
                ExprView::Local(local) => {
                    path.reverse();
                    let root_ref = self.borrow_local_as_ref(body, local, rebind)?;
                    if path.is_empty() {
                        return Ok(root_ref);
                    }
                    return self.slots.project_ref(root_ref, &path, rebind);
                }
                ExprView::Field {
                    value,
                    declaration,
                    index,
                } => {
                    let seg = match declaration.get() {
                        Some(d) => FieldPathSeg::nominal(d, index),
                        None => FieldPathSeg::anonymous(index),
                    };
                    path.push(seg);
                    cur = value;
                }
                ExprView::AnonField { value, index, .. } => {
                    path.push(FieldPathSeg::anonymous(index));
                    cur = value;
                }
                ExprView::NamedField { value, name } => {
                    let mut base_ty = body.ty(value).core;
                    let mut resolved =
                        nominal_or_record_fields(self.host, self.staged_synth, base_ty)
                            .ok()
                            .and_then(|fields| {
                                fields
                                    .iter()
                                    .enumerate()
                                    .find(|(_, f)| f.name == name)
                                    .map(|(fi, _)| (base_ty, fi as u32))
                            });
                    if resolved.is_none() {
                        if let Ok(EvalFlow::Value(v)) = self.eval_expr_tier0(body, value) {
                            if let Ok(vt) = self.freeze_to_term(v, FreezeMode::MaterializeClosed) {
                                if let TermData::ValNominal { ty: vty, .. } = self.pool().view(vt) {
                                    base_ty = vty;
                                    resolved = nominal_or_record_fields(
                                        self.host,
                                        self.staged_synth,
                                        base_ty,
                                    )
                                    .ok()
                                    .and_then(|fields| {
                                        fields
                                            .iter()
                                            .enumerate()
                                            .find(|(_, f)| f.name == name)
                                            .map(|(fi, _)| (base_ty, fi as u32))
                                    });
                                }
                            }
                        }
                    }
                    if let Some((ty_for_seg, fi)) = resolved {
                        let seg = match self.pool().view(ty_for_seg) {
                            TermData::Nominal { decl, .. } => FieldPathSeg::nominal(decl, fi),
                            _ => FieldPathSeg::anonymous(fi),
                        };
                        path.push(seg);
                        cur = value;
                        continue;
                    }
                    // Fallback: allocate an ephemeral cell if field could not be projected.
                    let val = match self.eval_expr_tier0(body, expr)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        _ => return Err(VmError::InvalidControlFlow("control flow in ref arg")),
                    };
                    let frame_depth = self.frames.last().expect("active frame").frame_depth;
                    let cell = self.slots.alloc_cell(
                        CellState::Frozen(val),
                        body.ty(expr),
                        frame_depth,
                        self.budget.max_slots,
                    )?;
                    return Ok(self.slots.make_root_ref(cell, rebind));
                }
                _ => {
                    // Temporary rvalue passed by comptime reference: allocate an ephemeral cell
                    // in the current frame so the callee receives a valid value-reference!
                    let val = match self.eval_expr_tier0(body, expr)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        _ => return Err(VmError::InvalidControlFlow("control flow in ref arg")),
                    };
                    let frame_depth = self.frames.last().expect("active frame").frame_depth;
                    let cell = self.slots.alloc_cell(
                        CellState::Frozen(val),
                        body.ty(expr),
                        frame_depth,
                        self.budget.max_slots,
                    )?;
                    return Ok(self.slots.make_root_ref(cell, rebind));
                }
            }
        }
    }

    fn call_vm_value(&mut self, callee: VmVal, args: &[VmVal]) -> VmResult<VmVal> {
        let callee_term = self.freeze_to_term(callee, FreezeMode::MaterializeClosed)?;
        match self.pool().view(callee_term) {
            TermData::ValFunction {
                decl,
                args: bound_args,
            } => {
                let is_const_builtin = self
                    .host
                    .ensure_decl_meta(decl)
                    .is_ok_and(|m| m.kind == fcu::DeclKind::Const);
                let body_expects_only_ordinary = self
                    .host
                    .ensure_comptime_body(decl)
                    .is_ok_and(|b| args.len() >= b.header.param_count as usize);
                if bound_args.is_empty() || is_const_builtin || body_expects_only_ordinary {
                    self.call_decl_val(decl, args)
                } else {
                    let mut combined: SmallVec<[VmVal; 8]> =
                        SmallVec::with_capacity(bound_args.len() + args.len());
                    for t in bound_args {
                        combined.push(VmVal::term(t));
                    }
                    combined.extend_from_slice(args);
                    self.call_decl_val(decl, &combined)
                }
            }
            TermData::ValMethod {
                interface,
                member,
                subject,
                method_args,
                ..
            } => {
                let mut resolved_opt =
                    self.host.resolve_trait_method(interface, member, subject)?;
                // Inside default trait methods (e.g. `PureComptimeIterator.all`/`position`/`fold`),
                // `subject` is the trait's abstract `Rigid(Self)`. Recover the concrete receiver
                // type from `args[0]` (reading through `SlotRef` when passed by comptime reference)
                // to dispatch dynamically to the concrete impl method!
                if resolved_opt.is_none() {
                    if let Some(&recv_val) = args.first() {
                        if let Some(dyn_subj) = self.infer_vm_val_type(recv_val) {
                            if dyn_subj != subject && dyn_subj != TermId::ANY_TYPE {
                                resolved_opt = self
                                    .host
                                    .resolve_trait_method(interface, member, dyn_subj)?;
                            }
                        }
                    }
                }
                let resolved = resolved_opt.ok_or(VmError::UnresolvedDecl(member))?;
                let body_expects_only_ordinary = self
                    .host
                    .ensure_comptime_body(resolved)
                    .is_ok_and(|b| args.len() >= b.header.param_count as usize);
                if method_args.is_empty() || body_expects_only_ordinary {
                    self.call_decl_val(resolved, args)
                } else {
                    let mut combined: SmallVec<[VmVal; 8]> =
                        SmallVec::with_capacity(method_args.len() + args.len());
                    for t in method_args {
                        combined.push(VmVal::term(t));
                    }
                    combined.extend_from_slice(args);
                    self.call_decl_val(resolved, &combined)
                }
            }
            TermData::ValStoreHandle {
                store: CLOSURE_STORE_TAG,
                index,
            } => {
                let cl = self
                    .closures
                    .get(index as usize)
                    .cloned()
                    .ok_or_else(|| VmError::InvalidOperation("stale closure handle".into()))?;
                self.invoke_live_closure(&cl, args)
            }
            other => Err(VmError::TypeMismatch {
                expected: "callable function or closure",
                detail: format!("cannot call {other:?}"),
            }),
        }
    }

    fn infer_vm_val_type(&mut self, val: VmVal) -> Option<TermId> {
        let term = match val.tag {
            VmValTag::Term => TermId(val.payload),
            VmValTag::SlotRef => {
                let ref_id = SlotRefId(val.payload);
                if let Ok(t) = self
                    .slots
                    .read_ref_term(self.host.pool(), self.host.tid(), ref_id)
                {
                    t
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        match self.pool().view(term) {
            TermData::ValNominal { ty, .. }
            | TermData::ValListConcat { ty, .. }
            | TermData::ValOptional { ty, .. }
                if ty != TermId::ANY_TYPE =>
            {
                Some(ty)
            }
            TermData::ValBool(_) => Some(TermId::BOOL),
            TermData::ValChar(_) => Some(TermId::CHAR),
            TermData::ValString(_) => Some(TermId::STR),
            TermData::ValSymbol(_) => Some(TermId::SYMBOL),
            TermData::ValInt(_) => Some(TermId::INTEGER),
            TermData::ValFloat32(_) => Some(TermId::F32),
            TermData::ValFloat64(_) => Some(TermId::F64),
            TermData::ValUnit => Some(TermId::VOID),
            _ => None,
        }
    }

    fn invoke_live_closure(&mut self, cl: &LiveClosure, args: &[VmVal]) -> VmResult<VmVal> {
        self.push_frame(&cl.source_body, &[])?;
        for &(cap_local, cap_val) in &cl.captures {
            self.init_local(&cl.source_body, cap_local, cap_val)?;
        }
        for (&param_local, &arg_val) in cl.parameters.iter().zip(args.iter()) {
            self.init_local(&cl.source_body, param_local, arg_val)?;
        }
        let res = match self.eval_expr_tier0(&cl.source_body, cl.body_expr)? {
            EvalFlow::Value(v) | EvalFlow::Return(v) => Ok(v),
            EvalFlow::Break(_) => Err(VmError::InvalidControlFlow("break escaped closure")),
            EvalFlow::Continue(_) => Err(VmError::InvalidControlFlow("continue escaped closure")),
        };
        self.pop_frame();
        res
    }

    fn invoke_effect_handler(
        &mut self,
        handler: &ActiveEffectHandler,
        scrutinee: TermId,
    ) -> VmResult<VmVal> {
        self.push_frame(&handler.source_body, &[])?;
        self.frames.last_mut().expect("active frame").locals = handler.enclosing_locals.clone();

        let mut handled: Option<VmResult<VmVal>> = None;
        for arm in &handler.arms {
            let mut bindings: SmallVec<[(LocalIdx, TermId); 8]> = SmallVec::new();
            let matched = match self.match_pat_in_body(
                &handler.source_body,
                arm.pattern,
                scrutinee,
                &mut bindings,
            ) {
                Ok(m) => m,
                Err(e) => {
                    handled = Some(Err(e));
                    break;
                }
            };
            if !matched {
                continue;
            }
            if !arm.guard.is_none() {
                match self.eval_guard_with_bindings(&handler.source_body, arm.guard, &bindings) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) => {
                        handled = Some(Err(e));
                        break;
                    }
                }
            }
            for (local, val) in bindings {
                if let Err(e) = self.init_local(&handler.source_body, local, VmVal::term(val)) {
                    handled = Some(Err(e));
                    break;
                }
            }
            if handled.is_some() {
                break;
            }
            handled = Some(match self.eval_expr_tier0(&handler.source_body, arm.body) {
                Ok(EvalFlow::Value(v) | EvalFlow::Return(v)) => Ok(v),
                Ok(_) => Err(VmError::InvalidControlFlow(
                    "unexpected break/continue in effect handler",
                )),
                Err(e) => Err(e),
            });
            break;
        }
        self.pop_frame();
        handled.unwrap_or(Err(VmError::NonExhaustiveMatch))
    }

    fn eval_intrinsic_op(
        &mut self,
        body: &Arc<BodyIr>,
        op_id: u32,
        inputs: body_ir::ExprSlice<'_>,
        result_ty: TermId,
    ) -> VmResult<EvalFlow> {
        let tid = self.host.tid();
        match op_id {
            id if comptime_intrinsic::is_host_observe(id) => {
                let mut arg_terms: SmallVec<[TermId; 4]> = SmallVec::with_capacity(inputs.len());
                for inp in inputs.iter() {
                    let v = match self.eval_expr_tier0(body, inp)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    arg_terms.push(v);
                }
                let req = self.decode_host_request(id, &arg_terms)?;
                match self.host.observe_host_request(&req) {
                    HostObserve::Ready(reply) => {
                        Ok(EvalFlow::Value(self.apply_host_reply_to_val(reply)?))
                    }
                    HostObserve::Suspend(sreq) => Err(VmError::Suspended(Box::new(sreq))),
                }
            }
            comptime_intrinsic::LIST_PUSH => {
                if inputs.len() != 2 {
                    return Err(VmError::InvalidOperation(
                        "list_push expects (list_ref, elem)".into(),
                    ));
                }
                let list_ref = self.eval_expr_as_slot_ref(body, inputs.get(0).unwrap(), false)?;
                let elem = match self.eval_expr_tier0(body, inputs.get(1).unwrap())? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let pool = self.host.pool();
                self.slots.list_push_ref(pool, list_ref, elem)?;
                Ok(EvalFlow::Value(VmVal::UNIT))
            }
            comptime_intrinsic::LIST_POP => {
                if inputs.len() != 1 {
                    return Err(VmError::InvalidOperation(
                        "list_pop expects (list_ref)".into(),
                    ));
                }
                let list_ref = self.eval_expr_as_slot_ref(body, inputs.get(0).unwrap(), false)?;
                let pool = self.host.pool();
                let popped = self.slots.list_pop_ref(pool, tid, list_ref)?;
                let opt = pool.intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: result_ty,
                        value: popped,
                    },
                );
                Ok(EvalFlow::Value(VmVal::term(opt)))
            }
            comptime_intrinsic::LIST_LEN => {
                if inputs.len() != 1 {
                    return Err(VmError::InvalidOperation(
                        "list_len expects (list_ref)".into(),
                    ));
                }
                let list_ref = self.eval_expr_as_slot_ref(body, inputs.get(0).unwrap(), false)?;
                let len = self.slots.list_len_ref(self.host.pool(), list_ref)?;
                let term = crate::ops_kernel::intern_u64_term(self.pool(), tid, len as u64);
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            comptime_intrinsic::LIST_SET => {
                if inputs.len() != 3 {
                    return Err(VmError::InvalidOperation(
                        "list_set expects (list_ref, idx, val)".into(),
                    ));
                }
                let list_ref = self.eval_expr_as_slot_ref(body, inputs.get(0).unwrap(), false)?;
                let idx_t = match self.eval_expr_tier0(body, inputs.get(1).unwrap())? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let idx = term_to_usize(self.pool(), idx_t)? as u32;
                let val = match self.eval_expr_tier0(body, inputs.get(2).unwrap())? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let pool = self.host.pool();
                self.slots.write_ref(
                    pool,
                    list_ref,
                    &[FieldPathSeg::anonymous(idx)],
                    val,
                    LocalIdx::NONE,
                )?;
                Ok(EvalFlow::Value(VmVal::UNIT))
            }
            comptime_intrinsic::TYPE_SIZE_OF
            | comptime_intrinsic::TYPE_ALIGN_OF
            | comptime_intrinsic::TYPE_STRIDE_OF
            | comptime_intrinsic::TYPE_BIT_WIDTH_OF => {
                let Some(arg_e) = inputs.get(0) else {
                    return Err(VmError::InvalidOperation(
                        "Type layout query expects 1 argument".into(),
                    ));
                };
                let ty_term = match self.eval_expr_tier0(body, arg_e)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let ptr_bytes = u64::from(self.host.target_data().pointer_bytes());
                use semantic_pool::Primitive;
                let (size, align, bits): (u64, u64, u64) = match self.pool().view(ty_term) {
                    TermData::Primitive(Primitive::Bool | Primitive::I8 | Primitive::U8) => {
                        (1, 1, 8)
                    }
                    TermData::Primitive(
                        Primitive::I16 | Primitive::U16 | Primitive::F16 | Primitive::Bf16,
                    ) => (2, 2, 16),
                    TermData::Primitive(
                        Primitive::I32 | Primitive::U32 | Primitive::F32 | Primitive::Char,
                    ) => (4, 4, 32),
                    TermData::Primitive(Primitive::I64 | Primitive::U64 | Primitive::F64) => {
                        (8, 8, 64)
                    }
                    TermData::Primitive(Primitive::I128 | Primitive::U128) => (16, 16, 128),
                    TermData::Primitive(Primitive::Isize | Primitive::Usize)
                    | TermData::Pointer(_) => (ptr_bytes, ptr_bytes, ptr_bytes * 8),
                    TermData::Primitive(Primitive::Unit | Primitive::Void | Primitive::Never) => {
                        (0, 1, 0)
                    }
                    TermData::Primitive(Primitive::Str) => {
                        (ptr_bytes * 2, ptr_bytes, ptr_bytes * 16)
                    }
                    TermData::Primitive(Primitive::BitVec(w)) => {
                        let bytes = (u64::from(w) + 7) / 8;
                        (
                            bytes,
                            bytes.next_power_of_two().min(16).max(1),
                            u64::from(w),
                        )
                    }
                    _ => (ptr_bytes, ptr_bytes, ptr_bytes * 8),
                };
                let val = match op_id {
                    comptime_intrinsic::TYPE_SIZE_OF => size,
                    comptime_intrinsic::TYPE_ALIGN_OF => align,
                    comptime_intrinsic::TYPE_STRIDE_OF => {
                        if align == 0 {
                            size
                        } else {
                            (size + align - 1) & !(align - 1)
                        }
                    }
                    _ => bits,
                };
                let term = crate::ops_kernel::intern_u64_term(self.pool(), tid, val);
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            comptime_intrinsic::TYPE_HAS_NICHE | comptime_intrinsic::TYPE_NEEDS_DROP => {
                Ok(EvalFlow::Value(VmVal::term(TermId::VAL_FALSE)))
            }
            comptime_intrinsic::TYPE_FIELD_OFFSET_OF
            | comptime_intrinsic::TYPE_VARIANT_TAG_OFFSET_OF => {
                let term = crate::ops_kernel::intern_u64_term(self.pool(), tid, 0);
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            comptime_intrinsic::TYPE_OF => {
                let arg_ty = inputs
                    .get(0)
                    .map(|e| body.ty(e).core)
                    .unwrap_or(TermId::ANY_TYPE);
                Ok(EvalFlow::Value(VmVal::term(arg_ty)))
            }
            op if op >= 0x2000_0000 => {
                let bsym = SymId(op & 0x0FFF_FFFF);
                let bname = self.pool().sym_str(bsym).to_string();
                let mut arg_terms: SmallVec<[TermId; 4]> = SmallVec::with_capacity(inputs.len());
                for a in inputs.iter() {
                    let v = match self.eval_expr_tier0(body, a)? {
                        EvalFlow::Value(v) => {
                            self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                        }
                        flow => return Ok(flow),
                    };
                    arg_terms.push(v);
                }
                let res = self.eval_named_builtin_intrinsic(&bname, &arg_terms, result_ty)?;
                Ok(EvalFlow::Value(VmVal::term(res)))
            }
            _ => Err(VmError::InvalidOperation(format!(
                "unknown comptime intrinsic op_id {op_id}"
            ))),
        }
    }

    fn eval_named_builtin_intrinsic(
        &mut self,
        bname: &str,
        args: &[TermId],
        _result_ty: TermId,
    ) -> VmResult<TermId> {
        let tid = self.host.tid();
        match bname {
            "struct_field_type" => {
                if args.len() < 2 {
                    return Ok(TermId::ANY_TYPE);
                }
                let subj = args[0];
                let field_arg = args[1];
                if let TermData::ValSymbol(fname) = self.pool().view(field_arg) {
                    match self.pool().view(subj) {
                        TermData::Nominal { decl, args: targs } => {
                            let targs_vec: SmallVec<[TermId; 8]> = targs.into_iter().collect();
                            if let Ok(hdr) = self.host.ensure_nominal_header(decl) {
                                let raw_fields: Vec<u32> =
                                    self.pool().extra_slice(hdr.fields).to_vec();
                                for pair in raw_fields.chunks_exact(2) {
                                    if SymId(pair[0]) == fname {
                                        let fty = TermId(pair[1]);
                                        return Ok(if targs_vec.is_empty() {
                                            fty
                                        } else {
                                            semantic_pool::subst_term(
                                                self.pool(),
                                                tid,
                                                fty,
                                                0,
                                                &targs_vec,
                                            )
                                        });
                                    }
                                }
                            }
                        }
                        TermData::Record(fields) => {
                            for (name, ty) in fields {
                                if name == fname {
                                    return Ok(ty);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::FieldType {
                        subject: subj,
                        field: field_arg,
                    },
                ))
            }
            "variant_field_type" => {
                if args.len() < 3 {
                    return Ok(TermId::ANY_TYPE);
                }
                let subj = args[0];
                let v_arg = args[1];
                let f_arg = args[2];
                if let (Ok(v_idx), Ok(f_idx)) = (
                    term_to_usize(self.pool(), v_arg),
                    term_to_usize(self.pool(), f_arg),
                ) {
                    if let TermData::Nominal { decl, args: targs } = self.pool().view(subj) {
                        let targs_vec: SmallVec<[TermId; 8]> = targs.into_iter().collect();
                        if let Ok(hdr) = self.host.ensure_nominal_header(decl) {
                            let raw: Vec<u32> = self.pool().extra_slice(hdr.variants).to_vec();
                            if let Some(&vcount) = raw.first() {
                                let mut pos = 1usize;
                                for vi in 0..(vcount as usize) {
                                    if pos + 3 > raw.len() {
                                        break;
                                    }
                                    let fcount = raw[pos + 2] as usize;
                                    pos += 3;
                                    if vi == v_idx
                                        && f_idx < fcount
                                        && pos + f_idx * 2 + 1 < raw.len()
                                    {
                                        let fty = TermId(raw[pos + f_idx * 2 + 1]);
                                        return Ok(if targs_vec.is_empty() {
                                            fty
                                        } else {
                                            semantic_pool::subst_term(
                                                self.pool(),
                                                tid,
                                                fty,
                                                0,
                                                &targs_vec,
                                            )
                                        });
                                    }
                                    pos += fcount * 2;
                                }
                            }
                        }
                    }
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::VariantFieldType {
                        subject: subj,
                        variant: v_arg,
                        field: f_arg,
                    },
                ))
            }
            "tuple_append_type" => {
                if args.len() < 2 {
                    return Ok(TermId::ANY_TYPE);
                }
                let tup = args[0];
                let elem = args[1];
                match self.pool().view(tup) {
                    TermData::NormalForm {
                        head,
                        sort,
                        args: targs,
                    } => {
                        let targs_vec: SmallVec<[TermId; 4]> = targs.into_iter().collect();
                        if targs_vec.len() == 1 {
                            if let TermData::ValNominal {
                                ty,
                                variant,
                                fields,
                            } = self.pool().view(targs_vec[0])
                            {
                                let mut next: SmallVec<[TermId; 8]> = fields.into_iter().collect();
                                next.push(elem);
                                let next_list = self.pool().intern_term(
                                    tid,
                                    &TermKey::ValNominal {
                                        ty,
                                        variant,
                                        fields: &next,
                                    },
                                );
                                return Ok(self.pool().intern_term(
                                    tid,
                                    &TermKey::NormalForm {
                                        head,
                                        sort,
                                        args: &[next_list],
                                    },
                                ));
                            }
                        }
                        Ok(self.pool().intern_term(
                            tid,
                            &TermKey::TupleAppend {
                                tuple: tup,
                                element: elem,
                            },
                        ))
                    }
                    TermData::Tuple(elems) => {
                        let mut next: SmallVec<[TermId; 8]> = elems.into_iter().collect();
                        next.push(elem);
                        Ok(self.pool().intern_term(tid, &TermKey::Tuple(&next)))
                    }
                    _ => Ok(self.pool().intern_term(
                        tid,
                        &TermKey::TupleAppend {
                            tuple: tup,
                            element: elem,
                        },
                    )),
                }
            }
            "try_integer_convert" => {
                if let Some(&val_term) = args.first() {
                    let inner_ty = match self.pool().view(_result_ty) {
                        TermData::Optional(i) => i,
                        _ => _result_ty,
                    };
                    let target = self.host.target_data();
                    let converted = match self.pool().view(inner_ty) {
                        TermData::Primitive(semantic_pool::Primitive::Char) => {
                            let opt_ch = term_to_usize(self.pool(), val_term)
                                .ok()
                                .and_then(|n| u32::try_from(n).ok())
                                .and_then(char::from_u32);
                            opt_ch.map(|c| self.pool().intern_term(tid, &TermKey::ValChar(c)))
                        }
                        _ => {
                            let pool = self.host.pool();
                            crate::ops_kernel::eval_unary_conv(
                                pool,
                                tid,
                                target,
                                &mut self.budget,
                                &mut self.target_sensitive,
                                body_ir::UnaryConvOp::PrimitiveConvert,
                                val_term,
                                inner_ty,
                            )
                            .ok()
                        }
                    };
                    return Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValOptional {
                            ty: _result_ty,
                            value: converted,
                        },
                    ));
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: None,
                    },
                ))
            }
            "comptime_integer_convert" => {
                if let Some(&val_term) = args.first() {
                    let target = self.host.target_data();
                    let pool = self.host.pool();
                    return crate::ops_kernel::eval_unary_conv(
                        pool,
                        tid,
                        target,
                        &mut self.budget,
                        &mut self.target_sensitive,
                        body_ir::UnaryConvOp::PrimitiveConvert,
                        val_term,
                        _result_ty,
                    );
                }
                Ok(TermId::VAL_UNIT)
            }
            "comptime_integer_div_trunc" => {
                if args.len() < 2 {
                    return Err(VmError::InvalidOperation(
                        "comptime_integer_div_trunc expects 2 arguments".into(),
                    ));
                }
                let target = self.host.target_data();
                let pool = self.host.pool();
                crate::ops_kernel::eval_int_binary(
                    pool,
                    tid,
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::IntegerOp::DivideTrunc,
                    args[0],
                    args[1],
                    _result_ty,
                )
            }
            "comptime_integer_rem_trunc" => {
                if args.len() < 2 {
                    return Err(VmError::InvalidOperation(
                        "comptime_integer_rem_trunc expects 2 arguments".into(),
                    ));
                }
                let target = self.host.target_data();
                let pool = self.host.pool();
                crate::ops_kernel::eval_int_binary(
                    pool,
                    tid,
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::IntegerOp::RemainderTrunc,
                    args[0],
                    args[1],
                    _result_ty,
                )
            }
            "comptime_float_convert" => {
                if let Some(&val_term) = args.first() {
                    let target = self.host.target_data();
                    let pool = self.host.pool();
                    return crate::ops_kernel::eval_unary_conv(
                        pool,
                        tid,
                        target,
                        &mut self.budget,
                        &mut self.target_sensitive,
                        body_ir::UnaryConvOp::ComptimeFloatConvert,
                        val_term,
                        _result_ty,
                    );
                }
                Ok(TermId::VAL_UNIT)
            }
            "integer_representation" => {
                let Some(&val_term) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "integer_representation expects 1 argument".into(),
                    ));
                };
                self.target_sensitive = true;
                let int = crate::ops_kernel::term_to_integer(self.pool(), val_term)?;
                let bits: u128 = if int.is_negative() {
                    let ptr_bits = (self.host.target_data().pointer_bytes() as u32) * 8;
                    let mask = if ptr_bits >= 128 {
                        u128::MAX
                    } else {
                        u128::MAX >> (128 - ptr_bits)
                    };
                    let signed = int.to_i128().map_err(|_| VmError::IntegerOverflow)?;
                    (signed as u128) & mask
                } else {
                    int.to_u128().map_err(|_| VmError::IntegerOverflow)?
                };
                let repr = comptime_runtime::Integer::from_u128(bits);
                Ok(crate::ops_kernel::integer_to_term(self.pool(), tid, &repr))
            }
            "str_byte_length" | "symbol_byte_length" => {
                if let Some(&s_term) = args.first() {
                    if let TermData::ValString(sym) | TermData::ValSymbol(sym) =
                        self.pool().view(s_term)
                    {
                        let len = self.pool().sym_str(sym).len() as u64;
                        return Ok(crate::ops_kernel::intern_u64_term(self.pool(), tid, len));
                    }
                }
                Ok(crate::ops_kernel::intern_u64_term(self.pool(), tid, 0))
            }
            "str_byte" | "symbol_byte" => {
                if args.len() >= 2 {
                    if let (TermData::ValString(sym) | TermData::ValSymbol(sym), Ok(idx)) = (
                        self.pool().view(args[0]),
                        term_to_usize(self.pool(), args[1]),
                    ) {
                        let opt_b =
                            self.pool()
                                .sym_str(sym)
                                .as_bytes()
                                .get(idx)
                                .copied()
                                .map(|b| {
                                    crate::ops_kernel::intern_u64_term(
                                        self.pool(),
                                        tid,
                                        u64::from(b),
                                    )
                                });
                        return Ok(self.pool().intern_term(
                            tid,
                            &TermKey::ValOptional {
                                ty: _result_ty,
                                value: opt_b,
                            },
                        ));
                    }
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: None,
                    },
                ))
            }
            "str_from_char" => {
                if let Some(&ch_term) = args.first() {
                    if let TermData::ValChar(c) = self.pool().view(ch_term) {
                        let mut buf = [0u8; 4];
                        let s = c.encode_utf8(&mut buf);
                        let sym = self.pool().intern_sym(tid, s);
                        return Ok(self.pool().intern_term(tid, &TermKey::ValString(sym)));
                    }
                }
                let empty_sym = self.pool().intern_sym(tid, "");
                Ok(self.pool().intern_term(tid, &TermKey::ValString(empty_sym)))
            }
            "tuple_len" => {
                let len = args.first().and_then(|&t| match self.pool().view(t) {
                    TermData::Tuple(elems) => Some(elems.len() as u64),
                    TermData::NormalForm { args: targs, .. } => {
                        let targs_vec: SmallVec<[TermId; 4]> = targs.into_iter().collect();
                        if targs_vec.len() == 1 {
                            let mut elems = Vec::new();
                            if crate::reflection::flatten_list_term(
                                self.pool(),
                                targs_vec[0],
                                &mut elems,
                            )
                            .is_ok()
                            {
                                Some(elems.len() as u64)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                });
                let val = len.map(|n| crate::ops_kernel::intern_u64_term(self.pool(), tid, n));
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: val,
                    },
                ))
            }
            "tuple_elem" => {
                let elem = if args.len() >= 2 {
                    term_to_usize(self.pool(), args[1]).ok().and_then(|idx| {
                        match self.pool().view(args[0]) {
                            TermData::Tuple(elems) => elems.into_iter().nth(idx),
                            TermData::NormalForm { args: targs, .. } => {
                                let targs_vec: SmallVec<[TermId; 4]> = targs.into_iter().collect();
                                if targs_vec.len() == 1 {
                                    let mut elems = Vec::new();
                                    if crate::reflection::flatten_list_term(
                                        self.pool(),
                                        targs_vec[0],
                                        &mut elems,
                                    )
                                    .is_ok()
                                    {
                                        elems.get(idx).copied()
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        }
                    })
                } else {
                    None
                };
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: elem,
                    },
                ))
            }
            "compile_error" => {
                let msg = args
                    .first()
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValString(s) | TermData::ValSymbol(s) => {
                            Some(self.pool().sym_str(s).to_string())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| "compile_error".to_string());
                Err(VmError::CompileError(msg))
            }
            "emit_diagnostic" => {
                let level = args
                    .first()
                    .and_then(|&t| term_to_usize(self.pool(), t).ok())
                    .unwrap_or(0);
                let severity = match level {
                    0 => crate::error::DiagnosticSeverity::Note,
                    1 => crate::error::DiagnosticSeverity::Warning,
                    _ => crate::error::DiagnosticSeverity::Error,
                };
                let message = args
                    .get(1)
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValString(s) | TermData::ValSymbol(s) => {
                            Some(self.pool().sym_str(s).to_string())
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                self.diagnostics.push(crate::error::EmittedDiagnostic {
                    severity,
                    message,
                    span: body_ir::SourceRange::DUMMY,
                });
                Ok(TermId::VAL_UNIT)
            }
            "list_length" => {
                if let Some(&list_term) = args.last() {
                    let len = match self.pool().view(list_term) {
                        TermData::ValListConcat { .. } => {
                            let mut elems = Vec::new();
                            let _ = crate::reflection::flatten_list_term(
                                self.pool(),
                                list_term,
                                &mut elems,
                            );
                            elems.len() as u64
                        }
                        TermData::ValNominal { fields, .. } => fields.len() as u64,
                        TermData::ValTuple(elems) => elems.len() as u64,
                        _ => 0,
                    };
                    return Ok(crate::ops_kernel::intern_u64_term(self.pool(), tid, len));
                }
                Ok(crate::ops_kernel::intern_u64_term(self.pool(), tid, 0))
            }
            "list_concat" => {
                // Accepts `(a, b)` or `(T, a, b)` -> returns concatenated list.
                let (a, b) = if args.len() >= 2 {
                    (args[args.len() - 2], args[args.len() - 1])
                } else {
                    return Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValListConcat {
                            ty: _result_ty,
                            parts: &[],
                        },
                    ));
                };
                let mut combined: Vec<TermId> = Vec::new();
                for list_t in [a, b] {
                    match self.pool().view(list_t) {
                        TermData::ValListConcat { .. } => {
                            let _ = crate::reflection::flatten_list_term(
                                self.pool(),
                                list_t,
                                &mut combined,
                            );
                        }
                        TermData::ValNominal { fields, .. } => combined.extend(fields),
                        TermData::ValTuple(elems) => combined.extend(elems),
                        _ => {}
                    }
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: _result_ty,
                        parts: &combined,
                    },
                ))
            }
            "str_slice" => {
                let returns_opt = matches!(self.pool().view(_result_ty), TermData::Optional(_));
                if args.len() >= 3 {
                    if let (
                        TermData::ValString(sym),
                        TermData::ValInt(start_bi),
                        TermData::ValInt(end_bi),
                    ) = (
                        self.pool().view(args[0]),
                        self.pool().view(args[1]),
                        self.pool().view(args[2]),
                    ) {
                        let s = self.pool().sym_str(sym);
                        let bytes = s.as_bytes();
                        if returns_opt {
                            let opt_val = start_bi.to_u64().and_then(|st| {
                                let en = end_bi.to_u64()?;
                                let st = usize::try_from(st).ok()?;
                                let en = usize::try_from(en).ok()?;
                                if st <= en
                                    && en <= bytes.len()
                                    && s.is_char_boundary(st)
                                    && s.is_char_boundary(en)
                                {
                                    let out_sym = self.pool().intern_sym(tid, &s[st..en]);
                                    Some(self.pool().intern_term(tid, &TermKey::ValString(out_sym)))
                                } else {
                                    None
                                }
                            });
                            return Ok(self.pool().intern_term(
                                tid,
                                &TermKey::ValOptional {
                                    ty: _result_ty,
                                    value: opt_val,
                                },
                            ));
                        }
                        let st = start_bi.to_u64().unwrap_or(0) as usize;
                        let en = end_bi.to_u64().unwrap_or(bytes.len() as u64) as usize;
                        let st_c = st.min(bytes.len());
                        let en_c = en.min(bytes.len()).max(st_c);
                        let sliced = std::str::from_utf8(&bytes[st_c..en_c]).unwrap_or("");
                        let out_sym = self.pool().intern_sym(tid, sliced);
                        return Ok(self.pool().intern_term(tid, &TermKey::ValString(out_sym)));
                    }
                }
                if returns_opt {
                    Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValOptional {
                            ty: _result_ty,
                            value: None,
                        },
                    ))
                } else {
                    let empty_sym = self.pool().intern_sym(tid, "");
                    Ok(self.pool().intern_term(tid, &TermKey::ValString(empty_sym)))
                }
            }
            "str_concat" => {
                let mut out = String::new();
                for &a in args {
                    if let TermData::ValString(sym) = self.pool().view(a) {
                        out.push_str(self.pool().sym_str(sym));
                    }
                }
                let sym = self.pool().intern_sym(tid, &out);
                Ok(self.pool().intern_term(tid, &TermKey::ValString(sym)))
            }
            "struct_field_types" => {
                let mut types: SmallVec<[TermId; 8]> = SmallVec::new();
                if let Some(&t) = args.first() {
                    if let TermData::Nominal { decl, args: targs } = self.pool().view(t) {
                        let arg_vec: SmallVec<[TermId; 4]> = targs.into_iter().collect();
                        if let Ok(hdr) = self.host.ensure_nominal_header(decl) {
                            let raw: Vec<u32> = self.pool().extra_slice(hdr.fields).to_vec();
                            for pair in raw.chunks_exact(2) {
                                let mut ft = TermId(pair[1]);
                                if !arg_vec.is_empty() {
                                    ft = semantic_pool::subst_term(
                                        self.pool(),
                                        tid,
                                        ft,
                                        0,
                                        &arg_vec,
                                    );
                                }
                                types.push(ft);
                            }
                        }
                    }
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: _result_ty,
                        parts: &types,
                    },
                ))
            }
            "type_predicate_eq" => {
                let res = args.len() >= 2 && args[0] == args[1];
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "type_predicate_is_struct" => {
                let res = args.first().copied().is_some_and(|t| {
                    if let TermData::Nominal { decl, .. } = self.pool().view(t) {
                        self.host.ensure_nominal_header(decl).is_ok_and(|hdr| {
                            matches!(
                                hdr.kind,
                                fcu::DeclKind::Struct | fcu::DeclKind::SyntheticStruct
                            )
                        })
                    } else {
                        false
                    }
                });
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "type_predicate_is_enum" => {
                let res = args.first().copied().is_some_and(|t| {
                    if let TermData::Nominal { decl, .. } = self.pool().view(t) {
                        self.host.ensure_nominal_header(decl).is_ok_and(|hdr| {
                            matches!(hdr.kind, fcu::DeclKind::Enum | fcu::DeclKind::SyntheticEnum)
                        })
                    } else {
                        false
                    }
                });
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "type_predicate_is_optional" => {
                let res = args
                    .first()
                    .copied()
                    .is_some_and(|t| matches!(self.pool().view(t), TermData::Optional(_)));
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "type_predicate_is_error" => {
                let res = args.first().copied().is_some_and(|t| {
                    matches!(
                        self.pool().view(t),
                        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                    )
                });
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "type_predicate_is_pointer" => {
                let res = args
                    .first()
                    .copied()
                    .is_some_and(|t| matches!(self.pool().view(t), TermData::Pointer(_)));
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "type_predicate_is_tuple" => {
                let res = args.first().copied().is_some_and(|t| {
                    matches!(
                        self.pool().view(t),
                        TermData::Tuple(_) | TermData::NormalForm { .. }
                    )
                });
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "type_predicate_has_field" => {
                let res = if args.len() >= 2 {
                    if let (TermData::Nominal { decl, .. }, TermData::ValSymbol(fname)) =
                        (self.pool().view(args[0]), self.pool().view(args[1]))
                    {
                        self.host.ensure_nominal_header(decl).is_ok_and(|hdr| {
                            self.pool()
                                .extra_slice(hdr.fields)
                                .chunks_exact(2)
                                .any(|p| SymId(p[0]) == fname)
                        })
                    } else {
                        false
                    }
                } else {
                    false
                };
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "struct_field_names" => {
                let mut names: SmallVec<[TermId; 8]> = SmallVec::new();
                if let Some(&t) = args.first() {
                    if let TermData::Nominal { decl, .. } = self.pool().view(t) {
                        if let Ok(hdr) = self.host.ensure_nominal_header(decl) {
                            let raw: Vec<u32> = self.pool().extra_slice(hdr.fields).to_vec();
                            for pair in raw.chunks_exact(2) {
                                names.push(
                                    self.pool()
                                        .intern_term(tid, &TermKey::ValSymbol(SymId(pair[0]))),
                                );
                            }
                        }
                    }
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: _result_ty,
                        variant: None,
                        fields: &names,
                    },
                ))
            }
            "enum_variant_paths" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::VariantPaths,
                    _result_ty,
                )
            }
            "enum_variant_shapes" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::Shapes,
                    _result_ty,
                )
            }
            "enum_variant_field_names" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::FieldNames,
                    _result_ty,
                )
            }
            "enum_variant_field_types" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::FieldTypes,
                    _result_ty,
                )
            }
            "type_attributes" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                if let TermData::Nominal { decl, .. } = self.pool().view(subj) {
                    let _ = self.host.ensure_nominal_header(decl);
                    if let Some(obj) = self.host.decl_attr_object(decl) {
                        return Ok(obj);
                    }
                }
                Ok(self.pool().intern_term(tid, &TermKey::ValRecord(&[])))
            }
            "struct_field_attributes" | "enum_variant_attributes" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                if let TermData::Nominal { decl, .. } = self.pool().view(subj) {
                    let _ = self.host.ensure_nominal_header(decl);
                    if let Some(objs) = self.host.member_attr_objects(decl) {
                        return Ok(self.pool().intern_term(
                            tid,
                            &TermKey::ValNominal {
                                ty: _result_ty,
                                variant: None,
                                fields: &objs,
                            },
                        ));
                    }
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: _result_ty,
                        variant: None,
                        fields: &[],
                    },
                ))
            }
            "type_predicate_is_anonymous_record" => {
                let res = args
                    .first()
                    .is_some_and(|&t| matches!(self.pool().view(t), TermData::Record(_)));
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "object_length" => {
                let obj_arg = args.last().copied().unwrap_or(TermId::VAL_UNIT);
                let rec_term = match self.pool().view(obj_arg) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_arg,
                };
                let len = match self.pool().view(rec_term) {
                    TermData::ValRecord(entries) => entries.len() as u64,
                    _ => 0,
                };
                Ok(crate::ops_kernel::intern_u64_term(self.pool(), tid, len))
            }
            "object_key" => {
                let (obj_arg, idx_arg) = if args.len() >= 2 {
                    (args[args.len() - 2], args[args.len() - 1])
                } else {
                    return Err(VmError::InvalidOperation(
                        "object_key expects (Object, Integer)".into(),
                    ));
                };
                let rec_term = match self.pool().view(obj_arg) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_arg,
                };
                let TermData::ValRecord(entries) = self.pool().view(rec_term) else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_key on {:?}", self.pool().view(rec_term)),
                    });
                };
                let idx = term_to_usize(self.pool(), idx_arg)?;
                let (name, _) = entries.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
                    index: idx as i128,
                    len: entries.len(),
                })?;
                let opt_val = if name == SymId::EMPTY {
                    None
                } else {
                    Some(self.pool().intern_term(tid, &TermKey::ValSymbol(name)))
                };
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: opt_val,
                    },
                ))
            }
            "object_entry_type" => {
                let (obj_arg, idx_arg) = if args.len() >= 2 {
                    (args[args.len() - 2], args[args.len() - 1])
                } else {
                    return Err(VmError::InvalidOperation(
                        "object_entry_type expects (Object, Integer)".into(),
                    ));
                };
                let rec_term = match self.pool().view(obj_arg) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_arg,
                };
                let TermData::ValRecord(entries) = self.pool().view(rec_term) else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_entry_type on {:?}", self.pool().view(rec_term)),
                    });
                };
                let idx = term_to_usize(self.pool(), idx_arg)?;
                let (_, val) = entries.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
                    index: idx as i128,
                    len: entries.len(),
                })?;
                Ok(crate::reflection::infer_value_type_basic(
                    self.pool(),
                    tid,
                    val,
                ))
            }
            "object_value" => {
                let (ty_arg, obj_arg, idx_arg) = if args.len() >= 3 {
                    (Some(args[0]), args[1], args[2])
                } else if args.len() == 2 {
                    (None, args[0], args[1])
                } else {
                    return Err(VmError::InvalidOperation(
                        "object_value expects (T, Object, Integer)".into(),
                    ));
                };
                let rec_term = match self.pool().view(obj_arg) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_arg,
                };
                let TermData::ValRecord(entries) = self.pool().view(rec_term) else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_value on {:?}", self.pool().view(rec_term)),
                    });
                };
                let idx = term_to_usize(self.pool(), idx_arg)?;
                let (_, val) = entries.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
                    index: idx as i128,
                    len: entries.len(),
                })?;
                let matches_ty = ty_arg.is_none_or(|wanted| {
                    if wanted == TermId::ANY_TYPE {
                        return true;
                    }
                    let actual = crate::reflection::infer_value_type_basic(self.pool(), tid, val);
                    actual == wanted
                        || actual == TermId::ANY_TYPE
                        || (matches!(self.pool().view(val), TermData::ValInt(_))
                            && matches!(
                                self.pool().view(wanted),
                                TermData::Primitive(
                                    semantic_pool::Primitive::Integer
                                        | semantic_pool::Primitive::U8
                                        | semantic_pool::Primitive::U16
                                        | semantic_pool::Primitive::U32
                                        | semantic_pool::Primitive::U64
                                        | semantic_pool::Primitive::U128
                                        | semantic_pool::Primitive::Usize
                                        | semantic_pool::Primitive::I8
                                        | semantic_pool::Primitive::I16
                                        | semantic_pool::Primitive::I32
                                        | semantic_pool::Primitive::I64
                                        | semantic_pool::Primitive::I128
                                        | semantic_pool::Primitive::Isize
                                )
                            ))
                });
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: matches_ty.then_some(val),
                    },
                ))
            }
            "object_get" => {
                let mut found: Option<TermId> = None;
                // `.object_get'builtin` takes `(T, self: Object, key: Symbol)` (3 args), or `(self, key)` (2 args).
                let (ty_arg, obj_arg, key_arg) = if args.len() >= 3 {
                    (Some(args[0]), Some(args[1]), Some(args[2]))
                } else if args.len() == 2 {
                    (None, Some(args[0]), Some(args[1]))
                } else {
                    (None, None, None)
                };
                if let (Some(obj_t), Some(key_t)) = (obj_arg, key_arg) {
                    let key_sym = match self.pool().view(key_t) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                        _ => None,
                    };
                    if let Some(ks) = key_sym {
                        let rec_term = match self.pool().view(obj_t) {
                            TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                            _ => obj_t,
                        };
                        if let TermData::ValRecord(entries) = self.pool().view(rec_term) {
                            // Last-write-wins matching attribute merge precedence.
                            for (ek, ev) in entries.into_iter().rev() {
                                if ek == ks {
                                    let matches_ty = ty_arg.is_none_or(|wanted| {
                                        if wanted == TermId::ANY_TYPE {
                                            return true;
                                        }
                                        let actual = crate::reflection::infer_value_type_basic(
                                            self.pool(),
                                            tid,
                                            ev,
                                        );
                                        actual == wanted
                                            || actual == TermId::ANY_TYPE
                                            || (matches!(self.pool().view(ev), TermData::ValInt(_))
                                                && matches!(
                                                    self.pool().view(wanted),
                                                    TermData::Primitive(
                                                        semantic_pool::Primitive::Integer
                                                            | semantic_pool::Primitive::U8
                                                            | semantic_pool::Primitive::U16
                                                            | semantic_pool::Primitive::U32
                                                            | semantic_pool::Primitive::U64
                                                            | semantic_pool::Primitive::U128
                                                            | semantic_pool::Primitive::Usize
                                                            | semantic_pool::Primitive::I8
                                                            | semantic_pool::Primitive::I16
                                                            | semantic_pool::Primitive::I32
                                                            | semantic_pool::Primitive::I64
                                                            | semantic_pool::Primitive::I128
                                                            | semantic_pool::Primitive::Isize
                                                    )
                                                ))
                                    });
                                    if matches_ty {
                                        found = Some(ev);
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: found,
                    },
                ))
            }
            "object_concat" => {
                if args.len() < 2 {
                    return Err(VmError::InvalidOperation(
                        "object_concat expects (Object, Object)".into(),
                    ));
                }
                let unwrap_obj = |t: TermId| match self.pool().view(t) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => t,
                };
                let l_rec = unwrap_obj(args[args.len() - 2]);
                let r_rec = unwrap_obj(args[args.len() - 1]);
                let mut entries = match self.pool().view(l_rec) {
                    TermData::ValRecord(e) => e,
                    other => {
                        return Err(VmError::TypeMismatch {
                            expected: "Object",
                            detail: format!("object_concat lhs {other:?}"),
                        });
                    }
                };
                match self.pool().view(r_rec) {
                    TermData::ValRecord(rhs) => entries.extend(rhs),
                    other => {
                        return Err(VmError::TypeMismatch {
                            expected: "Object",
                            detail: format!("object_concat rhs {other:?}"),
                        });
                    }
                }
                Ok(self.pool().intern_term(tid, &TermKey::ValRecord(&entries)))
            }
            "object_append" => {
                // `(comptime T, Object, ?Symbol, T) -> Object` or `(Object, ?Symbol, T) -> Object`.
                let (obj_arg, key_arg, val_arg) = if args.len() >= 4 {
                    (args[1], args[2], args[3])
                } else if args.len() == 3 {
                    (args[0], args[1], args[2])
                } else {
                    return Err(VmError::InvalidOperation(
                        "object_append expects (T, Object, ?Symbol, T)".into(),
                    ));
                };
                let rec_term = match self.pool().view(obj_arg) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_arg,
                };
                let mut entries = match self.pool().view(rec_term) {
                    TermData::ValRecord(e) => e,
                    other => {
                        return Err(VmError::TypeMismatch {
                            expected: "Object",
                            detail: format!("object_append on {other:?}"),
                        });
                    }
                };
                let key = match self.pool().view(key_arg) {
                    TermData::ValOptional { value: None, .. } => SymId::EMPTY,
                    TermData::ValOptional { value: Some(v), .. } => {
                        crate::reflection::extract_sym(self.pool(), v)?
                    }
                    _ => crate::reflection::extract_sym(self.pool(), key_arg)?,
                };
                entries.push((key, val_arg));
                Ok(self.pool().intern_term(tid, &TermKey::ValRecord(&entries)))
            }
            "object_replace" => {
                // `(comptime T, Object, Integer, T) -> Object` or `(Object, Integer, T) -> Object`.
                let (obj_arg, idx_arg, val_arg) = if args.len() >= 4 {
                    (args[1], args[2], args[3])
                } else if args.len() == 3 {
                    (args[0], args[1], args[2])
                } else {
                    return Err(VmError::InvalidOperation(
                        "object_replace expects (T, Object, Integer, T)".into(),
                    ));
                };
                let rec_term = match self.pool().view(obj_arg) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_arg,
                };
                let mut entries = match self.pool().view(rec_term) {
                    TermData::ValRecord(e) => e,
                    other => {
                        return Err(VmError::TypeMismatch {
                            expected: "Object",
                            detail: format!("object_replace on {other:?}"),
                        });
                    }
                };
                let idx = term_to_usize(self.pool(), idx_arg)?;
                if idx >= entries.len() {
                    return Err(VmError::IndexOutOfBounds {
                        index: idx as i128,
                        len: entries.len(),
                    });
                }
                entries[idx].1 = val_arg;
                Ok(self.pool().intern_term(tid, &TermKey::ValRecord(&entries)))
            }
            "object_remove" => {
                let (obj_arg, idx_arg) = if args.len() >= 2 {
                    (args[args.len() - 2], args[args.len() - 1])
                } else {
                    return Err(VmError::InvalidOperation(
                        "object_remove expects (Object, Integer)".into(),
                    ));
                };
                let rec_term = match self.pool().view(obj_arg) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_arg,
                };
                let mut entries = match self.pool().view(rec_term) {
                    TermData::ValRecord(e) => e,
                    other => {
                        return Err(VmError::TypeMismatch {
                            expected: "Object",
                            detail: format!("object_remove on {other:?}"),
                        });
                    }
                };
                let idx = term_to_usize(self.pool(), idx_arg)?;
                if idx >= entries.len() {
                    return Err(VmError::IndexOutOfBounds {
                        index: idx as i128,
                        len: entries.len(),
                    });
                }
                entries.remove(idx);
                Ok(self.pool().intern_term(tid, &TermKey::ValRecord(&entries)))
            }
            "object_slice" => {
                if args.len() < 3 {
                    return Err(VmError::InvalidOperation(
                        "object_slice expects (Object, Integer, Integer)".into(),
                    ));
                }
                let (obj_arg, start_arg, end_arg) = (
                    args[args.len() - 3],
                    args[args.len() - 2],
                    args[args.len() - 1],
                );
                let rec_term = match self.pool().view(obj_arg) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_arg,
                };
                let entries = match self.pool().view(rec_term) {
                    TermData::ValRecord(e) => e,
                    other => {
                        return Err(VmError::TypeMismatch {
                            expected: "Object",
                            detail: format!("object_slice on {other:?}"),
                        });
                    }
                };
                let start = term_to_usize(self.pool(), start_arg)?;
                let end = term_to_usize(self.pool(), end_arg)?;
                if start > end || end > entries.len() {
                    return Err(VmError::IndexOutOfBounds {
                        index: end as i128,
                        len: entries.len(),
                    });
                }
                Ok(self
                    .pool()
                    .intern_term(tid, &TermKey::ValRecord(&entries[start..end])))
            }
            "build_struct" => {
                self.allow_memoize = false;
                let name = args
                    .first()
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                        _ => None,
                    })
                    .unwrap_or(SymId::EMPTY);
                let mut fnames = Vec::new();
                if let Some(&t) = args.get(1) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut fnames)?;
                }
                let mut ftypes = Vec::new();
                if let Some(&t) = args.get(2) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut ftypes)?;
                }
                let mut fields = Vec::with_capacity(fnames.len().min(ftypes.len()));
                for (&fn_t, &ft_t) in fnames.iter().zip(ftypes.iter()) {
                    let fsym = match self.pool().view(fn_t) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => s,
                        _ => SymId::EMPTY,
                    };
                    fields.push(crate::synth::SynthFieldSpec {
                        name: fsym,
                        ty: ft_t,
                    });
                }
                let max_synth = self.budget.max_synth_defs;
                let staged_decl = self.staged_synth.stage_struct(
                    self.host.pool(),
                    name,
                    fields,
                    semantic_pool::PackedMode::None,
                    0,
                    false,
                    max_synth,
                )?;
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::Nominal {
                        decl: staged_decl,
                        args: &[],
                    },
                ))
            }
            "build_newtype" => {
                self.allow_memoize = false;
                let name = args
                    .first()
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                        _ => None,
                    })
                    .unwrap_or(SymId::EMPTY);
                let rep = args.get(1).copied().unwrap_or(TermId::VOID);
                let max_synth = self.budget.max_synth_defs;
                let staged_decl = self.staged_synth.stage_newtype(
                    self.host.pool(),
                    name,
                    rep,
                    0,
                    false,
                    max_synth,
                )?;
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::Nominal {
                        decl: staged_decl,
                        args: &[],
                    },
                ))
            }
            "type_name" => {
                let s = args
                    .first()
                    .map(|&t| format!("{:?}", self.pool().view(t)))
                    .unwrap_or_default();
                let sym = self.pool().intern_sym(tid, &s);
                Ok(self.pool().intern_term(tid, &TermKey::ValString(sym)))
            }
            _ => Err(VmError::InvalidOperation(format!(
                "unknown named builtin intrinsic .{bname}'builtin"
            ))),
        }
    }

    fn eval_match_arms_or_plan(
        &mut self,
        body: &Arc<BodyIr>,
        scrutinee: TermId,
        match_plan: body_ir::MatchPlanIdx,
        arms: &[MatchArmRef],
    ) -> VmResult<EvalFlow> {
        // Fast path: evaluate compiled flat `CompactMatchPlan` decision DAG when attached!
        if !match_plan.is_none() {
            if let Some(plan) = body.match_plans.get(match_plan.index()) {
                let plan_ref = plan.as_ref();
                let tid = self.host.tid();

                // Collect guard results via closure borrowing `self` safely by splitting evaluation:
                // Since `eval_match_plan_dag` needs pool + budget + guard eval, run plan if no
                // guard needs reentrant VM or bind named locals and dispatch arm body!
                let mut variant_names: FxHashMap<(DeclId, u32), SymId> = FxHashMap::default();
                if let TermData::ValNominal {
                    ty,
                    variant: Some(v_idx),
                    ..
                } = self.pool().view(scrutinee)
                {
                    if let TermData::Nominal { decl, .. } = self.pool().view(ty) {
                        if let Some(sym) = self.resolve_variant_name(decl, v_idx) {
                            variant_names.insert((decl, v_idx), sym);
                        }
                    }
                }

                let has_guards = arms.iter().any(|a| !a.guard.is_none());
                if !has_guards {
                    let outcome = eval_match_plan_dag(
                        self.host.pool(),
                        tid,
                        &mut self.budget,
                        plan_ref,
                        scrutinee,
                        |_, _| Ok(true),
                        |d, idx| variant_names.get(&(d, idx)).copied(),
                    )?;
                    if let Some(hit) = outcome {
                        let arm_idx = hit.arm_index as usize;
                        if let Some(&arm) = arms.get(arm_idx) {
                            // Bind pattern locals cleanly from arm pattern + DAG outcome.
                            let mut bindings: SmallVec<[(LocalIdx, TermId); 8]> = SmallVec::new();
                            if !arm.pattern.is_none() {
                                let _ = self.match_pat_in_body(
                                    body,
                                    arm.pattern,
                                    scrutinee,
                                    &mut bindings,
                                )?;
                            }
                            for (local, bval) in bindings {
                                self.init_local(body, local, VmVal::term(bval))?;
                            }
                            for (sym, bval) in hit.named_bindings {
                                if let Some((idx, _)) = body
                                    .locals
                                    .iter()
                                    .enumerate()
                                    .find(|(_, m)| m.name == sym.some())
                                {
                                    self.init_local(body, LocalIdx(idx as u32), VmVal::term(bval))?;
                                }
                            }
                            return self.eval_expr_tier0(body, arm.body);
                        }
                    }
                }
            }
        }

        // General path (or guarded arms): sequential pattern evaluation over `PatternStore`.
        for arm in arms {
            let mut bindings: SmallVec<[(LocalIdx, TermId); 8]> = SmallVec::new();
            if !self.match_pat_in_body(body, arm.pattern, scrutinee, &mut bindings)? {
                continue;
            }
            if !arm.guard.is_none() && !self.eval_guard_with_bindings(body, arm.guard, &bindings)? {
                continue;
            }
            for (local, bval) in bindings {
                self.init_local(body, local, VmVal::term(bval))?;
            }
            return self.eval_expr_tier0(body, arm.body);
        }
        Err(VmError::NonExhaustiveMatch)
    }

    fn match_pat_in_body(
        &mut self,
        body: &Arc<BodyIr>,
        pat_id: body_ir::PatId,
        scrutinee: TermId,
        bindings: &mut SmallVec<[(LocalIdx, TermId); 8]>,
    ) -> VmResult<bool> {
        // Handle `Guard` / `Then` via recursive split to avoid double `&mut self` borrow.
        let patterns = body.patterns.as_ref();
        match patterns.view(pat_id) {
            body_ir::PatView::Guard { pattern, condition } => {
                let mark = bindings.len();
                if self.match_pat_in_body(body, pattern, scrutinee, bindings)? {
                    if self.eval_guard_with_bindings(body, condition, bindings)? {
                        return Ok(true);
                    }
                }
                bindings.truncate(mark);
                Ok(false)
            }
            body_ir::PatView::Then { first, value, next } => {
                let mark = bindings.len();
                if self.match_pat_in_body(body, first, scrutinee, bindings)? {
                    let next_val = self.eval_expr_with_temp_bindings(body, value, bindings)?;
                    if self.match_pat_in_body(body, next, next_val, bindings)? {
                        return Ok(true);
                    }
                }
                bindings.truncate(mark);
                Ok(false)
            }
            _ => {
                let tid = self.host.tid();
                match_pattern(
                    self.host.pool(),
                    tid,
                    &mut self.budget,
                    patterns,
                    pat_id,
                    scrutinee,
                    bindings,
                    &mut |_, _| {
                        Err(VmError::InvalidOperation(
                            "nested guard/then handled at outer level".into(),
                        ))
                    },
                )
            }
        }
    }

    fn eval_guard_with_bindings(
        &mut self,
        body: &Arc<BodyIr>,
        guard: ExprId,
        bindings: &[(LocalIdx, TermId)],
    ) -> VmResult<bool> {
        let val = self.eval_expr_with_temp_bindings(body, guard, bindings)?;
        Ok(val == TermId::VAL_TRUE)
    }

    fn eval_expr_with_temp_bindings(
        &mut self,
        body: &Arc<BodyIr>,
        expr: ExprId,
        bindings: &[(LocalIdx, TermId)],
    ) -> VmResult<TermId> {
        let saved: SmallVec<[(LocalIdx, Option<LocalBinding>); 8]> = {
            let frame = self.frames.last().expect("active frame");
            bindings
                .iter()
                .map(|&(l, _)| (l, frame.locals.get(l.index()).copied()))
                .collect()
        };
        for &(l, v) in bindings {
            self.init_local(body, l, VmVal::term(v))?;
        }
        let res = match self.eval_expr_tier0(body, expr) {
            Ok(EvalFlow::Value(v)) => self.freeze_to_term(v, FreezeMode::MaterializeClosed),
            Ok(_) => Err(VmError::InvalidControlFlow(
                "unexpected control flow inside pattern guard",
            )),
            Err(e) => Err(e),
        };
        let frame = self.frames.last_mut().expect("active frame");
        for (l, prev) in saved {
            if let Some(old) = prev {
                frame.locals[l.index()] = old;
            }
        }
        res
    }

    fn eval_nf_arg(&mut self, body: &Arc<BodyIr>, arg: NfArgView<'_>) -> VmResult<TermId> {
        let tid = self.host.tid();
        match arg {
            NfArgView::Value(e) | NfArgView::ListSpread(e) => {
                match self.eval_expr_tier0(body, e)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed),
                    _ => Err(VmError::InvalidControlFlow("control flow in NF argument")),
                }
            }
            NfArgView::Literal { value, .. } => match value {
                body_ir::ContextualLiteral::Null => {
                    Ok(eval_optional_absent(self.pool(), tid, TermId::TY_OPT_U8))
                }
                body_ir::ContextualLiteral::Unit => Ok(TermId::VAL_UNIT),
                body_ir::ContextualLiteral::Symbol(s) => {
                    Ok(self.pool().intern_term(tid, &TermKey::ValSymbol(s)))
                }
                body_ir::ContextualLiteral::Integer { spelling, negative } => eval_pending_num(
                    self.host.pool(),
                    tid,
                    &mut self.budget,
                    false,
                    negative,
                    spelling,
                    TermId::INTEGER,
                ),
                body_ir::ContextualLiteral::Float { spelling, negative } => eval_pending_num(
                    self.host.pool(),
                    tid,
                    &mut self.budget,
                    true,
                    negative,
                    spelling,
                    TermId::FLOAT,
                ),
            },
            NfArgView::List { items, .. } => {
                let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(items.len());
                for it in items.iter() {
                    if let NfArgView::ListSpread(e) = it {
                        let spread_val = match self.eval_expr_tier0(body, e)? {
                            EvalFlow::Value(v) => {
                                self.freeze_to_term(v, FreezeMode::MaterializeClosed)?
                            }
                            _ => return Err(VmError::InvalidControlFlow("control flow in spread")),
                        };
                        let mut flat = Vec::new();
                        crate::reflection::flatten_list_term(self.pool(), spread_val, &mut flat)?;
                        vals.extend(flat);
                    } else {
                        vals.push(self.eval_nf_arg(body, it)?);
                    }
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: TermId::ANY_TYPE,
                        parts: &vals,
                    },
                ))
            }
            NfArgView::Tuple { items, .. } => {
                let mut vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(items.len());
                for it in items.iter() {
                    vals.push(self.eval_nf_arg(body, it)?);
                }
                Ok(self.pool().intern_term(tid, &TermKey::ValTuple(&vals)))
            }
            NfArgView::If { condition, .. } => {
                let (then_a, else_a) = arg
                    .if_branches()
                    .ok_or_else(|| VmError::InvalidOperation("malformed NF If argument".into()))?;
                let cond = match self.eval_expr_tier0(body, condition)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    _ => return Err(VmError::InvalidControlFlow("control flow in NF if")),
                };
                if cond == TermId::VAL_TRUE {
                    self.eval_nf_arg(body, then_a)
                } else {
                    self.eval_nf_arg(body, else_a)
                }
            }
            NfArgView::Block { statements, .. } => {
                for stmt in statements.iter() {
                    match self.eval_expr_tier0(body, stmt)? {
                        EvalFlow::Value(_) => {}
                        _ => return Err(VmError::InvalidControlFlow("control flow in NF block")),
                    }
                }
                if let Some(res_arg) = arg.block_result() {
                    self.eval_nf_arg(body, res_arg)
                } else {
                    Ok(TermId::VAL_UNIT)
                }
            }
            NfArgView::Match { value, .. } => {
                let scrutinee = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                    _ => return Err(VmError::InvalidControlFlow("control flow in NF match")),
                };
                if let Some(arms) = arg.match_arms() {
                    for arm in arms {
                        let mut bindings: SmallVec<[(LocalIdx, TermId); 8]> = SmallVec::new();
                        if !self.match_pat_in_body(body, arm.pattern, scrutinee, &mut bindings)? {
                            continue;
                        }
                        if !arm.guard.is_none()
                            && !self.eval_guard_with_bindings(body, arm.guard, &bindings)?
                        {
                            continue;
                        }
                        for (l, v) in bindings {
                            self.init_local(body, l, VmVal::term(v))?;
                        }
                        return self.eval_nf_arg(body, arm.body);
                    }
                }
                Err(VmError::NonExhaustiveMatch)
            }
            NfArgView::Invalid => Err(VmError::InvalidOperation("invalid NF argument".into())),
        }
    }

    fn read_named_field_resolved(&mut self, value: TermId, name: SymId) -> VmResult<TermId> {
        if let TermData::ValNominal { ty, .. } = self.pool().view(value) {
            if let Ok(fields) = nominal_or_record_fields(self.host, self.staged_synth, ty) {
                let names: SmallVec<[SymId; 8]> = fields.into_iter().map(|f| f.name).collect();
                return eval_named_field_read(self.pool(), value, name, Some(&names));
            }
        }
        eval_named_field_read(self.pool(), value, name, None)
    }

    fn resolve_variant_name(&mut self, decl: DeclId, index: u32) -> Option<SymId> {
        if is_staged_decl(decl) {
            return self
                .staged_synth
                .lookup_nominal(decl)?
                .variants
                .get(index as usize)
                .map(|v| v.name);
        }
        let hdr = self.host.ensure_nominal_header(decl).ok()?;
        let variants = crate::synth::decode_nominal_variants(self.host.pool(), hdr.variants);
        variants.get(index as usize).map(|v| v.name)
    }
}

/// Ensure [`TypeUnaryOp`] is linked and used cleanly across modules.
const _: fn(TypeUnaryOp) = |_| {};
