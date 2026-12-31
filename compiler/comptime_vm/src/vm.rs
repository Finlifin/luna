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
    ArgumentPassing, BodyFlags, BodyIr, BuildNominalKind, ExprId, ExprView, FunctionPhase,
    IntegerOp, LocalIdx, MatchArmRef, NfArgView, RawOp, TypeUnaryOp,
};
use fcu::{AnalUnit, DeclFlags, DeclKind, Dependee};
use rustc_hash::FxHashMap;
use semantic_pool::{
    DeclId, ParamSpec, Primitive, SemanticPool, SymId, TermData, TermId, TermKey, TypeRef,
};
use smallvec::SmallVec;

use crate::arena::{ArenaObj, ComptimeArena};
use crate::bytecode::{ComptimeBc, ComptimeBytecode, compile_body_ir};
use crate::cmtt::{CodeStore, validate_runtime_interface};
use crate::cont::{
    BytecodeActivation, HostObserve, HostReply, ResumeAction, SuspendedVmFrame, VmStepOutcome,
};
use crate::error::{
    DiagnosticSeverity, EmittedDiagnostic, ImplicitCallSite, VmBudget, VmError, VmResult,
};
use crate::jit::{ComptimeJitEngine, global_default_jit_engine};
use crate::memo::{is_memo_eligible, lookup_pure_memo, publish_pure_memo};
use crate::ops_kernel::{
    eval_bit_replace, eval_function_type, eval_match_plan_dag, eval_named_field_read,
    eval_normal_form_type, eval_optional_absent, eval_pending_num, eval_type_equal,
    eval_type_unary, extract_message_text, match_pattern, parse_build_enum_packet,
    parse_build_newtype_packet, parse_build_struct_packet, reject_pointer_op,
};
use crate::reflection::{
    eval_enum_structure, eval_field_type, eval_implicit_query, eval_object_edit, eval_object_query,
    eval_reflect_unary, eval_text_query, eval_type_has_field, eval_type_kind, eval_type_layout,
    eval_type_qualified, eval_variant_field_type, nominal_or_record_fields, term_to_usize,
};
use crate::slots::{ComptimeSlots, FieldPathSeg, FreezeMode, SlotCellId, SlotsCheckpoint};
use crate::synth::{StagedSynthDefs, SynthDeclKind, is_staged_decl};
use crate::val_ops::{
    IntDomain, eval_bit_concat_val, eval_bit_eq_val, eval_bit_index_val, eval_bit_slice_val,
    eval_bit_window_val, eval_error_convert_val, eval_field_read_val, eval_float_binary_val,
    eval_float_neg_val, eval_int_binary_val, eval_int_neg_val, eval_list_concat_val,
    eval_named_field_read_val, eval_optional_absent_val, eval_optional_present_val,
    eval_scalar_cmp_val, eval_scalar_eq_val, eval_type_list_index_val, eval_unary_conv_val,
    nominal_decl_of, read_usize_val, try_read_bitvec_val,
};
use crate::value::{ComptimeVal, SlotRefId, VmVal};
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

/// Controls Tier-0 / Tier-1 / Tier-2 JIT execution strategy (used for production auto-promotion
/// and for strict `Tier0 == Tier1 == JitBaseline == JitOsr` parity testing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionTier {
    /// Default: Tier 0 for one-shot/acyclic bodies; promotes to Tier 1 when
    /// `BodyFlags::HAS_LOOPS` is set or `call_count >= tier1_threshold`, and automatically
    /// promotes hot bytecode loops to Stage 2A Baseline (`>= 64`) and Stage 2B Loop-OSR (`>= 512`).
    Auto { tier1_threshold: u32 },
    /// Always run Tier-0 direct `&BodyIr` interpreter.
    Tier0Only,
    /// Always compile and run Tier-1 compact 32-bit `ComptimeBc` (no native JIT).
    Tier1Only,
    /// Force Stage 2A Baseline native `x86_64` JIT immediately (no Tier-2 Loop-OSR).
    JitBaseline,
    /// Force Stage 2B Natural-Loop OSR native `x86_64` JIT immediately.
    JitOsr,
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
    pub(crate) decl: DeclId,
    pub(crate) locals: Vec<LocalBinding>,
    pub(crate) frame_depth: u16,
    pub(crate) slots_cp: SlotsCheckpoint,
}

/// Control-flow transfer signal inside Tier-0 evaluation.
#[derive(Clone, Copy, Debug)]
pub(crate) enum EvalFlow {
    Value(VmVal),
    Break(LocalIdx),
    Continue(LocalIdx),
    Return(VmVal),
}

/// Live comptime closure value captured during evaluation.
/// Captured variables use shared mutable cells (`Arc<Mutex<TermId>>`) so mutations
/// persist across successive calls and across aliases of the same closure.
#[derive(Clone, Debug)]
pub struct LiveClosure {
    pub(crate) source_body: Arc<BodyIr>,
    pub(crate) body_expr: ExprId,
    pub(crate) parameters: SmallVec<[LocalIdx; 4]>,
    pub(crate) captures: SmallVec<[(LocalIdx, Arc<parking_lot::Mutex<TermId>>); 4]>,
}

/// Active algebraic effect handler installed by `Op::EffectHandle`.
#[derive(Clone, Debug)]
pub(crate) struct ActiveEffectHandler {
    pub(crate) source_body: Arc<BodyIr>,
    pub(crate) op_decl: DeclId,
    pub(crate) arms: SmallVec<[MatchArmRef; 4]>,
    /// Snapshot of enclosing frame locals visible to the handler arms.
    pub(crate) enclosing_locals: Vec<LocalBinding>,
}

/// Provenance tag attached to evaluation-local [`ComptimeArena`] handles originating from
/// contextual `build.target`, `build.features`, or `build.package_metadata(...)` reads
/// (Proposal 0019 §§5–6.2).
///
/// Because each materialized build handle gets a fresh `arena_idx: u32`, two packages with
/// identical target or feature values never alias provenance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BuildProvenance {
    Target {
        owner_pkg_sem: u64,
    },
    TargetFeatures {
        owner_pkg_sem: u64,
    },
    TargetFeaturesObj {
        owner_pkg_sem: u64,
    },
    SelfFeatures {
        owner_pkg_sem: u64,
    },
    SelfFeaturesObj {
        owner_pkg_sem: u64,
    },
    DepPackageMeta {
        owner_pkg_sem: u64,
        alias: String,
        provider_sem: u64,
    },
    DepFeatures {
        owner_pkg_sem: u64,
        alias: String,
        provider_sem: u64,
    },
    DepFeaturesObj {
        owner_pkg_sem: u64,
        alias: String,
        provider_sem: u64,
    },
}

/// Active key-presence probe used to collapse `len`/`key` loops inside `(Self, Symbol) -> bool`
/// methods (`has_key` / `has`) into exact `FeatureHas` observations without hardcoding names.
#[derive(Clone, Debug)]
pub(crate) struct HasKeyProbe {
    pub(crate) obj_prov: BuildProvenance,
    pub(crate) key: String,
    pub(crate) touched_non_key: bool,
}

/// Unified Direct Comptime VM (`03-body-ir-and-comptime.md` §三.4).
///
/// Operates directly on `ComptimeHost` (`Fcu` + `PerThread<'fcu>`), `SemanticPool`, and
/// `BodyIr` with ZERO `nir::Package` construction.
pub struct ComptimeVm<'a, H: ComptimeHost + ?Sized> {
    pub host: &'a mut H,
    pub owner_unit: AnalUnit,
    pub budget: VmBudget,
    /// Evaluation-local reclaimable arena (ZERO `SemanticPool` writes in loops, hard memory guardrail).
    pub arena: ComptimeArena,
    pub slots: ComptimeSlots,
    pub staged_synth: &'a mut StagedSynthDefs,
    pub diagnostics: &'a mut Vec<EmittedDiagnostic>,
    pub code_store: CodeStore,
    /// Active checked session when evaluating `meta.patterns.TuplePatternView` hooks.
    pub tuple_pattern_session: Option<crate::cmtt::TuplePatternSession>,
    pub implicit_call_site: Option<ImplicitCallSite>,
    pub tier: ExecutionTier,
    /// Optional explicit JIT engine override (used by tests for custom `CodeCache` budgets).
    pub jit_override: Option<&'a ComptimeJitEngine>,

    pub(crate) frames: Vec<VmFrame>,
    pub(crate) closures: Vec<LiveClosure>,
    pub(crate) effect_handlers: Vec<ActiveEffectHandler>,
    call_counts: FxHashMap<DeclId, u32>,
    /// Tracks whether the current evaluation remains pure & eligible for `MemoizedCall`.
    pub(crate) allow_memoize: bool,
    /// Tracks whether the current evaluation touched target-dependent layout / `usize`/`isize`.
    pub(crate) target_sensitive: bool,
    /// Collected `Dependee`s for nested memoized calls.
    recorded_deps_stack: Vec<Vec<Dependee>>,
    /// Active generic type arguments pushed by `call_vm_value` for polymorphic `pure fn` calls.
    pub(crate) call_type_args: Vec<(DeclId, SmallVec<[TermId; 4]>)>,
    /// Active `(trait_decl, concrete_self_ty)` bindings while executing default trait methods.
    pub(crate) trait_self_stack: Vec<(DeclId, TermId)>,
    /// Extra GC roots pushed by Tier-1 activations before invoking recursive helpers.
    pub(crate) gc_root_stack: Vec<ComptimeVal>,
    /// Evaluation-local provenance map from `ArenaHandle` index -> [`BuildProvenance`].
    pub(crate) arena_provenance: FxHashMap<u32, BuildProvenance>,
    /// Stack of active key-presence probes for collapsing `has`/`has_key` into `FeatureHas`.
    pub(crate) has_key_probes: Vec<HasKeyProbe>,
    /// Suppresses conservative `Whole` recording when `eval_named_builtin_intrinsic_val`
    /// freezes a tracked object specifically to run a fine-grained object query builtin.
    suppress_freeze_whole: bool,
}

impl<'a, H: ComptimeHost + ?Sized> ComptimeVm<'a, H> {
    pub fn new(
        host: &'a mut H,
        owner_unit: AnalUnit,
        budget: VmBudget,
        staged_synth: &'a mut StagedSynthDefs,
        diagnostics: &'a mut Vec<EmittedDiagnostic>,
    ) -> Self {
        let arena = ComptimeArena::new(budget.max_arena_bytes);
        Self {
            host,
            owner_unit,
            budget,
            arena,
            slots: ComptimeSlots::new(),
            staged_synth,
            diagnostics,
            code_store: CodeStore::new(),
            tuple_pattern_session: None,
            implicit_call_site: None,
            tier: ExecutionTier::default(),
            jit_override: None,
            frames: Vec::new(),
            closures: Vec::new(),
            effect_handlers: Vec::new(),
            call_counts: FxHashMap::default(),
            allow_memoize: true,
            target_sensitive: false,
            recorded_deps_stack: Vec::new(),
            call_type_args: Vec::new(),
            trait_self_stack: Vec::new(),
            gc_root_stack: Vec::new(),
            arena_provenance: FxHashMap::default(),
            has_key_probes: Vec::new(),
            suppress_freeze_whole: false,
        }
    }

    /// Reclaim unreachable objects in `self.arena` using all live VM frames, local slot cells,
    /// active effect handlers, stacked Tier-1 activation roots, and caller-supplied `extra_roots`.
    /// Returns the number of accounted bytes reclaimed.
    pub(crate) fn collect_garbage_with_roots(&mut self, extra_roots: &[ComptimeVal]) -> usize {
        let mut roots: Vec<ComptimeVal> = Vec::with_capacity(
            self.gc_root_stack.len() + extra_roots.len() + self.slots.cell_count() + 64,
        );
        for frame in &self.frames {
            for &binding in &frame.locals {
                if let LocalBinding::Val(v) = binding
                    && v.is_arena_handle()
                {
                    roots.push(v);
                }
            }
        }
        self.slots.for_each_cell_val(|v| {
            if v.is_arena_handle() {
                roots.push(v);
            }
        });
        for h in &self.effect_handlers {
            for &binding in &h.enclosing_locals {
                if let LocalBinding::Val(v) = binding
                    && v.is_arena_handle()
                {
                    roots.push(v);
                }
            }
        }
        for &v in &self.gc_root_stack {
            if v.is_arena_handle() {
                roots.push(v);
            }
        }
        for &v in extra_roots {
            if v.is_arena_handle() {
                roots.push(v);
            }
        }
        self.arena.collect_garbage(&roots)
    }

    pub fn push_call_type_args(&mut self, decl: DeclId, args: SmallVec<[TermId; 4]>) {
        self.call_type_args.push((decl, args));
    }

    pub fn pop_call_type_args(&mut self) {
        self.call_type_args.pop();
    }

    /// Outlined cold path: specialize a `comptime fn` on concrete `comptime`
    /// positional arguments without inflating `call_decl_val`'s stack frame.
    #[inline(never)]
    fn try_specialize_positional_body(
        &mut self,
        decl: DeclId,
        args: &[VmVal],
    ) -> Option<Arc<BodyIr>> {
        let sig_data = self.host.ensure_decl_sig(decl).ok()?;
        if !sig_data.type_params.is_empty() {
            return None;
        }
        let mut cur_sig = sig_data.sig;
        let fn_params: SmallVec<[semantic_pool::ParamSpec; 8]> = loop {
            match self.pool().view(cur_sig) {
                TermData::ComptimeFunction(i)
                | TermData::PureFunction(i)
                | TermData::UnsafeFunction(i)
                | TermData::AbiFunction { inner: i, .. }
                | TermData::NormalFormFunction { inner: i, .. } => cur_sig = i,
                TermData::Function { params, .. } => break params.into_iter().collect(),
                _ => return None,
            }
        };
        if !fn_params.iter().any(|p| {
            matches!(
                p.sort,
                semantic_pool::Sort::ComptimeValue | semantic_pool::Sort::Type
            )
        }) {
            return None;
        }
        let mut spec_args: SmallVec<[TermId; 8]> = SmallVec::new();
        for (idx, ps) in fn_params.iter().enumerate() {
            if matches!(
                ps.sort,
                semantic_pool::Sort::ComptimeValue | semantic_pool::Sort::Type
            ) {
                let &arg_v = args.get(idx)?;
                if arg_v.is_code() || arg_v.is_uninit() || arg_v.is_slot_ref() {
                    return None;
                }
                let t = self.freeze_to_term(arg_v, FreezeMode::StrictClosed).ok()?;
                if self.term_has_symbolic_type_param(t) {
                    return None;
                }
                spec_args.push(t);
            }
        }
        if spec_args.is_empty() {
            return None;
        }
        self.host
            .ensure_specialized_comptime_body(decl, &spec_args)
            .ok()
            .flatten()
    }

    /// Never execute a deferred receiver against an unspecialized trait
    /// declaration. Re-elaboration must discharge every pending goal.
    #[inline(never)]
    fn specialize_deferred_body(&mut self, decl: DeclId, args: &[VmVal]) -> VmResult<Arc<BodyIr>> {
        self.try_specialize_positional_body(decl, args)
            .filter(|body| !body.header.flags.contains(BodyFlags::DEFERRED_TRAIT_GOAL))
            .ok_or_else(|| VmError::HostError(
                "could not discharge a deferred trait obligation with the given comptime inputs".into()
            ))
    }

    /// Reduce any closed `TermData::ComptimeCall` inside a type term (e.g.
    /// `?RegexCaptureType("(ssh)://...")` -> `?Tuple<str, str, str, str, str, ?str>`)
    /// so `CodeBinding` / `ExprCode` inspect the real normalized type.
    pub(crate) fn normalize_closed_type_term(&mut self, ty: TermId) -> VmResult<TermId> {
        let tid = self.host.tid();
        match self.pool().view(ty) {
            TermData::Optional(inner) => {
                let n = self.normalize_closed_type_term(inner)?;
                if n == inner {
                    Ok(ty)
                } else {
                    Ok(self.pool().intern_term(tid, &TermKey::Optional(n)))
                }
            }
            TermData::ComptimeCall {
                decl,
                type_args,
                args,
                ..
            } => {
                let t_args: SmallVec<[TermId; 4]> = type_args.into_iter().collect();
                let v_args: SmallVec<[TermId; 4]> = args.into_iter().collect();
                if t_args
                    .iter()
                    .chain(v_args.iter())
                    .any(|&a| self.term_has_symbolic_type_param(a) || a == TermId::ANY_TYPE)
                {
                    return Ok(ty);
                }
                let pushed = !t_args.is_empty();
                if pushed {
                    self.call_type_args.push((decl, t_args));
                }
                let vm_args: SmallVec<[VmVal; 8]> = v_args.into_iter().map(VmVal::term).collect();
                let eval_res = self.call_decl_val(decl, &vm_args);
                if pushed {
                    self.call_type_args.pop();
                }
                let val = eval_res?;
                let reduced = self.freeze_to_term(val, FreezeMode::MaterializeClosed)?;
                if reduced == ty {
                    Ok(ty)
                } else {
                    self.normalize_closed_type_term(reduced)
                }
            }
            _ => Ok(ty),
        }
    }

    pub fn with_tier(mut self, tier: ExecutionTier) -> Self {
        self.tier = tier;
        self
    }

    pub fn with_jit_engine(mut self, jit: &'a ComptimeJitEngine) -> Self {
        self.jit_override = Some(jit);
        self
    }

    pub fn with_closures(mut self, closures: Vec<LiveClosure>) -> Self {
        self.closures = closures;
        self
    }

    pub fn into_closures(self) -> Vec<LiveClosure> {
        self.closures
    }

    #[inline]
    pub(crate) fn active_jit_engine(&self) -> &ComptimeJitEngine {
        self.jit_override
            .or_else(|| self.host.jit_engine())
            .unwrap_or_else(|| global_default_jit_engine())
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

    /// Reclaim all evaluation-local temporary objects in O(1) amortized time.
    #[inline]
    pub fn reset_arena(&mut self) {
        self.arena.reset();
        self.arena_provenance.clear();
        self.has_key_probes.clear();
    }

    /// Resolve the defining package `PackageId` of the code currently executing in `ComptimeVm`
    /// (Proposal 0019 §5: strictly defining declaration's package, never caller/worker/TLS).
    pub(crate) fn active_defining_pkg(&self) -> fcu::PackageId {
        if let Some(fcu) = self.host.fcu() {
            if let Some(frame) = self.frames.last()
                && let Some(meta) = fcu.decls.meta(frame.decl)
            {
                return meta.pkg;
            }
            if let Some(meta) = fcu.decls.meta(DeclId(self.owner_unit.id)) {
                return meta.pkg;
            }
        }
        fcu::PackageId(0)
    }

    /// Resolve the observer package `PackageId` of `self.owner_unit` so callers retain
    /// transitive observations from nested cross-package comptime calls.
    pub(crate) fn active_observer_pkg(&self) -> fcu::PackageId {
        if let Some(fcu) = self.host.fcu()
            && let Some(meta) = fcu.decls.meta(DeclId(self.owner_unit.id))
        {
            return meta.pkg;
        }
        self.active_defining_pkg()
    }

    pub(crate) fn record_build_obs(&mut self, obs: fcu::BuildObservation) {
        self.allow_memoize = false;
        if let Some(fcu) = self.host.fcu() {
            let obs_pkg = self.active_observer_pkg();
            fcu.build_observations
                .record(obs_pkg, Some(self.owner_unit), obs.clone());
            let def_pkg = self.active_defining_pkg();
            if def_pkg != obs_pkg {
                fcu.build_observations.record(def_pkg, None, obs);
            }
        }
    }

    fn resolve_struct_field_type(&mut self, struct_ty: TermId, field_idx: usize) -> TermId {
        if let TermData::Nominal { decl, .. } = self.pool().view(struct_ty)
            && let Ok(hdr) = self.host.ensure_nominal_header(decl)
        {
            let slice = self.pool().extra_slice(hdr.fields);
            if let Some(chunk) = slice.chunks_exact(2).nth(field_idx) {
                return TermId(chunk[1]);
            }
        }
        TermId::ANY_TYPE
    }

    fn alloc_tracked_object_from_features(
        &mut self,
        entries: &[(Option<String>, fcu::BuildFeatureValue)],
        prov: BuildProvenance,
    ) -> VmResult<ComptimeVal> {
        let tid = self.host.tid();
        let list_nf = self.host.fcu().and_then(|f| f.protocols.list_nf_decl);
        let mut names = Vec::with_capacity(entries.len());
        let mut types = Vec::with_capacity(entries.len());
        let mut vals = Vec::with_capacity(entries.len());
        for (k, v) in entries {
            let sym = k.as_deref().map(|s| self.pool().intern_sym(tid, s));
            let (ty_t, val_t) = v.intern_into_pool(self.pool(), tid, list_nf);
            names.push(sym);
            types.push(ty_t);
            vals.push(ComptimeVal::term(val_t));
        }
        let handle = self.arena.alloc_typed_object(names, types, vals)?;
        if let Some((_, idx)) = handle.as_arena_handle() {
            self.arena_provenance.insert(idx, prov);
        }
        Ok(handle)
    }

    /// Inspect `term` to see if it is one of the 4 contextual `build.*` sentinels
    /// (`build_mode`, `build_target`, `build_features`, `build_package_metadata`).
    /// If so, resolve it against the defining package's immutable `BuildInstance`.
    pub(crate) fn try_resolve_contextual_build_val(
        &mut self,
        term: TermId,
        ty_hint: TermId,
    ) -> VmResult<Option<ComptimeVal>> {
        let (fn_decl, bname, captured_sem_id) = match self.pool().view(term) {
            TermData::ValFunction { decl, args } => {
                let Some(&first) = args.first() else {
                    return Ok(None);
                };
                let TermData::ValSymbol(bsym) = self.pool().view(first) else {
                    return Ok(None);
                };
                let name = self.pool().sym_str(bsym).to_string();
                if !matches!(
                    name.as_str(),
                    "build_mode" | "build_target" | "build_features" | "build_package_metadata"
                ) {
                    return Ok(None);
                }
                let captured = args.get(1).and_then(|&t| match self.pool().view(t) {
                    TermData::ValInt(bi) => {
                        let lo = bi.limbs.first().copied().unwrap_or(0) as u64;
                        let hi = bi.limbs.get(1).copied().unwrap_or(0) as u64;
                        Some(lo | (hi << 32))
                    }
                    _ => None,
                });
                (decl, name, captured)
            }
            _ => return Ok(None),
        };

        let tid = self.host.tid();
        let def_pkg = self.active_defining_pkg();
        let inst = if let Some(fcu) = self.host.fcu() {
            if let Some(sem) = captured_sem_id
                && let Some(found) = fcu.build_instances.get_by_semantic_id(sem)
            {
                found
            } else {
                fcu.build_instances.get(def_pkg)
            }
        } else {
            return Ok(None);
        };

        match bname.as_str() {
            "build_mode" => {
                self.record_build_obs(fcu::BuildObservation {
                    owner_pkg_semantic_id: inst.pkg_semantic_id,
                    kind: fcu::BuildObservationKind::Mode {
                        observed_mode: inst.mode.clone(),
                    },
                });
                let msym = self.pool().intern_sym(tid, &inst.mode);
                let mterm = self.pool().intern_term(tid, &TermKey::ValSymbol(msym));
                Ok(Some(ComptimeVal::term(mterm)))
            }
            "build_target" => {
                self.allow_memoize = false;
                let owner_sem = inst.pkg_semantic_id;
                let target_ty = if ty_hint != TermId::ANY_TYPE {
                    ty_hint
                } else {
                    self.host
                        .ensure_const_val(fn_decl)
                        .map(|c| c.ty)
                        .unwrap_or(TermId::ANY_TYPE)
                };
                let feats_ty = self.resolve_struct_field_type(target_ty, 3);

                let arch_sym = self.pool().intern_sym(tid, &inst.target.arch);
                let os_sym = self.pool().intern_sym(tid, &inst.target.os);
                let arch_t = self.pool().intern_term(tid, &TermKey::ValSymbol(arch_sym));
                let os_t = self.pool().intern_term(tid, &TermKey::ValSymbol(os_sym));
                let bits_t = self
                    .pool()
                    .intern_term(tid, &TermKey::ValIntI32(inst.target.pointer_bits as i32));

                let mut names = Vec::with_capacity(inst.target.features.len());
                let mut types = Vec::with_capacity(inst.target.features.len());
                let mut vals = Vec::with_capacity(inst.target.features.len());
                for (fname, enabled) in &inst.target.features {
                    names.push(Some(self.pool().intern_sym(tid, fname)));
                    types.push(TermId::BOOL);
                    vals.push(ComptimeVal::bool(*enabled));
                }
                let entries_handle = self.arena.alloc_typed_object(names, types, vals)?;
                if let Some((_, idx)) = entries_handle.as_arena_handle() {
                    self.arena_provenance.insert(
                        idx,
                        BuildProvenance::TargetFeaturesObj {
                            owner_pkg_sem: owner_sem,
                        },
                    );
                }
                let feats_decl = nominal_decl_of(self.pool(), feats_ty);
                let feats_handle =
                    self.arena
                        .alloc_struct(feats_ty, feats_decl, vec![entries_handle])?;
                if let Some((_, idx)) = feats_handle.as_arena_handle() {
                    self.arena_provenance.insert(
                        idx,
                        BuildProvenance::TargetFeatures {
                            owner_pkg_sem: owner_sem,
                        },
                    );
                }
                let target_decl = nominal_decl_of(self.pool(), target_ty);
                let target_handle = self.arena.alloc_struct(
                    target_ty,
                    target_decl,
                    vec![
                        ComptimeVal::term(arch_t),
                        ComptimeVal::term(os_t),
                        ComptimeVal::term(bits_t),
                        feats_handle,
                    ],
                )?;
                if let Some((_, idx)) = target_handle.as_arena_handle() {
                    self.arena_provenance.insert(
                        idx,
                        BuildProvenance::Target {
                            owner_pkg_sem: owner_sem,
                        },
                    );
                }
                Ok(Some(target_handle))
            }
            "build_features" => {
                self.allow_memoize = false;
                let owner_sem = inst.pkg_semantic_id;
                let mf_ty = if ty_hint != TermId::ANY_TYPE {
                    ty_hint
                } else {
                    self.host
                        .ensure_const_val(fn_decl)
                        .map(|c| c.ty)
                        .unwrap_or(TermId::ANY_TYPE)
                };
                let entries_handle = self.alloc_tracked_object_from_features(
                    &inst.accepted_features,
                    BuildProvenance::SelfFeaturesObj {
                        owner_pkg_sem: owner_sem,
                    },
                )?;
                let mf_decl = nominal_decl_of(self.pool(), mf_ty);
                let mf_handle = self
                    .arena
                    .alloc_struct(mf_ty, mf_decl, vec![entries_handle])?;
                if let Some((_, idx)) = mf_handle.as_arena_handle() {
                    self.arena_provenance.insert(
                        idx,
                        BuildProvenance::SelfFeatures {
                            owner_pkg_sem: owner_sem,
                        },
                    );
                }
                Ok(Some(mf_handle))
            }
            "build_package_metadata" => {
                if captured_sem_id.is_some() {
                    return Ok(Some(ComptimeVal::term(term)));
                }
                self.allow_memoize = false;
                let bsym = self.pool().intern_sym(tid, "build_package_metadata");
                let bsym_term = self.pool().intern_term(tid, &TermKey::ValSymbol(bsym));
                let sem = inst.pkg_semantic_id;
                let limbs = [(sem & 0xFFFF_FFFF) as u32, (sem >> 32) as u32];
                let sem_term = self.pool().intern_term(
                    tid,
                    &TermKey::ValIntBig {
                        negative: false,
                        limbs: &limbs,
                    },
                );
                let bound = self.pool().intern_term(
                    tid,
                    &TermKey::ValFunction {
                        decl: fn_decl,
                        args: &[bsym_term, sem_term],
                    },
                );
                Ok(Some(ComptimeVal::term(bound)))
            }
            _ => Ok(None),
        }
    }

    /// Execute `build.package_metadata(alias)` against the captured defining package's direct
    /// dependency table (`owner_sem_override` if saved/aliased/re-exported, else active defining pkg).
    pub(crate) fn eval_build_package_metadata_call(
        &mut self,
        owner_sem_override: Option<u64>,
        args: &[ComptimeVal],
        result_ty: TermId,
    ) -> VmResult<ComptimeVal> {
        self.allow_memoize = false;
        let Some(&alias_val) = args.first() else {
            return Err(VmError::InvalidOperation(
                "build.package_metadata expects (alias: str)".into(),
            ));
        };
        let alias = self
            .arena
            .read_str(self.pool(), alias_val)
            .ok_or_else(|| VmError::TypeMismatch {
                expected: "str",
                detail: "build.package_metadata alias must be a string".into(),
            })?
            .to_string();

        let (owner_inst, is_config_eval) = if let Some(fcu) = self.host.fcu() {
            let is_cfg = fcu.build_instances.is_config_eval_mode();
            let inst = if let Some(sem) = owner_sem_override
                && let Some(found) = fcu.build_instances.get_by_semantic_id(sem)
            {
                found
            } else {
                let def_pkg = self.active_defining_pkg();
                fcu.build_instances.get(def_pkg)
            };
            (inst, is_cfg)
        } else {
            return Err(VmError::InvalidOperation(
                "build.package_metadata requires an active FCU mount".into(),
            ));
        };

        if is_config_eval {
            return Err(VmError::InvalidOperation(format!(
                "configuration cycle: `build.package_metadata(\"{alias}\")` cannot observe dependency metadata during configuration evaluation"
            )));
        }

        let owner_sem = owner_inst.pkg_semantic_id;
        let provider_sem = owner_inst.direct_dep(&alias);
        self.record_build_obs(fcu::BuildObservation {
            owner_pkg_semantic_id: owner_sem,
            kind: fcu::BuildObservationKind::DepAlias {
                alias: alias.clone(),
                provider_semantic_id: provider_sem,
            },
        });

        let (provider_features, prov_sem_for_tag) = if let Some(psem) = provider_sem
            && let Some(fcu) = self.host.fcu()
            && let Some(pinst) = fcu.build_instances.get_by_semantic_id(psem)
        {
            (pinst.accepted_features.clone(), Some(psem))
        } else {
            (Vec::new(), None)
        };

        let mf_ty = self.resolve_struct_field_type(result_ty, 0);
        let entries_handle = if let Some(psem) = prov_sem_for_tag {
            self.alloc_tracked_object_from_features(
                &provider_features,
                BuildProvenance::DepFeaturesObj {
                    owner_pkg_sem: owner_sem,
                    alias: alias.clone(),
                    provider_sem: psem,
                },
            )?
        } else {
            self.arena
                .alloc_typed_object(Vec::new(), Vec::new(), Vec::new())?
        };
        let mf_decl = nominal_decl_of(self.pool(), mf_ty);
        let mf_handle = self
            .arena
            .alloc_struct(mf_ty, mf_decl, vec![entries_handle])?;
        if let Some(psem) = prov_sem_for_tag
            && let Some((_, idx)) = mf_handle.as_arena_handle()
        {
            self.arena_provenance.insert(
                idx,
                BuildProvenance::DepFeatures {
                    owner_pkg_sem: owner_sem,
                    alias: alias.clone(),
                    provider_sem: psem,
                },
            );
        }
        let pm_decl = nominal_decl_of(self.pool(), result_ty);
        let pm_handle = self
            .arena
            .alloc_struct(result_ty, pm_decl, vec![mf_handle])?;
        if let Some(psem) = prov_sem_for_tag
            && let Some((_, idx)) = pm_handle.as_arena_handle()
        {
            self.arena_provenance.insert(
                idx,
                BuildProvenance::DepPackageMeta {
                    owner_pkg_sem: owner_sem,
                    alias,
                    provider_sem: psem,
                },
            );
        }
        Ok(pm_handle)
    }

    pub(crate) fn record_field_read_provenance(&mut self, base: ComptimeVal, field_idx: u32) {
        let Some((_, idx)) = base.as_arena_handle() else {
            return;
        };
        let Some(prov) = self.arena_provenance.get(&idx).cloned() else {
            return;
        };
        if let BuildProvenance::Target { owner_pkg_sem } = prov
            && let Some(fcu) = self.host.fcu()
            && let Some(inst) = fcu.build_instances.get_by_semantic_id(owner_pkg_sem)
        {
            match field_idx {
                0 => self.record_build_obs(fcu::BuildObservation {
                    owner_pkg_semantic_id: owner_pkg_sem,
                    kind: fcu::BuildObservationKind::TargetArch {
                        observed: inst.target.arch.clone(),
                    },
                }),
                1 => self.record_build_obs(fcu::BuildObservation {
                    owner_pkg_semantic_id: owner_pkg_sem,
                    kind: fcu::BuildObservationKind::TargetOs {
                        observed: inst.target.os.clone(),
                    },
                }),
                2 => self.record_build_obs(fcu::BuildObservation {
                    owner_pkg_semantic_id: owner_pkg_sem,
                    kind: fcu::BuildObservationKind::TargetPointerBits {
                        observed: inst.target.pointer_bits,
                    },
                }),
                // field 3 is `features: TargetFeatures`, which carries its own fine-grained provenance!
                _ => {}
            }
        }
    }

    pub(crate) fn record_whole_provenance(&mut self, prov: &BuildProvenance) {
        let Some(fcu) = self.host.fcu() else {
            return;
        };
        match prov {
            BuildProvenance::Target { owner_pkg_sem }
            | BuildProvenance::TargetFeatures { owner_pkg_sem }
            | BuildProvenance::TargetFeaturesObj { owner_pkg_sem } => {
                if let Some(inst) = fcu.build_instances.get_by_semantic_id(*owner_pkg_sem) {
                    self.record_build_obs(fcu::BuildObservation {
                        owner_pkg_semantic_id: *owner_pkg_sem,
                        kind: fcu::BuildObservationKind::TargetWhole {
                            fingerprint: inst.target_whole_fingerprint(),
                        },
                    });
                }
            }
            BuildProvenance::SelfFeatures { owner_pkg_sem }
            | BuildProvenance::SelfFeaturesObj { owner_pkg_sem } => {
                if let Some(inst) = fcu.build_instances.get_by_semantic_id(*owner_pkg_sem) {
                    self.record_build_obs(fcu::BuildObservation {
                        owner_pkg_semantic_id: *owner_pkg_sem,
                        kind: fcu::BuildObservationKind::SelfFeatureWhole {
                            fingerprint: inst.features_whole_fingerprint(),
                        },
                    });
                }
            }
            BuildProvenance::DepPackageMeta {
                owner_pkg_sem,
                alias,
                provider_sem,
            }
            | BuildProvenance::DepFeatures {
                owner_pkg_sem,
                alias,
                provider_sem,
            }
            | BuildProvenance::DepFeaturesObj {
                owner_pkg_sem,
                alias,
                provider_sem,
            } => {
                if let Some(pinst) = fcu.build_instances.get_by_semantic_id(*provider_sem) {
                    self.record_build_obs(fcu::BuildObservation {
                        owner_pkg_semantic_id: *owner_pkg_sem,
                        kind: fcu::BuildObservationKind::DepFeatureWhole {
                            alias: alias.clone(),
                            provider_semantic_id: *provider_sem,
                            fingerprint: pinst.features_whole_fingerprint(),
                        },
                    });
                }
            }
        }
    }

    fn record_object_keys_provenance(&mut self, prov: &BuildProvenance) {
        let Some(fcu) = self.host.fcu() else {
            return;
        };
        match prov {
            BuildProvenance::TargetFeatures { owner_pkg_sem }
            | BuildProvenance::TargetFeaturesObj { owner_pkg_sem } => {
                if let Some(inst) = fcu.build_instances.get_by_semantic_id(*owner_pkg_sem) {
                    self.record_build_obs(fcu::BuildObservation {
                        owner_pkg_semantic_id: *owner_pkg_sem,
                        kind: fcu::BuildObservationKind::TargetFeatureKeys {
                            keys: inst.target_feature_keys(),
                        },
                    });
                }
            }
            BuildProvenance::SelfFeatures { owner_pkg_sem }
            | BuildProvenance::SelfFeaturesObj { owner_pkg_sem } => {
                if let Some(inst) = fcu.build_instances.get_by_semantic_id(*owner_pkg_sem) {
                    self.record_build_obs(fcu::BuildObservation {
                        owner_pkg_semantic_id: *owner_pkg_sem,
                        kind: fcu::BuildObservationKind::SelfFeatureKeys {
                            keys: inst.feature_keys(),
                        },
                    });
                }
            }
            BuildProvenance::DepFeatures {
                owner_pkg_sem,
                alias,
                provider_sem,
            }
            | BuildProvenance::DepFeaturesObj {
                owner_pkg_sem,
                alias,
                provider_sem,
            } => {
                if let Some(pinst) = fcu.build_instances.get_by_semantic_id(*provider_sem) {
                    self.record_build_obs(fcu::BuildObservation {
                        owner_pkg_semantic_id: *owner_pkg_sem,
                        kind: fcu::BuildObservationKind::DepFeatureKeys {
                            alias: alias.clone(),
                            provider_semantic_id: *provider_sem,
                            keys: pinst.feature_keys(),
                        },
                    });
                }
            }
            other => self.record_whole_provenance(other),
        }
    }

    fn record_object_has_provenance(&mut self, prov: &BuildProvenance, key: &str, present: bool) {
        match prov {
            BuildProvenance::TargetFeatures { owner_pkg_sem }
            | BuildProvenance::TargetFeaturesObj { owner_pkg_sem } => {
                self.record_build_obs(fcu::BuildObservation {
                    owner_pkg_semantic_id: *owner_pkg_sem,
                    kind: fcu::BuildObservationKind::TargetFeatureHas {
                        key: key.to_string(),
                        present,
                    },
                });
            }
            BuildProvenance::SelfFeatures { owner_pkg_sem }
            | BuildProvenance::SelfFeaturesObj { owner_pkg_sem } => {
                self.record_build_obs(fcu::BuildObservation {
                    owner_pkg_semantic_id: *owner_pkg_sem,
                    kind: fcu::BuildObservationKind::SelfFeatureHas {
                        key: key.to_string(),
                        present,
                    },
                });
            }
            BuildProvenance::DepFeatures {
                owner_pkg_sem,
                alias,
                provider_sem,
            }
            | BuildProvenance::DepFeaturesObj {
                owner_pkg_sem,
                alias,
                provider_sem,
            } => {
                self.record_build_obs(fcu::BuildObservation {
                    owner_pkg_semantic_id: *owner_pkg_sem,
                    kind: fcu::BuildObservationKind::DepFeatureHas {
                        alias: alias.clone(),
                        provider_semantic_id: *provider_sem,
                        key: key.to_string(),
                        present,
                    },
                });
            }
            other => self.record_whole_provenance(other),
        }
    }

    fn check_expected_has_key(&self, prov: &BuildProvenance, key: &str) -> Option<bool> {
        let fcu = self.host.fcu()?;
        match prov {
            BuildProvenance::TargetFeatures { owner_pkg_sem }
            | BuildProvenance::TargetFeaturesObj { owner_pkg_sem } => Some(
                fcu.build_instances
                    .get_by_semantic_id(*owner_pkg_sem)?
                    .target_feature_has(key),
            ),
            BuildProvenance::SelfFeatures { owner_pkg_sem }
            | BuildProvenance::SelfFeaturesObj { owner_pkg_sem } => Some(
                fcu.build_instances
                    .get_by_semantic_id(*owner_pkg_sem)?
                    .feature_has(key),
            ),
            BuildProvenance::DepFeatures { provider_sem, .. }
            | BuildProvenance::DepFeaturesObj { provider_sem, .. } => Some(
                fcu.build_instances
                    .get_by_semantic_id(*provider_sem)?
                    .feature_has(key),
            ),
            _ => None,
        }
    }

    fn record_object_get_provenance(
        &mut self,
        prov: &BuildProvenance,
        key: &str,
        wanted_ty_term: Option<TermId>,
    ) {
        let Some(fcu) = self.host.fcu() else {
            return;
        };
        let list_nf = fcu.protocols.list_nf_decl;
        let type_key = wanted_ty_term
            .map(|t| {
                let resolved = self.resolve_active_type_term(t);
                if resolved == TermId::ANY_TYPE {
                    "Any".to_string()
                } else {
                    fcu::canonical_type_key_of_term_basic(self.pool(), resolved, list_nf)
                }
            })
            .unwrap_or_else(|| "Any".to_string());

        match prov {
            BuildProvenance::TargetFeatures { owner_pkg_sem }
            | BuildProvenance::TargetFeaturesObj { owner_pkg_sem } => {
                if let Some(inst) = fcu.build_instances.get_by_semantic_id(*owner_pkg_sem) {
                    self.record_build_obs(fcu::BuildObservation {
                        owner_pkg_semantic_id: *owner_pkg_sem,
                        kind: fcu::BuildObservationKind::TargetFeatureGet {
                            key: key.to_string(),
                            observed: inst.target_feature_get(key),
                        },
                    });
                }
            }
            BuildProvenance::SelfFeatures { owner_pkg_sem }
            | BuildProvenance::SelfFeaturesObj { owner_pkg_sem } => {
                if let Some(inst) = fcu.build_instances.get_by_semantic_id(*owner_pkg_sem) {
                    let fp = inst.feature_get_fingerprint(key, &type_key);
                    self.record_build_obs(fcu::BuildObservation {
                        owner_pkg_semantic_id: *owner_pkg_sem,
                        kind: fcu::BuildObservationKind::SelfFeatureGet {
                            key: key.to_string(),
                            type_key,
                            value_fingerprint: fp,
                        },
                    });
                }
            }
            BuildProvenance::DepFeatures {
                owner_pkg_sem,
                alias,
                provider_sem,
            }
            | BuildProvenance::DepFeaturesObj {
                owner_pkg_sem,
                alias,
                provider_sem,
            } => {
                if let Some(pinst) = fcu.build_instances.get_by_semantic_id(*provider_sem) {
                    let fp = pinst.feature_get_fingerprint(key, &type_key);
                    self.record_build_obs(fcu::BuildObservation {
                        owner_pkg_semantic_id: *owner_pkg_sem,
                        kind: fcu::BuildObservationKind::DepFeatureGet {
                            alias: alias.clone(),
                            provider_semantic_id: *provider_sem,
                            key: key.to_string(),
                            type_key,
                            value_fingerprint: fp,
                        },
                    });
                }
            }
            other => self.record_whole_provenance(other),
        }
    }

    pub(crate) fn find_provenance_on_val(&self, val: ComptimeVal) -> Option<BuildProvenance> {
        let materialized = if let Some(ref_id) = val.as_slot_ref() {
            self.slots
                .read_ref_val(&self.arena, self.host.pool(), ref_id)
                .ok()?
        } else {
            val
        };
        let (_, idx) = materialized.as_arena_handle()?;
        self.arena_provenance.get(&idx).cloned()
    }

    fn record_whole_provenance_if_tracked(&mut self, val: ComptimeVal) {
        if self.suppress_freeze_whole {
            return;
        }
        if let Some(prov) = self.find_provenance_on_val(val) {
            self.record_whole_provenance(&prov);
        }
    }

    /// Materialize a `SlotRef` into its current [`ComptimeVal`] without writing to `SemanticPool`.
    #[inline]
    pub(crate) fn materialize_val(&self, val: ComptimeVal) -> VmResult<ComptimeVal> {
        if let Some(ref_id) = val.as_slot_ref() {
            self.slots
                .read_ref_val(&self.arena, self.host.pool(), ref_id)
        } else {
            Ok(val)
        }
    }

    /// Strict freeze boundary converting a [`ComptimeVal`] to an immutable [`TermId`].
    pub fn freeze_to_term(&mut self, val: VmVal, mode: FreezeMode) -> VmResult<TermId> {
        self.record_whole_provenance_if_tracked(val);
        let tid = self.host.tid();
        let pool = self.host.pool();
        self.slots.freeze_to_term(&self.arena, pool, tid, val, mode)
    }

    /// Evaluate a `BodyIr` with explicit argument `VmVal`s according to `self.tier`,
    /// returning the frozen closed `TermId` and reclaiming temporary arena memory at top-level exit.
    pub fn eval_body(&mut self, body: &Arc<BodyIr>, args: &[VmVal]) -> VmResult<TermId> {
        let val = self.eval_body_val(body, args)?;
        let term = self.freeze_to_term(val, FreezeMode::StrictClosed)?;
        if self.frames.is_empty() {
            self.reset_arena();
        }
        Ok(term)
    }

    /// Evaluate a `BodyIr` and return its raw [`VmVal`] (preserving `Code` or `SlotRef` if
    /// needed by CMTT or reference-returning helpers; callers crossing a `TermId` boundary MUST
    /// call [`Self::freeze_to_term`]).
    pub fn eval_body_val(&mut self, body: &Arc<BodyIr>, args: &[VmVal]) -> VmResult<VmVal> {
        if body.header.flags.contains(BodyFlags::DEFERRED_TRAIT_GOAL) {
            let concrete = self.specialize_deferred_body(body.header.decl, args)?;
            return self.eval_body_val(&concrete, args);
        }
        let use_tier1 = match self.tier {
            ExecutionTier::Tier0Only => false,
            ExecutionTier::Tier1Only | ExecutionTier::JitBaseline | ExecutionTier::JitOsr => true,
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
        let term = self.freeze_to_term(val, FreezeMode::StrictClosed)?;
        if self.frames.is_empty() {
            self.reset_arena();
        }
        Ok(term)
    }

    /// Explicitly evaluate a compiled [`ComptimeBc`] and return its raw [`VmVal`] without
    /// freezing to `SemanticPool` (useful for zero-pool-pollution and JIT hotness tests).
    pub fn eval_bc_val(&mut self, bc: &ComptimeBytecode, args: &[VmVal]) -> VmResult<VmVal> {
        self.exec_bytecode_val(bc, args)
    }

    /// Explicitly evaluate a compiled [`ComptimeBc`] using **Tier 1** (fixed 32-bit register VM).
    pub fn eval_body_tier1(&mut self, bc: &ComptimeBytecode, args: &[VmVal]) -> VmResult<TermId> {
        let val = self.exec_bytecode_val(bc, args)?;
        let term = self.freeze_to_term(val, FreezeMode::StrictClosed)?;
        if self.frames.is_empty() {
            self.reset_arena();
        }
        Ok(term)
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
        if body.header.flags.contains(BodyFlags::DEFERRED_TRAIT_GOAL) {
            let concrete = self.specialize_deferred_body(body.header.decl, args)?;
            return self.eval_body_val_step(&concrete, args);
        }
        let tid = self.host.tid();
        let bc = Arc::new(compile_body_ir(Arc::clone(body), self.host.pool(), tid)?);
        self.push_frame(body, args)?;
        if let Err(e) = self.check_body_preconditions(body) {
            self.pop_frame();
            return Err(e);
        }
        let local_slots = self.init_bc_local_slots(&bc);
        let activation = BytecodeActivation {
            regs: [ComptimeVal::UNINIT; 32],
            local_slots,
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
                if self.frames.is_empty() {
                    self.arena.reset();
                }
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
                let local_slots = self.init_bc_local_slots(&bc);
                let activation = BytecodeActivation {
                    regs: [ComptimeVal::UNINIT; 32],
                    local_slots,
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
        let bc = if body.header.flags.contains(BodyFlags::DEFERRED_TRAIT_GOAL) {
            let concrete = self.specialize_deferred_body(decl, args)?;
            return self.eval_body_val_step(&concrete, args);
        } else if let Some(cache) = self.host.bytecode_cache() {
            cache.get_or_compile(decl, &body, self.host.pool(), tid)?
        } else {
            Arc::new(compile_body_ir(Arc::clone(&body), self.host.pool(), tid)?)
        };
        self.push_frame(&body, args)?;
        if let Err(e) = self.check_body_preconditions(&body) {
            self.pop_frame();
            return Err(e);
        }
        let local_slots = self.init_bc_local_slots(&bc);
        let activation = BytecodeActivation {
            regs: [ComptimeVal::UNINIT; 32],
            local_slots,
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
                if self.frames.is_empty() {
                    self.arena.reset();
                }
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
        self.arena = frame.arena;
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
        let val = self.call_decl_impl(decl, args, true)?;
        let term = self.freeze_to_term(val, FreezeMode::StrictClosed)?;
        if self.frames.is_empty() {
            self.reset_arena();
        }
        Ok(term)
    }

    /// Call a `comptime fn` declaration by `DeclId`, returning raw [`VmVal`] (supports
    /// `ComptimeReference*` arguments and CMTT `Code` returns).
    pub fn call_decl_val(&mut self, decl: DeclId, args: &[VmVal]) -> VmResult<VmVal> {
        self.call_decl_impl(decl, args, false)
    }

    fn call_decl_impl(
        &mut self,
        decl: DeclId,
        args: &[VmVal],
        frozen_result: bool,
    ) -> VmResult<VmVal> {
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
                        if let Some(&first) = bargs.first()
                            && let TermData::ValSymbol(bsym) = self.pool().view(first)
                            && self.pool().sym_str(bsym) == "build_package_metadata"
                        {
                            let captured_sem =
                                bargs.get(1).and_then(|&t| match self.pool().view(t) {
                                    TermData::ValInt(bi) => {
                                        let lo = bi.limbs.first().copied().unwrap_or(0) as u64;
                                        let hi = bi.limbs.get(1).copied().unwrap_or(0) as u64;
                                        Some(lo | (hi << 32))
                                    }
                                    _ => None,
                                });
                            let mut sig_cur = cval.ty;
                            let ret_ty = loop {
                                match self.pool().view(sig_cur) {
                                    TermData::ComptimeFunction(i)
                                    | TermData::PureFunction(i)
                                    | TermData::UnsafeFunction(i)
                                    | TermData::AbiFunction { inner: i, .. }
                                    | TermData::NormalFormFunction { inner: i, .. } => sig_cur = i,
                                    TermData::Function { result, .. } => break result,
                                    _ => break TermId::ANY_TYPE,
                                }
                            };
                            let mut mat_args: SmallVec<[ComptimeVal; 8]> =
                                SmallVec::with_capacity(args.len());
                            for &a in args {
                                mat_args.push(self.materialize_val(a)?);
                            }
                            return self.eval_build_package_metadata_call(
                                captured_sem,
                                &mat_args,
                                ret_ty,
                            );
                        }
                        if fn_decl == decl {
                            if let Some(&first) = bargs.first() {
                                if let TermData::ValSymbol(bsym) = self.pool().view(first) {
                                    let bname = self.pool().sym_str(bsym).to_string();
                                    let mut sig_cur = cval.ty;
                                    let ret_ty = loop {
                                        match self.pool().view(sig_cur) {
                                            TermData::ComptimeFunction(i)
                                            | TermData::PureFunction(i)
                                            | TermData::UnsafeFunction(i)
                                            | TermData::AbiFunction { inner: i, .. }
                                            | TermData::NormalFormFunction { inner: i, .. } => {
                                                sig_cur = i
                                            }
                                            TermData::Function { result, .. } => break result,
                                            _ => break TermId::ANY_TYPE,
                                        }
                                    };
                                    let mut mat_args: SmallVec<[ComptimeVal; 8]> =
                                        SmallVec::with_capacity(args.len());
                                    for &a in args {
                                        mat_args.push(self.materialize_val(a)?);
                                    }
                                    return self.eval_named_builtin_intrinsic_val(
                                        &bname, &mat_args, ret_ty,
                                    );
                                }
                            }
                        } else {
                            return self.call_decl_val(fn_decl, args);
                        }
                    }
                }
                if let Some(resolved) = self.try_resolve_contextual_build_val(cval.val, cval.ty)? {
                    return Ok(resolved);
                }
                return Ok(VmVal::term(cval.val));
            }
        }

        // Resolve any contextual `build.*` sentinels passed directly as call arguments
        // (e.g. `build.target.is_linux()` or `build.features.get(...)` invoked from a runtime
        // body via `exprs.rs`) BEFORE pushing the callee frame so `active_defining_pkg()` is
        // strictly the package that wrote the `build.*` expression!
        let mut resolved_args_buf: SmallVec<[VmVal; 8]> = SmallVec::new();
        let args: &[VmVal] = if args.iter().any(|a| a.as_term().is_some()) {
            let mut any_resolved = false;
            resolved_args_buf.reserve(args.len());
            for &a in args {
                if let Some(t) = a.as_term()
                    && let Some(resolved) =
                        self.try_resolve_contextual_build_val(t, TermId::ANY_TYPE)?
                {
                    resolved_args_buf.push(resolved);
                    any_resolved = true;
                } else {
                    resolved_args_buf.push(a);
                }
            }
            if any_resolved {
                &resolved_args_buf
            } else {
                args
            }
        } else {
            args
        };

        let is_pure_comptime_decl = self
            .host
            .ensure_decl_meta(decl)
            .map(|m| {
                m.flags.contains(DeclFlags::IS_PURE) && m.flags.contains(DeclFlags::IS_COMPTIME)
            })
            .unwrap_or(false);

        // Load the body before consulting a memo. Signature formation, phase
        // validation and all preparation work are required on a hit as well.
        // 2. Load `BodyIr` on-demand via `ComptimeHost` (`pt.ensure_comptime_body`),
        //    specialized generic comptime body when concrete `call_type_args` are active,
        //    or staged `PublishLocalDef` (falling back to template body + binding captures).
        let mut is_specialized_body = false;
        let mut spec_type_arg_count = 0usize;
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
            let (spec_body_opt, top_tys_len) = if let Some((call_decl, top_tys)) =
                self.call_type_args.last().cloned()
                && call_decl == decl
                && !top_tys.is_empty()
                && top_tys
                    .iter()
                    .all(|&t| !self.term_has_symbolic_type_param(t))
            {
                let n = top_tys.len();
                (
                    self.host.ensure_specialized_comptime_body(decl, &top_tys)?,
                    n,
                )
            } else {
                (None, 0)
            };
            if let Some(sb) = spec_body_opt {
                is_specialized_body = true;
                spec_type_arg_count = top_tys_len;
                (sb, Vec::new())
            } else {
                let base_body = self.host.ensure_comptime_body(decl)?;
                if base_body
                    .header
                    .flags
                    .contains(BodyFlags::DEFERRED_TRAIT_GOAL)
                {
                    is_specialized_body = true;
                    (self.specialize_deferred_body(decl, args)?, Vec::new())
                } else if base_body.header.flags.contains(BodyFlags::HAS_QUOTES)
                    && !args.is_empty()
                    && let Some(sb) = self.try_specialize_positional_body(decl, args)
                {
                    is_specialized_body = true;
                    spec_type_arg_count = 0;
                    (sb, Vec::new())
                } else {
                    (base_body, Vec::new())
                }
            }
        };

        // Track call count and decide Tier 0 vs Tier 1.
        let count = self.call_counts.entry(decl).or_insert(0);
        *count = count.saturating_add(1);
        let call_count = *count;

        let use_tier1 = match self.tier {
            ExecutionTier::Tier0Only => false,
            ExecutionTier::Tier1Only | ExecutionTier::JitBaseline | ExecutionTier::JitOsr => true,
            ExecutionTier::Auto { tier1_threshold } => {
                body.header.flags.contains(BodyFlags::HAS_LOOPS) || call_count >= tier1_threshold
            }
        };

        // Reuse requires a clean materialization boundary. A live arena may
        // carry sharing, caller slots or a smaller remaining memory budget.
        // Never freeze a key speculatively: freezing can record observations.
        let mut closed_args: SmallVec<[TermId; 8]> = SmallVec::new();
        let memo_eligible_body = frozen_result
            && !is_staged_decl(decl)
            && !is_specialized_body
            && self.frames.is_empty()
            && self.call_type_args.is_empty()
            && self.slots.cell_count() == 0
            && self.budget.call_depth == 0
            && self.arena.live_bytes() == 0
            && self.arena.max_bytes() == self.budget.max_arena_bytes
            && self.host.memo_dep_store().is_some()
            && body.header.decl == decl
            && body.header.phase() == Some(FunctionPhase::Comptime)
            && body.header.flags.contains(BodyFlags::PURE)
            && is_memo_eligible(
                is_pure_comptime_decl,
                args.iter().all(|&a| {
                    if let Some(t) = a.as_term()
                        && self.find_provenance_on_val(a).is_none()
                    {
                        closed_args.push(t);
                        true
                    } else {
                        false
                    }
                }),
                self.implicit_call_site.is_some(),
                self.allow_memoize,
            )
            && crate::memo::closed_computation(&body);
        let memo_flags = u16::from(use_tier1);
        if memo_eligible_body {
            let mut replayed_deps: SmallVec<[Dependee; 8]> = SmallVec::new();
            let hit = lookup_pure_memo(
                self.host.pool(),
                self.host.memo_dep_store(),
                &mut self.budget,
                &body,
                &closed_args,
                self.host.target_tag(),
                memo_flags,
                |dep| replayed_deps.push(dep),
            );
            if let Some(result_term) = hit {
                for dep in replayed_deps {
                    self.record_dep(dep);
                }
                return Ok(VmVal::term(result_term));
            }
        }

        // Snapshot purity/target-sensitivity/steps/deps for memo publication.
        let outer_allow_memo = self.allow_memoize;
        let outer_target_sens = self.target_sensitive;
        let start_steps = self.budget.steps_spent;
        if memo_eligible_body {
            self.recorded_deps_stack
                .push(vec![Dependee::SrcBodyHash(decl)]);
        }

        // Specialized comptime bodies already substitute clause parameters out of their
        // `BodyIr` parameter list, whereas `ValFunction` dispatch prepends bound clause
        // args when checking against the unspecialized body's `param_count`. Strip that
        // prefix so ordinary parameters bind to the right slots.
        let exec_args: &[VmVal] = if is_specialized_body
            && spec_type_arg_count > 0
            && args.len() == spec_type_arg_count + body.header.param_count as usize
        {
            &args[spec_type_arg_count..]
        } else {
            args
        };

        let pushed_has_key_probe = if args.len() == 2
            && let Some(prov) = self.find_provenance_on_val(args[0])
            && matches!(
                prov,
                BuildProvenance::TargetFeatures { .. }
                    | BuildProvenance::TargetFeaturesObj { .. }
                    | BuildProvenance::SelfFeatures { .. }
                    | BuildProvenance::SelfFeaturesObj { .. }
                    | BuildProvenance::DepFeatures { .. }
                    | BuildProvenance::DepFeaturesObj { .. }
            )
            && let Ok(key_mat) = self.materialize_val(args[1])
            && let Some(kt) = key_mat.as_term()
            && let TermData::ValSymbol(ksym) = self.pool().view(kt)
        {
            let key = self.pool().sym_str(ksym).to_string();
            self.has_key_probes.push(HasKeyProbe {
                obj_prov: prov,
                key,
                touched_non_key: false,
            });
            true
        } else {
            false
        };

        // Bytecode preparation can fail before the first instruction. Funnel
        // it through the same exit as execution so probe and dependency stacks
        // are balanced even if this VM is reused after a failed call.
        let eval_res = if use_tier1 {
            let tid = self.host.tid();
            let bc = if !is_staged_decl(decl)
                && !is_specialized_body
                && let Some(cache) = self.host.bytecode_cache()
            {
                cache.get_or_compile(decl, &body, self.host.pool(), tid)
            } else {
                compile_body_ir(Arc::clone(&body), self.host.pool(), tid).map(Arc::new)
            };
            bc.and_then(|bc| self.exec_bytecode_val_with_captures(&bc, exec_args, &staged_captures))
        } else {
            self.eval_body_tier0_val_with_captures(&body, exec_args, &staged_captures)
        };

        if pushed_has_key_probe {
            if let Some(probe) = self.has_key_probes.pop() {
                if let Ok(ret_v) = eval_res {
                    if !probe.touched_non_key
                        && let Some(ret_b) = ret_v.as_bool()
                        && self.check_expected_has_key(&probe.obj_prov, &probe.key) == Some(ret_b)
                    {
                        self.record_object_has_provenance(&probe.obj_prov, &probe.key, ret_b);
                    } else if probe.touched_non_key {
                        // Already recorded via `object_get` or `Whole`; no extra `Keys` needed.
                    } else {
                        self.record_object_keys_provenance(&probe.obj_prov);
                    }
                }
            }
        }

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

        let mut result_val = eval_res?;

        // Generative nominal identity for local types declared inside a comptime function
        // (e.g. `pure comptime fn PairOf(T: Type) -> Type { struct Pair { first: T, second: T }; Pair }`):
        // attach the enclosing call's argument terms to the returned `Nominal` so distinct calls
        // produce distinct nominal identities with instantiated field types.
        if !args.is_empty()
            && let Some(ret_term) = result_val.as_term()
            && let TermData::Nominal {
                decl: ret_decl,
                args: ret_args,
            } = self.pool().view(ret_term)
        {
            let mut is_local_to_decl = false;
            let mut cur_opt = self
                .host
                .ensure_decl_meta(ret_decl)
                .ok()
                .and_then(|m| m.parent.get());
            for _ in 0..8 {
                let Some(p) = cur_opt else { break };
                if p == decl {
                    is_local_to_decl = true;
                    break;
                }
                cur_opt = self
                    .host
                    .ensure_decl_meta(p)
                    .ok()
                    .and_then(|m| m.parent.get());
            }
            if is_local_to_decl {
                let existing: SmallVec<[TermId; 4]> = ret_args.into_iter().collect();
                let mut arg_terms: SmallVec<[TermId; 8]> =
                    SmallVec::with_capacity(args.len() + existing.len());
                let mut ok = true;
                for &a in args {
                    if let Ok(t) = self.freeze_to_term(a, FreezeMode::MaterializeClosed) {
                        arg_terms.push(t);
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    arg_terms.extend_from_slice(&existing);
                    let tid = self.host.tid();
                    let gen_term = self.pool().intern_term(
                        tid,
                        &TermKey::Nominal {
                            decl: ret_decl,
                            args: &arg_terms,
                        },
                    );
                    result_val = VmVal::term(gen_term);
                }
            }
        }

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
                    &body,
                    &closed_args,
                    host_tag,
                    memo_flags,
                    closed_res,
                    steps,
                    &collected_deps,
                    &self.budget,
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
    // Frame Management & Local Access (No-Pointer ComptimeSlots + ComptimeArena)
    // ========================================================================

    pub(crate) fn push_frame(&mut self, body: &BodyIr, args: &[VmVal]) -> VmResult<()> {
        if body.header.flags.contains(BodyFlags::DEFERRED_TRAIT_GOAL) {
            return Err(VmError::InvalidOperation(
                "cannot execute a template with pending trait obligations".into(),
            ));
        }
        self.budget.enter_call()?;
        let frame_depth = self.frames.len() as u16;
        let slots_cp = self.slots.checkpoint();
        let local_count = body.locals.len().max(args.len());
        let mut locals = vec![LocalBinding::Val(VmVal::UNINIT); local_count];

        for (i, &arg) in args.iter().enumerate() {
            locals[i] = LocalBinding::Val(arg);
        }

        self.frames.push(VmFrame {
            decl: body.header.decl,
            locals,
            frame_depth,
            slots_cp,
        });
        Ok(())
    }

    /// Initialize Tier-1 `local_slots` mirrored from the active `VmFrame` (for fast direct access
    /// in Tier 1 and Tier 2 JIT; `SlotCell` / `SlotRef` locals keep `UNINIT` / `SlotRef` sentinel).
    pub(crate) fn init_bc_local_slots(&self, bc: &ComptimeBc) -> Vec<ComptimeVal> {
        let mut slots = vec![ComptimeVal::UNINIT; bc.slot_count as usize];
        if let Some(frame) = self.frames.last() {
            let n = (bc.body_local_count as usize)
                .min(frame.locals.len())
                .min(slots.len());
            for i in 0..n {
                if let LocalBinding::Val(v) = frame.locals[i] {
                    slots[i] = v;
                }
            }
        }
        slots
    }

    /// Refresh `local_slots[0..body_local_count]` from `self.frames.last()` after an op that may
    /// have modified `VmFrame.locals` (e.g. `MATCH_TEST_PAT`, `borrow_local_as_ref`, `assign_place`).
    pub(crate) fn sync_frame_to_bc_slots(&self, bc: &ComptimeBc, local_slots: &mut [ComptimeVal]) {
        if let Some(frame) = self.frames.last() {
            let n = (bc.body_local_count as usize)
                .min(frame.locals.len())
                .min(local_slots.len());
            for i in 0..n {
                local_slots[i] = match frame.locals[i] {
                    LocalBinding::Val(v) => v,
                    LocalBinding::Cell(_) => ComptimeVal::UNINIT,
                };
            }
        }
    }

    /// Mirror direct scalar writes performed by Tier-2 JIT in `local_slots[0..body_local_count]`
    /// back into `self.frames.last_mut().locals` upon any JIT exit.
    pub(crate) fn sync_bc_slots_to_frame(&mut self, bc: &ComptimeBc, local_slots: &[ComptimeVal]) {
        if let Some(frame) = self.frames.last_mut() {
            let n = (bc.body_local_count as usize)
                .min(frame.locals.len())
                .min(local_slots.len());
            for i in 0..n {
                if let LocalBinding::Val(_) = frame.locals[i] {
                    let v = local_slots[i];
                    if !v.is_uninit() && !v.is_slot_ref() {
                        frame.locals[i] = LocalBinding::Val(v);
                    }
                }
            }
        }
    }

    pub(crate) fn pop_frame(&mut self) {
        if let Some(frame) = self.frames.pop() {
            self.slots.rollback_frame(frame.slots_cp);
        }
        self.budget.exit_call();
    }

    /// Reject capturing an active comptime value-reference (`SlotRef`, e.g. `self` in a
    /// `comptime fn` method) into a closure snapshot (`docs/comptime/index.md` L5, L228).
    pub(crate) fn check_capture_not_active_value_ref(
        &self,
        body: &BodyIr,
        cap: body_ir::CaptureSpec,
    ) -> VmResult<()> {
        let src_local = if cap.initializer.is_none() {
            Some(cap.binding)
        } else if let ExprView::Local(loc) = body.expr_view(cap.initializer) {
            Some(loc)
        } else {
            None
        };
        if let Some(loc) = src_local
            && let Some(frame) = self.frames.last()
            && let Some(LocalBinding::Val(raw)) = frame.locals.get(loc.index())
            && raw.is_slot_ref()
        {
            return Err(VmError::EscapedValueReference);
        }
        Ok(())
    }

    pub(crate) fn ensure_local_capacity(&mut self, local: LocalIdx) {
        let frame = self.frames.last_mut().expect("active frame");
        let idx = local.index();
        if idx >= frame.locals.len() {
            frame
                .locals
                .resize(idx + 1, LocalBinding::Val(VmVal::UNINIT));
        }
    }

    /// Read a local variable by value (ZERO `SemanticPool` writes: stays in `ComptimeVal`/`ComptimeArena`!).
    pub(crate) fn read_local_val(&mut self, local: LocalIdx) -> VmResult<VmVal> {
        let binding = {
            let frame = self.frames.last().expect("active frame");
            frame
                .locals
                .get(local.index())
                .copied()
                .ok_or(VmError::UninitLocal(local))?
        };
        let val = match binding {
            LocalBinding::Val(v) => {
                if v.is_uninit() {
                    return Err(VmError::UninitLocal(local));
                } else if let Some(ref_id) = v.as_slot_ref() {
                    let pool = self.host.pool();
                    self.slots.read_ref_val(&self.arena, pool, ref_id)?
                } else {
                    v
                }
            }
            LocalBinding::Cell(cell_id) => self.slots.read_cell_val(cell_id, local)?,
        };
        if val.is_arena_handle() {
            self.arena.mark_shared(val);
        }
        Ok(val)
    }

    /// Obtain a [`SlotRefId`] pointing to `local` (promoting an unaliased local lazily into a
    /// `SlotCell` ONLY when passed by `ArgumentPassing::ComptimeReference*`, or forwarding an
    /// existing `SlotRef`!).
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
        let local_meta = body.locals.get(local.index());
        let is_mutable = local_meta.is_some_and(|m| m.flags.contains(body_ir::LocalFlags::MUTABLE));
        match binding {
            LocalBinding::Cell(cell_id) => {
                Ok(self.slots.make_root_ref(cell_id, rebind && is_mutable))
            }
            LocalBinding::Val(v) => {
                if let Some(existing) = v.as_slot_ref() {
                    let meta = self.slots.ref_meta(existing)?;
                    let effective_rebind = meta.rebind && rebind;
                    return self.slots.project_ref(existing, &[], effective_rebind);
                }
                if v.is_uninit() {
                    return Err(VmError::UninitLocal(local));
                }
                if v.is_code() {
                    return Err(VmError::EscapedCodeHandle);
                }
                if let Some(decl) = v.as_abstract_param() {
                    return Err(VmError::AbstractParameterNotClosed(decl));
                }
                let ty = local_meta.map_or(TypeRef::from_closed(TermId::ANY_TYPE), |m| m.ty);
                // Per `docs/comptime/index.md` & `docs/resource-management/bindings.md`,
                // `let` bindings allow in-place field mutation (`writable = true`) while
                // forbidding whole-binding rebind (`rebind = is_mutable`).
                let cell = self.slots.alloc_cell_val_with_mutability(
                    v,
                    ty,
                    frame_depth,
                    self.budget.max_slots,
                    true,
                )?;
                self.frames.last_mut().expect("active frame").locals[local.index()] =
                    LocalBinding::Cell(cell);
                Ok(self.slots.make_root_ref(cell, rebind && is_mutable))
            }
        }
    }

    /// Initialize a `let` local binding in the current frame (ZERO `SlotCell` allocation unless aliased!).
    pub(crate) fn init_local(
        &mut self,
        _body: &BodyIr,
        local: LocalIdx,
        val: VmVal,
    ) -> VmResult<()> {
        self.ensure_local_capacity(local);
        self.frames.last_mut().expect("active frame").locals[local.index()] =
            LocalBinding::Val(val);
        Ok(())
    }

    /// Assign `value` to `local` (ZERO `SemanticPool` writes! Supports direct `LocalBinding::Val`,
    /// `SlotCell`, and incoming `SlotRef` with strict `rebind` enforcement!).
    pub(crate) fn assign_local(
        &mut self,
        _body: &BodyIr,
        local: LocalIdx,
        val: VmVal,
    ) -> VmResult<()> {
        self.ensure_local_capacity(local);
        let materialized = self.materialize_val(val)?;
        let binding = self.frames.last().expect("active frame").locals[local.index()];
        match binding {
            LocalBinding::Cell(cell_id) => self.slots.write_cell_val(cell_id, materialized),
            LocalBinding::Val(v) => {
                if let Some(ref_id) = v.as_slot_ref() {
                    let pool = self.host.pool();
                    self.slots.write_ref_val(
                        &mut self.arena,
                        pool,
                        ref_id,
                        &[],
                        materialized,
                        local,
                    )
                } else {
                    self.frames.last_mut().expect("active frame").locals[local.index()] =
                        LocalBinding::Val(materialized);
                    Ok(())
                }
            }
        }
    }

    /// Assign `value` to a nested field path `(root, fields)` in-place via `ComptimeSlots` +
    /// `ComptimeArena` (ZERO `SemanticPool` writes!).
    pub(crate) fn assign_place(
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
        let materialized = self.materialize_val(val)?;
        let (binding, frame_depth) = {
            let frame = self.frames.last().expect("active frame");
            (frame.locals[root.index()], frame.frame_depth)
        };
        match binding {
            LocalBinding::Cell(cell_id) => {
                let pool = self.host.pool();
                self.slots
                    .write_cell_path_val(&mut self.arena, pool, cell_id, fields, materialized)
            }
            LocalBinding::Val(v) => {
                if let Some(ref_id) = v.as_slot_ref() {
                    let pool = self.host.pool();
                    return self.slots.write_ref_val(
                        &mut self.arena,
                        pool,
                        ref_id,
                        fields,
                        materialized,
                        root,
                    );
                }
                if v.is_uninit() {
                    return Err(VmError::UninitLocal(root));
                }
                let ty = body
                    .locals
                    .get(root.index())
                    .map_or(TypeRef::from_closed(TermId::ANY_TYPE), |m| m.ty);
                let cell = self
                    .slots
                    .alloc_cell_val(v, ty, frame_depth, self.budget.max_slots)?;
                self.frames.last_mut().expect("active frame").locals[root.index()] =
                    LocalBinding::Cell(cell);
                let pool = self.host.pool();
                self.slots
                    .write_cell_path_val(&mut self.arena, pool, cell, fields, materialized)
            }
        }
    }

    /// Read a nested place `(root, fields)` as an immutable `TermId`.
    pub(crate) fn read_place_term(
        &mut self,
        root: LocalIdx,
        fields: &[FieldPathSeg],
    ) -> VmResult<TermId> {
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
        let val = match binding {
            LocalBinding::Cell(cell_id) => {
                if fields.is_empty() {
                    self.slots.read_cell_val(cell_id, root)?
                } else {
                    self.slots
                        .read_cell_path_val(&self.arena, pool, cell_id, fields)?
                }
            }
            LocalBinding::Val(v) => {
                if v.is_uninit() {
                    return Err(VmError::UninitLocal(root));
                }
                let mut cur = if let Some(ref_id) = v.as_slot_ref() {
                    self.slots.read_ref_val(&self.arena, pool, ref_id)?
                } else {
                    v
                };
                for &seg in fields {
                    cur = eval_field_read_val(
                        &self.arena,
                        pool,
                        cur,
                        seg.field_index,
                        seg.owner_opt(),
                    )?;
                }
                cur
            }
        };
        self.arena.freeze_val_to_term(pool, tid, val, false)
    }

    // ========================================================================
    // TIER 0: Direct `&BodyIr` Interpreter (Zero Compile Latency)
    // ========================================================================

    fn eval_body_tier0_val(&mut self, body: &Arc<BodyIr>, args: &[VmVal]) -> VmResult<VmVal> {
        self.eval_body_tier0_val_with_captures(body, args, &[])
    }

    fn eval_body_contract_cond(
        &mut self,
        body: &Arc<BodyIr>,
        cond_e: ExprId,
        violation_msg: &'static str,
    ) -> VmResult<()> {
        let val = match self.eval_expr_tier0(body, cond_e) {
            Ok(EvalFlow::Value(v) | EvalFlow::Return(v)) => v,
            Ok(EvalFlow::Break(_)) => return Err(VmError::InvalidControlFlow("uncaught break")),
            Ok(EvalFlow::Continue(_)) => {
                return Err(VmError::InvalidControlFlow("uncaught continue"));
            }
            // Genuine open/symbolic parameter probes cannot decide concrete contracts yet;
            // every concrete evaluation fault (`DivisionByZero`, `IntegerOverflow`,
            // `BudgetExhausted`, `CompileError`, etc.) MUST propagate (Issue 0172).
            Err(VmError::AbstractParameterNotClosed(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let term = match self.freeze_to_term(val, FreezeMode::MaterializeClosed) {
            Ok(t) => t,
            Err(VmError::AbstractParameterNotClosed(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        if term == TermId::VAL_TRUE || term == TermId::VAL_UNIT {
            return Ok(());
        }
        if term == TermId::VAL_FALSE {
            return Err(VmError::CompileError(violation_msg.into()));
        }
        // Tolerate genuinely symbolic/open contract terms during speculative probing,
        // but reject any concrete non-`true` result.
        let is_symbolic = matches!(
            self.pool().view(term),
            TermData::Rigid { .. }
                | TermData::Bound { .. }
                | TermData::ComptimeCall { .. }
                | TermData::NormalForm { .. }
                | TermData::AssociatedType { .. }
                | TermData::FieldType { .. }
        );
        if is_symbolic {
            Ok(())
        } else {
            Err(VmError::CompileError(violation_msg.into()))
        }
    }

    pub(crate) fn check_body_preconditions(&mut self, body: &Arc<BodyIr>) -> VmResult<()> {
        if !matches!(
            body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        ) {
            return Ok(());
        }
        // Read through the caller's value reference once per invocation.
        // Arena reads mark aggregates shared so later writes detach them.
        for entry in &body.contracts.entry_snapshots {
            self.budget.charge(1)?;
            let value = self.read_local_val(entry.param)?;
            self.init_local(body, entry.snapshot, value)?;
        }
        if body.contracts.preconditions.is_empty() {
            return Ok(());
        }
        let pre_ids: SmallVec<[ExprId; 4]> = body
            .contracts
            .preconditions
            .slice(&body.extra)
            .iter()
            .map(|&raw| ExprId(raw))
            .collect();
        for pre_e in pre_ids {
            self.eval_body_contract_cond(body, pre_e, "comptime `requires` precondition violated")?;
        }
        Ok(())
    }

    pub(crate) fn check_body_postconditions(
        &mut self,
        body: &Arc<BodyIr>,
        ret_val: VmVal,
    ) -> VmResult<()> {
        if !matches!(
            body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        ) || body.contracts.postconditions.is_empty()
        {
            return Ok(());
        }
        let post_ids: SmallVec<[ExprId; 4]> = body
            .contracts
            .postconditions
            .slice(&body.extra)
            .iter()
            .map(|&raw| ExprId(raw))
            .collect();
        if body.header.result_local.is_some() {
            self.init_local(body, body.header.result_local, ret_val)?;
        } else {
            // Defense-in-depth fallback for hand-built `BodyIr`s where `result_local` was not set:
            // bind any uninitialized non-param immutable local referenced directly in `post_ids`.
            let param_count = body.header.param_count as usize;
            let mut fallback_locals: SmallVec<[LocalIdx; 4]> = SmallVec::new();
            for &post_e in &post_ids {
                collect_uninit_postcond_locals(body, post_e, param_count, &mut fallback_locals);
            }
            for loc in fallback_locals {
                if body
                    .contracts
                    .entry_snapshots
                    .iter()
                    .any(|s| s.snapshot == loc)
                {
                    continue;
                }
                let is_uninit = self.frames.last().is_some_and(|f| {
                    matches!(
                        f.locals.get(loc.index()),
                        Some(LocalBinding::Val(v)) if v.is_uninit()
                    )
                });
                if is_uninit {
                    self.init_local(body, loc, ret_val)?;
                }
            }
        }
        for post_e in post_ids {
            self.eval_body_contract_cond(
                body,
                post_e,
                "comptime `ensures` postcondition violated",
            )?;
        }
        Ok(())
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
        if let Err(e) = self.check_body_preconditions(body) {
            self.pop_frame();
            return Err(e);
        }
        let res = if body.root.is_none() {
            Ok(VmVal::UNIT)
        } else {
            match self.eval_expr_tier0(body, body.root) {
                Ok(EvalFlow::Value(v) | EvalFlow::Return(v)) => Ok(v),
                Ok(EvalFlow::Break(_)) => Err(VmError::InvalidControlFlow("uncaught break")),
                Ok(EvalFlow::Continue(_)) => Err(VmError::InvalidControlFlow("uncaught continue")),
                Err(e) => Err(e),
            }
        };
        let res = match res {
            Ok(ret_val) => match self.check_body_postconditions(body, ret_val) {
                Ok(()) => Ok(ret_val),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        self.pop_frame();
        res
    }

    pub(crate) fn eval_expr_tier0(
        &mut self,
        body: &Arc<BodyIr>,
        expr: ExprId,
    ) -> VmResult<EvalFlow> {
        stacker::maybe_grow(128 * 1024, 2 * 1024 * 1024, || {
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
                0x3F..=0x63 | 0x75 | 0x9F..=0xA2 => self.eval_tier0_ops(body, expr),
                0x6B..=0x74 => self.eval_tier0_types(body, expr),
                0x76..=0x8F => self.eval_tier0_reflect_synth(body, expr),
                0x90..=0x9A => self.eval_tier0_spec_cmtt(body, expr),
                _ => Err(VmError::UnsupportedOp(raw_op)),
            }
        })
    }

    #[inline(never)]
    fn eval_tier0_lit(&mut self, body: &Arc<BodyIr>, expr: ExprId) -> VmResult<EvalFlow> {
        let ty = body.ty(expr).core;
        let tid = self.host.tid();
        match body.expr_view(expr) {
            // --- A. Literals, locals, functions, frozen/staged values (ZERO SemanticPool writes!) ---
            ExprView::Unit => Ok(EvalFlow::Value(VmVal::UNIT)),
            ExprView::LitBool(b) => Ok(EvalFlow::Value(VmVal::bool(b))),
            ExprView::LitChar(c) => Ok(EvalFlow::Value(ComptimeVal::from_char(c))),
            ExprView::LitF16(b) => Ok(EvalFlow::Value(ComptimeVal::from_f16_bits(b))),
            ExprView::LitBf16(b) => Ok(EvalFlow::Value(ComptimeVal::from_bf16_bits(b))),
            ExprView::LitF32(b) => Ok(EvalFlow::Value(ComptimeVal::from_f32_bits(b))),
            ExprView::LitF64(b) => Ok(EvalFlow::Value(self.arena.from_f64_bits(b)?)),
            ExprView::LitI64(v) => {
                if let TermData::Primitive(Primitive::BitVec(w)) = self.pool().view(ty) {
                    if v < 0 {
                        return Err(VmError::InvalidOperation(format!(
                            "negative literal {v} cannot be represented as BitVec<{w}>"
                        )));
                    }
                    let bv = crate::val_ops::bitvec_from_u64(w, v as u64, &mut self.budget)?;
                    return Ok(EvalFlow::Value(self.arena.alloc_bitvec(&bv)?));
                }
                let dom = IntDomain::from_type_term(self.pool(), ty);
                let val = match dom {
                    IntDomain::I8 if i8::try_from(v).is_ok() => ComptimeVal::from_i8(v as i8),
                    IntDomain::I16 if i16::try_from(v).is_ok() => ComptimeVal::from_i16(v as i16),
                    IntDomain::I32 if i32::try_from(v).is_ok() => ComptimeVal::from_i32(v as i32),
                    IntDomain::U8 if u8::try_from(v).is_ok() => ComptimeVal::from_u8(v as u8),
                    IntDomain::U16 if u16::try_from(v).is_ok() => ComptimeVal::from_u16(v as u16),
                    IntDomain::U32 if u32::try_from(v).is_ok() => ComptimeVal::from_u32(v as u32),
                    IntDomain::U64 if v >= 0 => self.arena.from_u64(v as u64)?,
                    IntDomain::Usize if usize::try_from(v).is_ok() => {
                        self.arena.from_usize(v as usize)?
                    }
                    IntDomain::Isize if isize::try_from(v).is_ok() => {
                        self.arena.from_isize(v as isize)?
                    }
                    _ => self.arena.from_i64(v)?,
                };
                Ok(EvalFlow::Value(val))
            }
            ExprView::LitU64(v) => {
                if let TermData::Primitive(Primitive::BitVec(w)) = self.pool().view(ty) {
                    let bv = crate::val_ops::bitvec_from_u64(w, v, &mut self.budget)?;
                    return Ok(EvalFlow::Value(self.arena.alloc_bitvec(&bv)?));
                }
                let dom = IntDomain::from_type_term(self.pool(), ty);
                let val = match dom {
                    IntDomain::U8 if u8::try_from(v).is_ok() => ComptimeVal::from_u8(v as u8),
                    IntDomain::U16 if u16::try_from(v).is_ok() => ComptimeVal::from_u16(v as u16),
                    IntDomain::U32 if u32::try_from(v).is_ok() => ComptimeVal::from_u32(v as u32),
                    IntDomain::Usize if usize::try_from(v).is_ok() => {
                        self.arena.from_usize(v as usize)?
                    }
                    IntDomain::I8 if i8::try_from(v).is_ok() => ComptimeVal::from_i8(v as i8),
                    IntDomain::I16 if i16::try_from(v).is_ok() => ComptimeVal::from_i16(v as i16),
                    IntDomain::I32 if i32::try_from(v).is_ok() => ComptimeVal::from_i32(v as i32),
                    IntDomain::I64 if i64::try_from(v).is_ok() => self.arena.from_i64(v as i64)?,
                    _ => self.arena.from_u64(v)?,
                };
                Ok(EvalFlow::Value(val))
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
                        if let Some(resolved) =
                            self.try_resolve_contextual_build_val(cval.val, cval.ty)?
                        {
                            return Ok(EvalFlow::Value(resolved));
                        }
                        return Ok(EvalFlow::Value(VmVal::term(cval.val)));
                    }
                }
                let term = self
                    .pool()
                    .intern_term(tid, &TermKey::ValFunction { decl, args: &[] });
                Ok(EvalFlow::Value(VmVal::term(term)))
            }
            ExprView::TypeValue(tr) | ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) => {
                let resolved = self.resolve_active_type_term(tr.core);
                if let Some(ctx_val) = self.try_resolve_contextual_build_val(resolved, ty)? {
                    return Ok(EvalFlow::Value(ctx_val));
                }
                let resolved =
                    if matches!(self.pool().view(resolved), TermData::AssociatedType { .. })
                        && !self.term_has_symbolic_type_param(resolved)
                    {
                        self.host.normalize_projection(resolved)?
                    } else {
                        resolved
                    };
                Ok(EvalFlow::Value(VmVal::term(resolved)))
            }
            _ => Err(VmError::UnsupportedOp(body.op(expr))),
        }
    }

    #[inline(never)]
    pub(crate) fn eval_tier0_opt_err_eff(
        &mut self,
        body: &Arc<BodyIr>,
        expr: ExprId,
    ) -> VmResult<EvalFlow> {
        let ty = body.ty(expr).core;
        let tid = self.host.tid();
        match body.expr_view(expr) {
            // --- B. Optional, error results & algebraic effects ---
            ExprView::OptionalPresent(inner) => {
                let v = match self.eval_expr_tier0(body, inner)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                Ok(EvalFlow::Value(eval_optional_present_val(
                    &mut self.arena,
                    v,
                    ty,
                )?))
            }
            ExprView::OptionalAbsent => Ok(EvalFlow::Value(eval_optional_absent_val(
                &mut self.arena,
                ty,
            )?)),
            ExprView::ErrorConvert { conversion, value } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let pool = self.host.pool();
                let res = eval_error_convert_val(&mut self.arena, pool, tid, conversion, v, ty)?;
                Ok(EvalFlow::Value(res))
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
                let cond_val = match self.eval_expr_tier0(body, condition)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                match self.arena.read_bool(self.pool(), cond_val) {
                    Some(true) => self.eval_expr_tier0(body, then_branch),
                    Some(false) => {
                        if else_branch.is_none() {
                            Ok(EvalFlow::Value(VmVal::UNIT))
                        } else {
                            self.eval_expr_tier0(body, else_branch)
                        }
                    }
                    None => Err(VmError::TypeMismatch {
                        expected: "bool",
                        detail: format!("if condition was {cond_val}"),
                    }),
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
                if matches!(family.0, 0x4249_4C54 | 0xFFFF_FFFE) {
                    let bname = self.pool().sym_str(SymId(variant)).to_string();
                    let mut arg_vals: SmallVec<[ComptimeVal; 4]> =
                        SmallVec::with_capacity(inputs.len());
                    for a in inputs.iter() {
                        let v = match self.eval_expr_tier0(body, a)? {
                            EvalFlow::Value(v) => self.materialize_val(v)?,
                            flow => return Ok(flow),
                        };
                        arg_vals.push(v);
                    }
                    let res = self.eval_named_builtin_intrinsic_val(&bname, &arg_vals, ty)?;
                    return Ok(EvalFlow::Value(res));
                }
                let is_target_tag =
                    binding.is_some_and(|b| b.sig_kind == body_ir::IntrinsicSigKind::TargetTag);
                if family == DeclId(0x494E_5452) || is_target_tag {
                    let iname = self.pool().sym_str(SymId(variant)).to_string();
                    if is_target_tag {
                        let anchor = self
                            .host
                            .fcu()
                            .and_then(|fcu| fcu.decls.builtin_anchor(family))
                            .or_else(|| {
                                binding.and_then(|b| fcu::BuiltinAttrId::from_code(b.operation_id))
                            });
                        if !anchor.is_some_and(|a| a.is_comptime_intrinsic_family()) {
                            return Err(VmError::PhaseMismatch {
                                op: "intrinsic",
                                detail: "intrinsic has no comptime builtin identity",
                            });
                        }
                    }
                    let mut arg_vals: SmallVec<[ComptimeVal; 4]> =
                        SmallVec::with_capacity(inputs.len());
                    for a in inputs.iter() {
                        let v = match self.eval_expr_tier0(body, a)? {
                            EvalFlow::Value(v) => self.materialize_val(v)?,
                            flow => return Ok(flow),
                        };
                        arg_vals.push(v);
                    }
                    let arg0_ty = inputs.get(0).map(|e| body.ty(e).core).unwrap_or(ty);
                    let res = self.eval_target_intrinsic_val(&iname, &arg_vals, arg0_ty, ty)?;
                    return Ok(EvalFlow::Value(res));
                }
                let op_id = binding.map_or(variant, |b| b.operation_id);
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
    pub(crate) fn eval_tier0_aggregates(
        &mut self,
        body: &Arc<BodyIr>,
        expr: ExprId,
    ) -> VmResult<EvalFlow> {
        let ty = body.ty(expr).core;
        let tid = self.host.tid();
        match body.expr_view(expr) {
            // --- D. Aggregates, field projection, closures & callable instances (Arena-allocated!) ---
            ExprView::Tuple(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for e in items.iter() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => self.materialize_val(v)?,
                        flow => return Ok(flow),
                    };
                    vals.push(v);
                }
                Ok(EvalFlow::Value(self.arena.alloc_tuple(vals)?))
            }
            ExprView::Array(items) | ExprView::TypeList(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for e in items.iter() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => self.materialize_val(v)?,
                        flow => return Ok(flow),
                    };
                    vals.push(v);
                }
                Ok(EvalFlow::Value(self.arena.alloc_list(ty, vals)?))
            }
            ExprView::Record { fields, .. } => {
                let mut vals = Vec::with_capacity(fields.len());
                for e in fields.iter() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => self.materialize_val(v)?,
                        flow => return Ok(flow),
                    };
                    vals.push(v);
                }
                let decl = nominal_decl_of(self.pool(), ty);
                Ok(EvalFlow::Value(self.arena.alloc_struct(ty, decl, vals)?))
            }
            ExprView::AnonRecord(fields) => {
                let names: SmallVec<[SymId; 4]> = match self.pool().view(ty) {
                    TermData::Record(entries) => entries.into_iter().map(|(n, _)| n).collect(),
                    _ => SmallVec::new(),
                };
                let mut vals = Vec::with_capacity(fields.len());
                let mut full_names: SmallVec<[SymId; 4]> = SmallVec::with_capacity(fields.len());
                for (i, e) in fields.iter().enumerate() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => self.materialize_val(v)?,
                        flow => return Ok(flow),
                    };
                    full_names.push(names.get(i).copied().unwrap_or(SymId::EMPTY));
                    vals.push(v);
                }
                Ok(EvalFlow::Value(
                    self.arena.alloc_anon_record(full_names, vals)?,
                ))
            }
            ExprView::Object(entries) => {
                let mut names = Vec::with_capacity(entries.len());
                let mut types = Vec::with_capacity(entries.len());
                let mut vals = Vec::with_capacity(entries.len());
                for entry in entries.iter() {
                    let raw_ty = self.resolve_active_type_term(body.ty(entry.value).core);
                    let v = match self.eval_expr_tier0(body, entry.value)? {
                        EvalFlow::Value(v) => self.materialize_val(v)?,
                        flow => return Ok(flow),
                    };
                    let is_obj_val = matches!(
                        self.arena.get(v),
                        Some(crate::arena::ArenaObj::Object { .. })
                    ) || v
                        .as_term()
                        .is_some_and(|t| matches!(self.pool().view(t), TermData::ValRecord(_)));
                    let ety =
                        if is_obj_val && matches!(self.pool().view(raw_ty), TermData::Record(_)) {
                            TermId::OBJECT
                        } else if raw_ty != TermId::ANY_TYPE {
                            raw_ty
                        } else {
                            self.arena.infer_val_type(self.pool(), tid, v)
                        };
                    names.push(entry.name.get());
                    types.push(ety);
                    vals.push(v);
                }
                Ok(EvalFlow::Value(
                    self.arena.alloc_typed_object(names, types, vals)?,
                ))
            }
            ExprView::VariantUnit { index, .. } => {
                let decl = nominal_decl_of(self.pool(), ty);
                Ok(EvalFlow::Value(self.arena.alloc_enum(
                    ty,
                    decl,
                    index,
                    Vec::new(),
                )?))
            }
            ExprView::Variant { index, fields, .. } => {
                let mut vals = Vec::with_capacity(fields.len());
                for e in fields.iter() {
                    let v = match self.eval_expr_tier0(body, e)? {
                        EvalFlow::Value(v) => self.materialize_val(v)?,
                        flow => return Ok(flow),
                    };
                    vals.push(v);
                }
                let decl = nominal_decl_of(self.pool(), ty);
                self.validate_pattern_enum_variant_fields(decl, index, &vals)?;
                Ok(EvalFlow::Value(
                    self.arena.alloc_enum(ty, decl, index, vals)?,
                ))
            }
            ExprView::Field {
                value,
                declaration,
                index,
            } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                self.record_field_read_provenance(v, index);
                let f = eval_field_read_val(&self.arena, self.pool(), v, index, declaration.get())?;
                Ok(EvalFlow::Value(f))
            }
            ExprView::AnonField { value, index, .. } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let f = eval_field_read_val(&self.arena, self.pool(), v, index, None)?;
                Ok(EvalFlow::Value(f))
            }
            ExprView::NamedField { value, name } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let field_val = self.read_named_field_val_resolved(v, name)?;
                Ok(EvalFlow::Value(field_val))
            }
            ExprView::Closure {
                body: cl_body,
                parameters,
                captures,
            } => {
                let mut cap_vals: SmallVec<[(LocalIdx, Arc<parking_lot::Mutex<TermId>>); 4]> =
                    SmallVec::with_capacity(captures.len());
                for cap in captures.iter() {
                    self.check_capture_not_active_value_ref(body, cap)?;
                    let v = if cap.initializer.is_none() {
                        self.read_local_val(cap.binding)?
                    } else {
                        match self.eval_expr_tier0(body, cap.initializer)? {
                            EvalFlow::Value(v) => v,
                            flow => return Ok(flow),
                        }
                    };
                    let frozen = self.freeze_to_term(v, FreezeMode::StrictClosed)?;
                    // Each closure literal evaluation allocates its own fresh by-value
                    // capture cells (`docs/comptime/index.md` L188): two separate lambdas
                    // capturing the same local never alias each other's storage.
                    let cell = Arc::new(parking_lot::Mutex::new(frozen));
                    cap_vals.push((cap.binding, cell));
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
                let mut resolved_subject = self.resolve_active_type_term(subject.core);
                let i_args: SmallVec<[TermId; 4]> = self
                    .pool()
                    .term_slice(interface_arguments)
                    .into_iter()
                    .map(|t| self.resolve_active_type_term(t))
                    .collect();
                let m_args: SmallVec<[TermId; 4]> = self
                    .pool()
                    .term_slice(method_arguments)
                    .into_iter()
                    .map(|t| self.resolve_active_type_term(t))
                    .collect();
                let mut resolved_method =
                    self.host
                        .resolve_trait_method(interface, member, resolved_subject, &i_args)?;
                // When a positional `T: Type` parameter is constrained by `requires T :- Trait<...>`
                // and invoked via `T.as(Trait<...>).method(...)`, `subject` may arrive as `Type` or
                // `Any`. Recover the concrete type bound to `interface` from active frame capabilities.
                if resolved_method.is_none()
                    && (resolved_subject == TermId::TYPE
                        || resolved_subject == TermId::ANY_TYPE
                        || matches!(
                            self.pool().view(resolved_subject),
                            TermData::Rigid { .. } | TermData::Bound { .. }
                        ))
                {
                    if let Some((cand_subj, cand_decl)) = self
                        .resolve_trait_method_from_active_capabilities(interface, member, &i_args)?
                    {
                        resolved_subject = cand_subj;
                        resolved_method = Some(cand_decl);
                    }
                }
                if let Some((resolved_decl, mut bindings)) = resolved_method {
                    // If `resolve_trait_method` fell back to the trait's default method, keep
                    // `ValMethod` with the resolved concrete `subject` so `call_vm_value` pushes
                    // `trait_self_stack` `(interface, resolved_subject)` while running the default body!
                    if resolved_decl == member
                        && !matches!(self.pool().view(resolved_subject), TermData::Rigid { .. })
                        && resolved_subject != TermId::ANY_TYPE
                    {
                        let term = self.pool().intern_term(
                            tid,
                            &TermKey::ValMethod {
                                interface,
                                member,
                                subject: resolved_subject,
                                interface_args: &bindings,
                                method_args: &m_args,
                            },
                        );
                        Ok(EvalFlow::Value(VmVal::term(term)))
                    } else {
                        bindings.extend_from_slice(&m_args);
                        let term = self.pool().intern_term(
                            tid,
                            &TermKey::ValFunction {
                                decl: resolved_decl,
                                args: &bindings,
                            },
                        );
                        Ok(EvalFlow::Value(VmVal::term(term)))
                    }
                } else {
                    let term = self.pool().intern_term(
                        tid,
                        &TermKey::ValMethod {
                            interface,
                            member,
                            subject: resolved_subject,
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
                interface_arguments,
            } => {
                let resolved_subject = self.resolve_active_type_term(subject.core);
                let i_args: SmallVec<[TermId; 4]> = self
                    .pool()
                    .term_slice(interface_arguments)
                    .into_iter()
                    .map(|t| self.resolve_active_type_term(t))
                    .collect();
                let recipe = self
                    .host
                    .resolve_associated_value(interface, member, resolved_subject, &i_args)?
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
            // --- E. Scalar arithmetic, comparisons, logic & bit vectors (ZERO SemanticPool writes!) ---
            ExprView::IntNeg(inner) => {
                let v = match self.eval_expr_tier0(body, inner)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let target = self.host.target_data();
                let dom = IntDomain::from_type_term(self.host.pool(), ty);
                let res = eval_int_neg_val(
                    &mut self.arena,
                    self.host.pool(),
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    v,
                    dom,
                )?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::IntBinary { op, left, right } => {
                let l = match self.eval_expr_tier0(body, left)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let r = match self.eval_expr_tier0(body, right)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let target = self.host.target_data();
                let mut dom = IntDomain::from_type_term(self.host.pool(), ty);
                if dom == IntDomain::BigInt && op.is_wrapping() {
                    if let Some(d) = self.resolve_active_int_domain() {
                        dom = d;
                    }
                }
                let res = eval_int_binary_val(
                    &mut self.arena,
                    self.host.pool(),
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    op,
                    l,
                    r,
                    dom,
                )?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::FloatNeg(inner) => {
                let v = match self.eval_expr_tier0(body, inner)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let res =
                    eval_float_neg_val(&mut self.arena, self.host.pool(), &mut self.budget, v)?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::FloatBinary { op, left, right } => {
                let l = match self.eval_expr_tier0(body, left)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let r = match self.eval_expr_tier0(body, right)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let res = eval_float_binary_val(
                    &mut self.arena,
                    self.host.pool(),
                    &mut self.budget,
                    op,
                    l,
                    r,
                )?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::ScalarEq(l_e, r_e) => {
                let (l, r) = match self.eval_pair_vals(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let res =
                    eval_scalar_eq_val(&self.arena, self.host.pool(), &mut self.budget, l, r)?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::TemplateEq(l_e, r_e) | ExprView::TypeEqual(l_e, r_e) => {
                let (l, r) = match self.eval_pair_terms(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                Ok(EvalFlow::Value(VmVal::bool(
                    eval_type_equal(l, r) == TermId::VAL_TRUE,
                )))
            }
            ExprView::ScalarLe(l_e, r_e)
            | ExprView::ScalarLt(l_e, r_e)
            | ExprView::ScalarGt(l_e, r_e)
            | ExprView::ScalarGe(l_e, r_e) => {
                let (l, r) = match self.eval_pair_vals(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let cmp_op = match raw_op {
                    RawOp::SCALAR_LE => IntegerOp::LessEqual,
                    RawOp::SCALAR_LT => IntegerOp::Less,
                    RawOp::SCALAR_GT => IntegerOp::Greater,
                    _ => IntegerOp::GreaterEqual,
                };
                let res = eval_scalar_cmp_val(
                    &self.arena,
                    self.host.pool(),
                    &mut self.budget,
                    cmp_op,
                    l,
                    r,
                )?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::BitEq(l_e, r_e) => {
                let (l, r) = match self.eval_pair_vals(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                Ok(EvalFlow::Value(eval_bit_eq_val(
                    &self.arena,
                    self.pool(),
                    l,
                    r,
                )?))
            }
            ExprView::Not(inner) => {
                let v = match self.eval_expr_tier0(body, inner)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                if let Some(b) = self.arena.read_bool(self.pool(), v) {
                    Ok(EvalFlow::Value(VmVal::bool(!b)))
                } else {
                    let bv = try_read_bitvec_val(&self.arena, self.pool(), v).ok_or_else(|| {
                        VmError::TypeMismatch {
                            expected: "bool or BitVec",
                            detail: format!("got {v}"),
                        }
                    })?;
                    let inv = self.budget.with_runtime_budget(|b| bv.not(b))?;
                    Ok(EvalFlow::Value(self.arena.alloc_bitvec(&inv)?))
                }
            }
            ExprView::And(l_e, r_e) => {
                let l = match self.eval_expr_tier0(body, l_e)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                if let Some(lb) = self.arena.read_bool(self.pool(), l) {
                    return if !lb {
                        Ok(EvalFlow::Value(VmVal::FALSE))
                    } else {
                        self.eval_expr_tier0(body, r_e)
                    };
                }
                let r = match self.eval_expr_tier0(body, r_e)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let lbv = try_read_bitvec_val(&self.arena, self.pool(), l).ok_or_else(|| {
                    VmError::TypeMismatch {
                        expected: "bool or BitVec",
                        detail: format!("got {l}"),
                    }
                })?;
                let rbv = try_read_bitvec_val(&self.arena, self.pool(), r).ok_or_else(|| {
                    VmError::TypeMismatch {
                        expected: "bool or BitVec",
                        detail: format!("got {r}"),
                    }
                })?;
                let res = self.budget.with_runtime_budget(|b| lbv.and(&rbv, b))?;
                Ok(EvalFlow::Value(self.arena.alloc_bitvec(&res)?))
            }
            ExprView::Or(l_e, r_e) => {
                let l = match self.eval_expr_tier0(body, l_e)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                if let Some(lb) = self.arena.read_bool(self.pool(), l) {
                    return if lb {
                        Ok(EvalFlow::Value(VmVal::TRUE))
                    } else {
                        self.eval_expr_tier0(body, r_e)
                    };
                }
                let r = match self.eval_expr_tier0(body, r_e)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let lbv = try_read_bitvec_val(&self.arena, self.pool(), l).ok_or_else(|| {
                    VmError::TypeMismatch {
                        expected: "bool or BitVec",
                        detail: format!("got {l}"),
                    }
                })?;
                let rbv = try_read_bitvec_val(&self.arena, self.pool(), r).ok_or_else(|| {
                    VmError::TypeMismatch {
                        expected: "bool or BitVec",
                        detail: format!("got {r}"),
                    }
                })?;
                let res = self.budget.with_runtime_budget(|b| lbv.or(&rbv, b))?;
                Ok(EvalFlow::Value(self.arena.alloc_bitvec(&res)?))
            }
            ExprView::UnaryConv { op, operand } => {
                let v = match self.eval_expr_tier0(body, operand)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                if let Some(conv_val) = self.try_eval_nominal_unary_conv(op, v, ty)? {
                    return Ok(EvalFlow::Value(conv_val));
                }
                let target = self.host.target_data();
                let res = eval_unary_conv_val(
                    &mut self.arena,
                    self.host.pool(),
                    tid,
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    op,
                    v,
                    ty,
                )?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::BitIndex(v_e, i_e) => {
                let (v, i) = match self.eval_pair_vals(body, v_e, i_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let res = eval_bit_index_val(
                    &mut self.arena,
                    self.host.pool(),
                    &mut self.budget,
                    v,
                    i,
                    ty == TermId::BOOL,
                )?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::BitConcat(l_e, r_e) => {
                let (l, r) = match self.eval_pair_vals(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let res =
                    eval_bit_concat_val(&mut self.arena, self.host.pool(), &mut self.budget, l, r)?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::BitSlice { value, start, end } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let res = eval_bit_slice_val(
                    &mut self.arena,
                    self.host.pool(),
                    &mut self.budget,
                    v,
                    start,
                    end,
                )?;
                Ok(EvalFlow::Value(res))
            }
            ExprView::BitWindow { value, start, end } => {
                let v = match self.eval_expr_tier0(body, value)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let s = match self.eval_expr_tier0(body, start)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let e = match self.eval_expr_tier0(body, end)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let res = eval_bit_window_val(
                    &mut self.arena,
                    self.host.pool(),
                    &mut self.budget,
                    v,
                    s,
                    e,
                    ty,
                )?;
                Ok(EvalFlow::Value(res))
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
                let mut offsets = SmallVec::<[usize; 2]>::new();
                for id in selections.clone().operands() {
                    let val = match self.eval_expr_tier0(body, id)? {
                        EvalFlow::Value(v) => self.materialize_val(v)?,
                        flow => return Ok(flow),
                    };
                    offsets.push(crate::val_ops::read_usize_val(
                        &self.arena,
                        self.pool(),
                        val,
                    )?);
                }
                let segs: SmallVec<[FieldPathSeg; 8]> =
                    place.fields().map(FieldPathSeg::from_place_field).collect();
                let cur = self.read_place_term(place.root, &segs)?;
                let total_start = crate::val_ops::checked_bit_update_offset(
                    self.pool(),
                    cur,
                    rhs,
                    selections,
                    &offsets,
                )?;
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
    pub(crate) fn eval_tier0_types(
        &mut self,
        body: &Arc<BodyIr>,
        expr: ExprId,
    ) -> VmResult<EvalFlow> {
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
                order,
                ..
            } => {
                for prep in preparations.iter() {
                    match self.eval_expr_tier0(body, prep.expression)? {
                        EvalFlow::Value(_) => {}
                        flow => return Ok(flow),
                    }
                }
                if order.is_some_and(|o| o.len() != arguments.len()) {
                    return Err(VmError::InvalidControlFlow(
                        "invalid nominal input schedule",
                    ));
                }
                let mut inputs = SmallVec::<[fcu::NominalInput; 4]>::with_capacity(arguments.len());
                for (idx, arg) in arguments.iter().enumerate() {
                    let (value, domain) = match arg {
                        NfArgView::Value(e) => {
                            let v = match self.eval_expr_tier0(body, e)? {
                                EvalFlow::Value(v) => v,
                                flow => return Ok(flow),
                            };
                            let domain = self.resolve_active_type_term(body.ty(e).core);
                            (
                                self.freeze_to_term(v, FreezeMode::MaterializeClosed)?,
                                domain,
                            )
                        }
                        _ => (self.eval_nf_arg(body, arg)?, TermId::ANY_TYPE),
                    };
                    let slot = order.map_or(idx as u32, |o| o[idx]);
                    inputs.push(fcu::NominalInput {
                        slot,
                        value,
                        domain,
                    });
                }
                let ty = self.host.form_nominal_type(declaration, &inputs)?;
                Ok(EvalFlow::Value(VmVal::term(ty)))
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
                Ok(EvalFlow::Value(VmVal::term(
                    self.eval_normal_form_with_role(head, &canon_args),
                )))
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
                        let val = self.eval_apply_normal_form_fn(decl, &args)?;
                        Ok(EvalFlow::Value(val))
                    }
                    _ => Ok(EvalFlow::Value(VmVal::term(callee_v))),
                }
            }
            _ => Err(VmError::UnsupportedOp(body.op(expr))),
        }
    }

    /// Evaluate `ApplyNormalForm` (`callee<args...>`) uniformly across Tier 0 and Tier 1:
    /// - Normal-form heads (`Tuple<...>`, `Array<T, N>`, nominal/NF type constructors) produce
    ///   a canonical `NormalForm` type term.
    /// - Generic `comptime fn`s that still take ordinary positional parameters (`foo<K>(a, b)`)
    ///   instantiate their clause arguments into `ValFunction { decl, args }` rather than
    ///   prematurely invoking `decl` with `[K]` as its ordinary parameters.
    /// - Zero-ordinary-parameter `comptime fn`s invoked via `<...>` execute immediately.
    pub(crate) fn eval_apply_normal_form_fn(
        &mut self,
        decl: DeclId,
        raw_args: &[TermId],
    ) -> VmResult<VmVal> {
        let tid = self.host.tid();
        let is_nf = self
            .host
            .ensure_decl_meta(decl)
            .map(|m| m.kind == fcu::DeclKind::NormalFormHead)
            .unwrap_or(false)
            || self.effective_nf_role(decl).is_some();
        if is_nf {
            let final_args = self.canonicalize_variadic_nf_args(decl, raw_args);
            return Ok(VmVal::term(
                self.eval_normal_form_with_role(decl, &final_args),
            ));
        }
        let has_ordinary_params = self.host.ensure_decl_sig(decl).is_ok_and(|sig| {
            let mut cur = sig.sig;
            loop {
                match self.pool().view(cur) {
                    TermData::ComptimeFunction(i)
                    | TermData::PureFunction(i)
                    | TermData::UnsafeFunction(i)
                    | TermData::AbiFunction { inner: i, .. }
                    | TermData::NormalFormFunction { inner: i, .. } => cur = i,
                    TermData::Function { params, .. } => break !params.is_empty(),
                    _ => break false,
                }
            }
        });
        if has_ordinary_params {
            let resolved: SmallVec<[TermId; 8]> = raw_args
                .iter()
                .map(|&t| self.resolve_active_type_term(t))
                .collect();
            let inst = self.pool().intern_term(
                tid,
                &TermKey::ValFunction {
                    decl,
                    args: &resolved,
                },
            );
            return Ok(VmVal::term(inst));
        }
        let vm_args: SmallVec<[VmVal; 8]> = raw_args.iter().copied().map(VmVal::term).collect();
        self.call_decl_val(decl, &vm_args)
    }

    pub(crate) fn effective_nf_role(
        &mut self,
        head: DeclId,
    ) -> Option<semantic_pool::NormalFormRole> {
        if let Some(role) = self.host.normal_form_role(head) {
            return Some(role);
        }
        let fcu = self.host.fcu()?;
        if fcu.protocols.tuple_nf_decl == Some(head) {
            Some(semantic_pool::NormalFormRole::Tuple)
        } else if fcu.protocols.list_nf_decl == Some(head) {
            Some(semantic_pool::NormalFormRole::List)
        } else if fcu.protocols.array_nf_decl == Some(head) {
            Some(semantic_pool::NormalFormRole::Array)
        } else if fcu.protocols.pointer_nf_decl == Some(head) {
            Some(semantic_pool::NormalFormRole::Pointer)
        } else if fcu.protocols.optional_nf_decl == Some(head) {
            Some(semantic_pool::NormalFormRole::Optional)
        } else if fcu.protocols.error_qualified_nf_decl == Some(head) {
            Some(semantic_pool::NormalFormRole::ErrorQualified)
        } else {
            None
        }
    }

    pub(crate) fn list_of_type_term(&self, tid: semantic_pool::ThreadId) -> TermId {
        self.host
            .fcu()
            .and_then(|f| f.protocols.list_nf_decl)
            .map(|list_decl| {
                self.host.pool().intern_term(
                    tid,
                    &TermKey::NormalForm {
                        head: list_decl,
                        sort: semantic_pool::Sort::Type,
                        args: &[TermId::TYPE],
                    },
                )
            })
            .unwrap_or(TermId::ANY_TYPE)
    }

    pub(crate) fn eval_normal_form_with_role(
        &mut self,
        head: DeclId,
        canon_args: &[TermId],
    ) -> TermId {
        let tid = self.host.tid();
        match self.effective_nf_role(head) {
            Some(semantic_pool::NormalFormRole::Pointer) if canon_args.len() == 1 => self
                .pool()
                .intern_term(tid, &TermKey::Pointer(canon_args[0])),
            Some(semantic_pool::NormalFormRole::Optional) if canon_args.len() == 1 => self
                .pool()
                .intern_term(tid, &TermKey::Optional(canon_args[0])),
            Some(semantic_pool::NormalFormRole::ErrorQualified) if canon_args.len() == 2 => {
                let mut errs: SmallVec<[TermId; 8]> = SmallVec::new();
                fn collect_errs(
                    pool: &SemanticPool,
                    term: TermId,
                    out: &mut SmallVec<[TermId; 8]>,
                    depth: u32,
                ) {
                    if depth > 16 || term == TermId::VOID || term == TermId::TY_EMPTY_TUPLE {
                        return;
                    }
                    match pool.view(term) {
                        TermData::ValListConcat { parts, .. } => {
                            for p in parts {
                                collect_errs(pool, p, out, depth + 1);
                            }
                        }
                        TermData::ValNominal {
                            variant: None,
                            fields,
                            ..
                        } => {
                            for f in fields {
                                collect_errs(pool, f, out, depth + 1);
                            }
                        }
                        TermData::ValTuple(elems) | TermData::Tuple(elems) => {
                            for e in elems {
                                collect_errs(pool, e, out, depth + 1);
                            }
                        }
                        _ => out.push(term),
                    }
                }
                collect_errs(self.pool(), canon_args[0], &mut errs, 0);
                self.pool().intern_term(
                    tid,
                    &TermKey::ErrorResult {
                        errors: &errs,
                        result: canon_args[1],
                    },
                )
            }
            _ => eval_normal_form_type(self.pool(), tid, head, canon_args),
        }
    }

    /// Canonicalize variadic collector arguments of any `NormalFormFunction` (e.g.
    /// `F<.Es = list>` vs `F<A, B, C>`) to the single canonical one-slot-per-formal-parameter
    /// representation where `args[collector_index]` is a flat `ValListConcat { ty, parts }`,
    /// so direct comptime expressions, `typealias`es, and `const` lists intern to the exact
    /// same `TermId`.
    pub(crate) fn canonicalize_variadic_nf_args(
        &mut self,
        head: DeclId,
        args: &[TermId],
    ) -> SmallVec<[TermId; 8]> {
        let mut collector_idx: Option<usize> = None;
        let mut collector_domain: TermId = TermId::ANY_TYPE;
        let mut formal_param_count: Option<usize> = None;
        if let Ok(sig) = self.host.ensure_decl_sig(head) {
            let mut cur = sig.sig;
            let mut fn_inner: Option<TermId> = None;
            loop {
                match self.pool().view(cur) {
                    TermData::PureFunction(i)
                    | TermData::UnsafeFunction(i)
                    | TermData::ComptimeFunction(i)
                    | TermData::AbiFunction { inner: i, .. } => cur = i,
                    TermData::NormalFormFunction {
                        inner,
                        collector_index,
                    } => {
                        collector_idx = collector_index.map(|c| c as usize);
                        fn_inner = Some(inner);
                        break;
                    }
                    _ => break,
                }
            }
            if let Some(ci) = collector_idx {
                if let Some(fi) = fn_inner {
                    if let TermData::Function { params, .. } = self.pool().view(fi) {
                        if !params.is_empty() {
                            formal_param_count = Some(params.len());
                            if let Some(p) = params.get(ci) {
                                collector_domain = p.ty;
                            }
                        }
                    }
                }
                if collector_domain == TermId::ANY_TYPE || formal_param_count.is_none() {
                    let tp_words = self.pool().extra_slice(sig.type_params);
                    let tp_count = tp_words.len() / 4;
                    if tp_count > 0 {
                        formal_param_count.get_or_insert(tp_count);
                        if ci < tp_count && collector_domain == TermId::ANY_TYPE {
                            collector_domain = TermId(tp_words[ci * 4 + 1]);
                        }
                    }
                }
            }
        }
        let Some(ci) = collector_idx else {
            return SmallVec::from_slice(args);
        };
        let tid = self.host.tid();
        let prefix_len = ci.min(args.len());
        let subst_dom = if collector_domain != TermId::ANY_TYPE && prefix_len > 0 {
            semantic_pool::subst_term(self.pool(), tid, collector_domain, 0, &args[..prefix_len])
        } else {
            collector_domain
        };
        let param_count = formal_param_count.unwrap_or(ci + 1);
        let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(param_count);
        out.extend_from_slice(&args[..prefix_len]);

        let canonicalize_list_slot =
            |pool: &semantic_pool::SemanticPool, slot_val: TermId, dom: TermId| -> TermId {
                match pool.view(slot_val) {
                    TermData::Bound { .. }
                    | TermData::Rigid { .. }
                    | TermData::Hole { .. }
                    | TermData::ComptimeCall { .. }
                    | TermData::AssociatedType { .. }
                    | TermData::FieldType { .. } => slot_val,
                    TermData::ValListConcat { ty, .. } => {
                        let effective_ty = if dom != TermId::ANY_TYPE { dom } else { ty };
                        let mut flat = Vec::new();
                        if crate::reflection::flatten_list_term(pool, slot_val, &mut flat).is_ok() {
                            pool.intern_term(
                                tid,
                                &TermKey::ValListConcat {
                                    ty: effective_ty,
                                    parts: &flat,
                                },
                            )
                        } else {
                            slot_val
                        }
                    }
                    TermData::ValNominal {
                        ty,
                        variant: None,
                        fields,
                    } => {
                        let effective_ty = if dom != TermId::ANY_TYPE { dom } else { ty };
                        let flat: SmallVec<[TermId; 8]> = fields.into_iter().collect();
                        pool.intern_term(
                            tid,
                            &TermKey::ValListConcat {
                                ty: effective_ty,
                                parts: &flat,
                            },
                        )
                    }
                    _ => pool.intern_term(
                        tid,
                        &TermKey::ValListConcat {
                            ty: dom,
                            parts: &[slot_val],
                        },
                    ),
                }
            };

        if args.len() == param_count && ci < args.len() {
            out.push(canonicalize_list_slot(self.pool(), args[ci], subst_dom));
            if ci + 1 < args.len() {
                out.extend_from_slice(&args[ci + 1..]);
            }
        } else if ci <= args.len() && ci + 1 == param_count {
            let tail = &args[ci..];
            let packed = if tail.len() == 1
                && matches!(
                    self.pool().view(tail[0]),
                    TermData::ValListConcat { .. } | TermData::ValNominal { variant: None, .. }
                ) {
                canonicalize_list_slot(self.pool(), tail[0], subst_dom)
            } else {
                self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: subst_dom,
                        parts: tail,
                    },
                )
            };
            out.push(packed);
        } else {
            return SmallVec::from_slice(args);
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
                let (l, i) = match self.eval_pair_vals(body, l_e, i_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                Ok(EvalFlow::Value(eval_type_list_index_val(
                    &self.arena,
                    self.pool(),
                    l,
                    i,
                )?))
            }
            ExprView::ListConcat(l_e, r_e) => {
                let (l, r) = match self.eval_pair_vals(body, l_e, r_e)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let pool = self.host.pool();
                Ok(EvalFlow::Value(eval_list_concat_val(
                    &mut self.arena,
                    pool,
                    l,
                    r,
                    ty,
                )?))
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
            ExprView::ComptimeFieldEntry { value, field, ty } => {
                let (v, f) = match self.eval_pair_terms(body, value, field)? {
                    Ok(p) => p,
                    Err(flow) => return Ok(flow),
                };
                let domain = match self.eval_expr_tier0(body, ty)? {
                    EvalFlow::Value(t) => self.freeze_to_term(t, FreezeMode::MaterializeClosed)?,
                    flow => return Ok(flow),
                };
                let entry = self.comptime_field_entry(v, f, domain)?;
                Ok(EvalFlow::Value(VmVal::term(entry)))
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
    pub(crate) fn eval_tier0_spec_cmtt(
        &mut self,
        body: &Arc<BodyIr>,
        expr: ExprId,
    ) -> VmResult<EvalFlow> {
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
            | ExprView::MemSeparated(..)
            | ExprView::MemSubView(..) => Ok(EvalFlow::Value(VmVal::UNIT)),
            ExprView::QuoteExpr { fragment, .. } => {
                let mut frag = body
                    .quote_fragments
                    .get(fragment.index())
                    .cloned()
                    .ok_or_else(|| {
                        VmError::CmttError(format!("invalid quote fragment index {}", fragment.0))
                    })?;
                self.materialize_captured_comptime_locals(&mut frag)?;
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

    /// Bake live captured comptime locals and nested code splices from the active VM frame into a
    /// quoted `BodyFragment` so cross-stage values (`let name = implicit_caller(caller); '( name )`,
    /// loop-chained `'(if ... { tgt } else { ~<previous> })`, etc.) remain closed and
    /// self-contained when spliced at the call site.
    fn materialize_captured_comptime_locals(
        &mut self,
        frag: &mut body_ir::BodyFragment,
    ) -> VmResult<()> {
        let Some(frame) = self.frames.last() else {
            return Ok(());
        };
        if frag.capture_outer_locals.is_empty() {
            return Ok(());
        }
        let frame_locals = frame.locals.clone();

        let mut defined: rustc_hash::FxHashSet<u32> = rustc_hash::FxHashSet::default();
        for p in frag.ports.iter() {
            defined.insert(p.fragment_local.0);
        }
        for c in frag.context.iter() {
            defined.insert(c.local.0);
        }
        for raw_pat in 0..frag.ir.patterns.len() {
            let pid = body_ir::PatId(raw_pat as u32);
            match frag.ir.pat_view(pid) {
                body_ir::PatView::Binding { local, .. }
                | body_ir::PatView::Observe { local, .. } => {
                    defined.insert(local.0);
                }
                _ => {}
            }
        }
        let mut used: SmallVec<[LocalIdx; 8]> = SmallVec::new();
        let mut nested_splice_sites: SmallVec<
            [(ExprId, ExprId, LocalIdx, Vec<(SymId, LocalIdx)>); 4],
        > = SmallVec::new();
        for raw in 0..frag.ir.ops.len() {
            let eid = ExprId(raw as u32);
            match frag.ir.expr_view(eid) {
                ExprView::Let { binding, .. } => {
                    defined.insert(binding.0);
                }
                ExprView::Closure { parameters, .. } => {
                    for p in parameters.iter() {
                        defined.insert(p.0);
                    }
                }
                ExprView::SpliceExpr { code, ports } => {
                    if let ExprView::Local(code_loc) = frag.ir.expr_view(code) {
                        let explicit_ports: Vec<(SymId, LocalIdx)> =
                            ports.iter().map(|pb| (pb.port, pb.local)).collect();
                        nested_splice_sites.push((eid, code, code_loc, explicit_ports));
                    }
                }
                ExprView::Local(loc) => {
                    if !used.contains(&loc) {
                        used.push(loc);
                    }
                }
                _ => {}
            }
        }

        // Resolve captured fragment locals strictly via the exact `(fragment_local -> outer_local)`
        // mapping recorded at quote elaboration time (zero `(name, ty)` subsequence guessing).
        let resolve_outer_val =
            |vm: &mut Self, frag_loc: LocalIdx| -> VmResult<Option<ComptimeVal>> {
                let Some(outer_loc) = frag
                    .capture_outer_locals
                    .iter()
                    .find(|cap| cap.fragment_local == frag_loc)
                    .map(|cap| cap.outer_local)
                else {
                    return Ok(None);
                };
                let Some(&binding) = frame_locals.get(outer_loc.index()) else {
                    return Ok(None);
                };
                let raw_val = match binding {
                    LocalBinding::Val(v) => v,
                    LocalBinding::Cell(c) => vm.slots.read_cell_val(c, outer_loc)?,
                };
                if raw_val.is_uninit() {
                    return Ok(None);
                }
                let val = vm.materialize_val(raw_val)?;
                if val.is_uninit() {
                    return Ok(None);
                }
                Ok(Some(val))
            };

        let mut resolved_nested: Vec<(
            ExprId,
            ExprId,
            Arc<body_ir::BodyFragment>,
            Vec<(SymId, LocalIdx)>,
        )> = Vec::new();
        for (splice_eid, code_eid, code_loc, explicit_ports) in nested_splice_sites {
            if defined.contains(&code_loc.0) {
                continue;
            }
            let Some(val) = resolve_outer_val(self, code_loc)? else {
                continue;
            };
            let Some(handle) = val.as_code() else {
                continue;
            };
            let inner_frag = Arc::clone(self.code_store.get_expr(handle)?);
            let mut inner_ports = explicit_ports;
            for ip in inner_frag.ports.iter() {
                if !inner_ports.iter().any(|&(s, _)| s == ip.name) {
                    if let Some(op) = frag.ports.iter().find(|p| p.name == ip.name) {
                        inner_ports.push((ip.name, op.fragment_local));
                    }
                }
            }
            resolved_nested.push((splice_eid, code_eid, inner_frag, inner_ports));
        }

        let mut captured: SmallVec<[(LocalIdx, TermId, TypeRef); 8]> = SmallVec::new();
        for loc in used {
            if defined.contains(&loc.0) {
                continue;
            }
            let Some(val) = resolve_outer_val(self, loc)? else {
                continue;
            };
            if val.as_code().is_some() {
                continue;
            }
            let Ok(term) = self.freeze_to_term(val, FreezeMode::MaterializeClosed) else {
                continue;
            };
            let cap_ty = frag
                .ir
                .locals
                .get(loc.index())
                .map(|m| m.ty)
                .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
            captured.push((loc, term, cap_ty));
        }
        if captured.is_empty() && resolved_nested.is_empty() {
            return Ok(());
        }
        let span = frag.ir.header.body_span;
        let mut builder = body_ir::BodyIrBuilder::new(
            frag.ir.header.owner,
            frag.ir.header.decl,
            FunctionPhase::Runtime,
            frag.ir
                .header
                .safety()
                .unwrap_or(body_ir::SafetyLevel::Safe),
            frag.ir
                .header
                .boundary()
                .unwrap_or(body_ir::ContractBoundary::Private),
            span,
        );
        let tid = self.host.tid();
        if resolved_nested.is_empty()
            && let ExprView::Local(root_loc) = frag.ir.expr_view(frag.ir.root)
            && let Some(&(_, term, _)) = captured.iter().find(|&&(l, _, _)| l == root_loc)
        {
            let e = emit_term_into_builder(&mut builder, self.pool(), term, frag.result_ty, span);
            frag.ir = builder.finish(e);
            frag.ports = Box::new([]);
            frag.context = Box::new([]);
            frag.capture_outer_locals = Box::new([]);
            return Ok(());
        }

        // Preserve original fragment context/port locals first so `frag.ports` and `frag.context`
        // keep stable, valid `LocalIdx`s after materialization!
        let mut port_args: SmallVec<[(SymId, LocalIdx); 8]> = SmallVec::new();
        let mut new_ctx_entries: Vec<body_ir::FragmentContextEntry> =
            Vec::with_capacity(frag.context.len());
        let mut new_port_entries: Vec<body_ir::FragmentPortEntry> =
            Vec::with_capacity(frag.ports.len());
        let mut old_to_new_port: rustc_hash::FxHashMap<LocalIdx, LocalIdx> =
            rustc_hash::FxHashMap::default();
        for p in frag.ports.iter() {
            let new_loc = if let Some(&existing) = old_to_new_port.get(&p.fragment_local) {
                existing
            } else {
                let meta = frag
                    .ir
                    .locals
                    .get(p.fragment_local.index())
                    .copied()
                    .unwrap_or_else(|| {
                        body_ir::LocalMeta::new(
                            TypeRef::from_closed(TermId::ANY_TYPE),
                            fcu::OptSymId::some(p.name),
                            body_ir::LocalFlags::empty(),
                            0,
                        )
                    });
                let nl = builder.push_local(meta);
                old_to_new_port.insert(p.fragment_local, nl);
                nl
            };
            port_args.push((p.name, new_loc));
            new_port_entries.push(body_ir::FragmentPortEntry {
                name: p.name,
                fragment_local: new_loc,
                default_caller_local: p.default_caller_local,
            });
        }
        for c in frag.context.iter() {
            let new_loc = old_to_new_port.get(&c.local).copied().unwrap_or_else(|| {
                let meta = frag
                    .ir
                    .locals
                    .get(c.local.index())
                    .copied()
                    .unwrap_or_else(|| {
                        body_ir::LocalMeta::new(
                            c.ty,
                            fcu::OptSymId::NONE,
                            body_ir::LocalFlags::empty(),
                            0,
                        )
                    });
                builder.push_local(meta)
            });
            new_ctx_entries.push(body_ir::FragmentContextEntry {
                local: new_loc,
                ty: c.ty,
            });
        }

        let mut preamble: SmallVec<[ExprId; 8]> = SmallVec::new();
        let mut extra_ports: Vec<body_ir::FragmentPortEntry> = frag.ports.to_vec();
        for (i, &(cap_loc, term, cap_ty)) in captured.iter().enumerate() {
            let sym = self
                .pool()
                .intern_sym(tid, &format!("__cmtt_cap_{}_{}", cap_loc.0, i));
            let fresh_loc = builder.push_local(body_ir::LocalMeta::new(
                cap_ty,
                fcu::OptSymId::some(sym),
                body_ir::LocalFlags::empty(),
                0,
            ));
            let val_e = emit_term_into_builder(&mut builder, self.pool(), term, cap_ty, span);
            let let_e =
                builder.emit_let(fresh_loc, val_e, TypeRef::from_closed(TermId::VOID), span);
            preamble.push(let_e);
            extra_ports.push(body_ir::FragmentPortEntry {
                name: sym,
                fragment_local: cap_loc,
                default_caller_local: LocalIdx::NONE,
            });
            port_args.push((sym, fresh_loc));
        }
        let tmp_frag = body_ir::BodyFragment {
            result_ty: frag.result_ty,
            context: frag.context.clone(),
            ports: extra_ports.into_boxed_slice(),
            capture_outer_locals: Box::new([]),
            ir: frag.ir.clone(),
        };
        let nested_refs: Vec<(
            ExprId,
            ExprId,
            &body_ir::BodyFragment,
            Vec<(SymId, LocalIdx)>,
        )> = resolved_nested
            .iter()
            .map(|(se, ce, f, ps)| (*se, *ce, f.as_ref(), ps.clone()))
            .collect();
        let spliced_root =
            builder.splice_fragment_with_nested_splices(&tmp_frag, &port_args, &nested_refs, span);
        let final_root = if preamble.is_empty() {
            spliced_root
        } else {
            builder.emit_block(&preamble, spliced_root, frag.result_ty, span)
        };
        frag.context = new_ctx_entries.into_boxed_slice();
        frag.ports = new_port_entries.into_boxed_slice();
        frag.capture_outer_locals = Box::new([]);
        frag.ir = builder.finish(final_root);
        Ok(())
    }

    // ========================================================================
    // Shared Helper Kernels (Used by Both Tier 0 and Tier 1)
    // ========================================================================

    fn eval_pair_vals(
        &mut self,
        body: &Arc<BodyIr>,
        left: ExprId,
        right: ExprId,
    ) -> VmResult<Result<(ComptimeVal, ComptimeVal), EvalFlow>> {
        let l = match self.eval_expr_tier0(body, left)? {
            EvalFlow::Value(v) => self.materialize_val(v)?,
            flow => return Ok(Err(flow)),
        };
        let r = match self.eval_expr_tier0(body, right)? {
            EvalFlow::Value(v) => self.materialize_val(v)?,
            flow => return Ok(Err(flow)),
        };
        Ok(Ok((l, r)))
    }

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

    pub(crate) fn eval_expr_as_slot_ref(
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
                        EvalFlow::Value(v) => self.materialize_val(v)?,
                        _ => return Err(VmError::InvalidControlFlow("control flow in ref arg")),
                    };
                    let frame_depth = self.frames.last().expect("active frame").frame_depth;
                    let cell = self.slots.alloc_cell_val(
                        val,
                        body.ty(expr),
                        frame_depth,
                        self.budget.max_slots,
                    )?;
                    return Ok(self.slots.make_root_ref(cell, rebind));
                }
                ExprView::ComptimeValue(_) => {
                    // Frozen constant (`const` or folded immutable binding): allocate a
                    // read-only cell so read-only methods succeed and mutating methods fail!
                    let val = match self.eval_expr_tier0(body, expr)? {
                        EvalFlow::Value(v) => self.materialize_val(v)?,
                        _ => return Err(VmError::InvalidControlFlow("control flow in ref arg")),
                    };
                    let frame_depth = self.frames.last().expect("active frame").frame_depth;
                    let cell = self.slots.alloc_cell_val_with_mutability(
                        val,
                        body.ty(expr),
                        frame_depth,
                        self.budget.max_slots,
                        false,
                    )?;
                    return Ok(self.slots.make_root_ref(cell, false));
                }
                _ => {
                    // Temporary rvalue passed by comptime reference: allocate an ephemeral cell
                    // in the current frame so the callee receives a valid value-reference!
                    let val = match self.eval_expr_tier0(body, expr)? {
                        EvalFlow::Value(v) => self.materialize_val(v)?,
                        _ => return Err(VmError::InvalidControlFlow("control flow in ref arg")),
                    };
                    let frame_depth = self.frames.last().expect("active frame").frame_depth;
                    let cell = self.slots.alloc_cell_val(
                        val,
                        body.ty(expr),
                        frame_depth,
                        self.budget.max_slots,
                    )?;
                    return Ok(self.slots.make_root_ref(cell, rebind));
                }
            }
        }
    }

    /// Enter the declaration with its own ordered clause parameters. Both
    /// direct function values and late trait dispatch use this frame layout.
    fn call_bound_decl(
        &mut self,
        decl: DeclId,
        b_args: SmallVec<[TermId; 4]>,
        args: &[VmVal],
    ) -> VmResult<VmVal> {
        let is_const_builtin = self
            .host
            .ensure_decl_meta(decl)
            .is_ok_and(|m| m.kind == fcu::DeclKind::Const);
        let body_expects_only_ordinary = self
            .host
            .ensure_comptime_body(decl)
            .is_ok_and(|b| args.len() >= b.header.param_count as usize);
        let pushed_ty_args = !b_args.is_empty();
        if pushed_ty_args {
            self.call_type_args.push((decl, b_args.clone()));
        }
        let call_res = if b_args.is_empty() || is_const_builtin || body_expects_only_ordinary {
            self.call_decl_val(decl, args)
        } else {
            let mut combined: SmallVec<[VmVal; 8]> =
                SmallVec::with_capacity(b_args.len() + args.len());
            for t in b_args {
                combined.push(VmVal::term(t));
            }
            combined.extend_from_slice(args);
            self.call_decl_val(decl, &combined)
        };
        if pushed_ty_args {
            self.call_type_args.pop();
        }
        call_res
    }

    pub(crate) fn call_vm_value(&mut self, callee: VmVal, args: &[VmVal]) -> VmResult<VmVal> {
        let callee_term = self.freeze_to_term(callee, FreezeMode::MaterializeClosed)?;
        match self.pool().view(callee_term) {
            TermData::ValFunction {
                decl,
                args: bound_args,
            } => {
                let b_args: SmallVec<[TermId; 4]> = bound_args
                    .into_iter()
                    .map(|t| self.resolve_active_type_term(t))
                    .collect();
                if let Some(&first) = b_args.first()
                    && let TermData::ValSymbol(bsym) = self.pool().view(first)
                    && self.pool().sym_str(bsym) == "build_package_metadata"
                {
                    let captured_sem = b_args.get(1).and_then(|&t| match self.pool().view(t) {
                        TermData::ValInt(bi) => {
                            let lo = bi.limbs.first().copied().unwrap_or(0) as u64;
                            let hi = bi.limbs.get(1).copied().unwrap_or(0) as u64;
                            Some(lo | (hi << 32))
                        }
                        _ => None,
                    });
                    let ret_ty = self
                        .host
                        .ensure_const_val(decl)
                        .map(|c| {
                            let mut sig_cur = c.ty;
                            loop {
                                match self.pool().view(sig_cur) {
                                    TermData::ComptimeFunction(i)
                                    | TermData::PureFunction(i)
                                    | TermData::UnsafeFunction(i)
                                    | TermData::AbiFunction { inner: i, .. }
                                    | TermData::NormalFormFunction { inner: i, .. } => sig_cur = i,
                                    TermData::Function { result, .. } => break result,
                                    _ => break TermId::ANY_TYPE,
                                }
                            }
                        })
                        .unwrap_or(TermId::ANY_TYPE);
                    let mut mat_args: SmallVec<[ComptimeVal; 8]> =
                        SmallVec::with_capacity(args.len());
                    for &a in args {
                        mat_args.push(self.materialize_val(a)?);
                    }
                    return self.eval_build_package_metadata_call(captured_sem, &mat_args, ret_ty);
                }
                self.call_bound_decl(decl, b_args, args)
            }
            TermData::ValMethod {
                interface,
                member,
                subject,
                method_args,
                interface_args,
            } => {
                let i_args: SmallVec<[TermId; 4]> = interface_args
                    .into_iter()
                    .map(|t| self.resolve_active_type_term(t))
                    .collect();
                let mut concrete_subject = self.resolve_active_type_term(subject);
                let mut resolved_opt =
                    self.host
                        .resolve_trait_method(interface, member, concrete_subject, &i_args)?;
                // Inside default trait methods (e.g. `ComptimeOrd.lt`, `PureComptimeIterator.all`),
                // `subject` may still be the trait's abstract `Rigid(Self)`. Recover the concrete
                // receiver type from `args[0]` (reading through `SlotRef` when passed by comptime
                // reference) to dispatch dynamically to the concrete impl method!
                if resolved_opt.is_none() {
                    if let Some(&recv_val) = args.first() {
                        if let Some(dyn_subj) = self.infer_vm_val_type(recv_val) {
                            if dyn_subj != concrete_subject && dyn_subj != TermId::ANY_TYPE {
                                concrete_subject = dyn_subj;
                                resolved_opt = self.host.resolve_trait_method(
                                    interface,
                                    member,
                                    concrete_subject,
                                    &i_args,
                                )?;
                            }
                        }
                    }
                }
                let (resolved, mut bindings) =
                    resolved_opt.ok_or(VmError::UnresolvedDecl(member))?;
                bindings.extend(
                    method_args
                        .into_iter()
                        .map(|t| self.resolve_active_type_term(t)),
                );
                let pushed_trait_self = resolved == member
                    && !matches!(self.pool().view(concrete_subject), TermData::Rigid { .. })
                    && concrete_subject != TermId::ANY_TYPE;
                if pushed_trait_self {
                    self.trait_self_stack.push((interface, concrete_subject));
                }
                let call_res = self.call_bound_decl(resolved, bindings, args);
                if pushed_trait_self {
                    self.trait_self_stack.pop();
                }
                call_res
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
        let materialized = self.materialize_val(val).ok()?;
        let tid = self.host.tid();
        if let Some(obj) = self.arena.get(materialized) {
            return match obj {
                ArenaObj::Struct { ty, .. }
                | ArenaObj::Enum { ty, .. }
                | ArenaObj::List { ty, .. }
                | ArenaObj::Optional { ty, .. }
                | ArenaObj::ErrorResult { ty, .. }
                    if *ty != TermId::ANY_TYPE =>
                {
                    Some(*ty)
                }
                ArenaObj::Str { .. } => Some(TermId::STR),
                ArenaObj::BoxedI64(_) => Some(TermId::I64),
                ArenaObj::BoxedU64(_) => Some(TermId::U64),
                ArenaObj::BoxedIsize(_) => Some(TermId::ISIZE),
                ArenaObj::BoxedUsize(_) => Some(TermId::USIZE),
                ArenaObj::BoxedI128(_) => Some(TermId::I128),
                ArenaObj::BoxedU128(_) => Some(TermId::U128),
                ArenaObj::BoxedF64(_) => Some(TermId::F64),
                ArenaObj::BigInt { .. } => Some(TermId::INTEGER),
                ArenaObj::DecimalFloat(_) => Some(TermId::FLOAT),
                ArenaObj::BitVec { width, .. } => {
                    let w = *width;
                    Some(
                        self.pool()
                            .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(w))),
                    )
                }
                ArenaObj::Tuple { elems } => {
                    let elem_vals: SmallVec<[ComptimeVal; 4]> = elems.iter().copied().collect();
                    let mut elem_tys: SmallVec<[TermId; 4]> =
                        SmallVec::with_capacity(elem_vals.len());
                    for ev in elem_vals {
                        elem_tys.push(self.infer_vm_val_type(ev)?);
                    }
                    Some(self.pool().intern_term(tid, &TermKey::Tuple(&elem_tys)))
                }
                _ => None,
            };
        }
        if let Some((kind, _)) = materialized.as_narrow() {
            return Some(match kind {
                crate::value::NarrowKind::U8 => TermId::U8,
                crate::value::NarrowKind::U16 => TermId::U16,
                crate::value::NarrowKind::U32 => TermId::U32,
                crate::value::NarrowKind::I8 => TermId::I8,
                crate::value::NarrowKind::I16 => TermId::I16,
                crate::value::NarrowKind::I32 => TermId::I32,
                crate::value::NarrowKind::F32 => TermId::F32,
                crate::value::NarrowKind::F16 => TermId::F16,
                crate::value::NarrowKind::Bf16 => TermId::BF16,
            });
        }
        if materialized.as_i64_small().is_some() {
            return Some(TermId::I64);
        }
        if materialized.as_u64_small().is_some() {
            return Some(TermId::U64);
        }
        if materialized.as_usize_small().is_some() {
            return Some(TermId::USIZE);
        }
        if materialized.as_isize_small().is_some() {
            return Some(TermId::ISIZE);
        }
        if materialized.as_f64_bits_inline().is_some() {
            return Some(TermId::F64);
        }
        if materialized.as_bool().is_some() {
            return Some(TermId::BOOL);
        }
        if materialized.as_char().is_some() {
            return Some(TermId::CHAR);
        }
        if materialized.is_unit() {
            return Some(TermId::UNIT);
        }
        let term = materialized.as_term()?;
        match self.pool().view(term) {
            TermData::ValNominal { ty, .. }
            | TermData::ValListConcat { ty, .. }
            | TermData::ValOptional { ty, .. }
            | TermData::ValError { ty, .. }
                if ty != TermId::ANY_TYPE =>
            {
                Some(ty)
            }
            TermData::ValBool(_) => Some(TermId::BOOL),
            TermData::ValChar(_) => Some(TermId::CHAR),
            TermData::ValString(_) => Some(TermId::STR),
            TermData::ValSymbol(_) => Some(TermId::SYMBOL),
            TermData::ValInt(_) => Some(TermId::INTEGER),
            TermData::ValDecimal(_) => Some(TermId::FLOAT),
            TermData::ValBitVec(bv) => Some(
                self.pool()
                    .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(bv.width))),
            ),
            TermData::ValFloat16(_) => Some(TermId::F16),
            TermData::ValBFloat16(_) => Some(TermId::BF16),
            TermData::ValFloat32(_) => Some(TermId::F32),
            TermData::ValFloat64(_) => Some(TermId::F64),
            TermData::ValTuple(elems) => {
                let elem_terms: SmallVec<[TermId; 4]> = elems.into_iter().collect();
                let mut elem_tys: SmallVec<[TermId; 4]> = SmallVec::with_capacity(elem_terms.len());
                for et in elem_terms {
                    elem_tys.push(self.infer_vm_val_type(VmVal::term(et))?);
                }
                Some(self.pool().intern_term(tid, &TermKey::Tuple(&elem_tys)))
            }
            TermData::ValUnit => Some(TermId::VOID),
            _ => None,
        }
    }

    fn invoke_live_closure(&mut self, cl: &LiveClosure, args: &[VmVal]) -> VmResult<VmVal> {
        self.push_frame(&cl.source_body, &[])?;
        for (cap_local, cell) in &cl.captures {
            let cur_term = *cell.lock();
            self.init_local(&cl.source_body, *cap_local, VmVal::term(cur_term))?;
        }
        for (&param_local, &arg_val) in cl.parameters.iter().zip(args.iter()) {
            self.init_local(&cl.source_body, param_local, arg_val)?;
        }
        let res = match self.eval_expr_tier0(&cl.source_body, cl.body_expr)? {
            EvalFlow::Value(v) | EvalFlow::Return(v) => Ok(v),
            EvalFlow::Break(_) => Err(VmError::InvalidControlFlow("break escaped closure")),
            EvalFlow::Continue(_) => Err(VmError::InvalidControlFlow("continue escaped closure")),
        };
        // Persist any mutations made to captured variables back to the shared capture cells!
        for (cap_local, cell) in &cl.captures {
            if let Ok(updated_val) = self.read_local_val(*cap_local) {
                if let Ok(updated_term) =
                    self.freeze_to_term(updated_val, FreezeMode::MaterializeClosed)
                {
                    *cell.lock() = updated_term;
                }
            }
        }
        self.pop_frame();
        res
    }

    pub(crate) fn invoke_effect_handler(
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

    /// Layout calls and dedicated BodyIr layout nodes use the same semantic
    /// world in both interpreters. This also records target sensitivity and
    /// charges the recursive walk against the caller's budget.
    pub(crate) fn eval_layout_intrinsic(&mut self, op_id: u32, args: &[TermId]) -> VmResult<VmVal> {
        use body_ir::TypeLayoutQuery;
        let (query, operand) = match (op_id, args) {
            (comptime_intrinsic::TYPE_SIZE_OF, &[ty]) => (TypeLayoutQuery::SizeOf, ty),
            (comptime_intrinsic::TYPE_ALIGN_OF, &[ty]) => (TypeLayoutQuery::AlignOf, ty),
            (comptime_intrinsic::TYPE_STRIDE_OF, &[ty]) => (TypeLayoutQuery::StrideOf, ty),
            (comptime_intrinsic::TYPE_BIT_WIDTH_OF, &[ty]) => (TypeLayoutQuery::BitWidthOf, ty),
            (comptime_intrinsic::TYPE_FIELD_OFFSET_OF, &[_, _]) => (
                TypeLayoutQuery::FieldOffset,
                self.pool()
                    .intern_term(self.host.tid(), &TermKey::ValTuple(args)),
            ),
            (comptime_intrinsic::TYPE_HAS_NICHE, &[ty]) => (TypeLayoutQuery::HasNiche, ty),
            (comptime_intrinsic::TYPE_NEEDS_DROP, &[ty]) => (TypeLayoutQuery::NeedsDrop, ty),
            _ => {
                return Err(VmError::InvalidOperation(
                    "invalid Type layout query arguments".into(),
                ));
            }
        };
        eval_type_layout(
            self.host,
            self.staged_synth,
            &mut self.budget,
            &mut self.target_sensitive,
            query,
            operand,
        )
        .map(VmVal::term)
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
                let (Some(list_expr), Some(elem_expr)) = (inputs.get(0), inputs.get(1)) else {
                    return Err(VmError::InvalidOperation(
                        "list_push expects (list_ref, elem)".into(),
                    ));
                };
                if inputs.len() != 2 {
                    return Err(VmError::InvalidOperation(
                        "list_push expects (list_ref, elem)".into(),
                    ));
                }
                let list_ref = self.eval_expr_as_slot_ref(body, list_expr, false)?;
                let elem = match self.eval_expr_tier0(body, elem_expr)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let pool = self.host.pool();
                self.slots
                    .list_push_ref_val(&mut self.arena, pool, list_ref, elem)?;
                Ok(EvalFlow::Value(VmVal::UNIT))
            }
            comptime_intrinsic::LIST_POP => {
                let Some(list_expr) = inputs.get(0) else {
                    return Err(VmError::InvalidOperation(
                        "list_pop expects (list_ref)".into(),
                    ));
                };
                if inputs.len() != 1 {
                    return Err(VmError::InvalidOperation(
                        "list_pop expects (list_ref)".into(),
                    ));
                }
                let list_ref = self.eval_expr_as_slot_ref(body, list_expr, false)?;
                let pool = self.host.pool();
                let popped = self
                    .slots
                    .list_pop_ref_val(&mut self.arena, pool, list_ref)?;
                let opt = self.arena.alloc_optional(result_ty, popped)?;
                Ok(EvalFlow::Value(opt))
            }
            comptime_intrinsic::LIST_LEN => {
                let Some(list_expr) = inputs.get(0) else {
                    return Err(VmError::InvalidOperation(
                        "list_len expects (list_ref)".into(),
                    ));
                };
                if inputs.len() != 1 {
                    return Err(VmError::InvalidOperation(
                        "list_len expects (list_ref)".into(),
                    ));
                }
                let list_ref = self.eval_expr_as_slot_ref(body, list_expr, false)?;
                let len = self
                    .slots
                    .list_len_ref_val(&self.arena, self.host.pool(), list_ref)?;
                Ok(EvalFlow::Value(self.arena.from_usize(len)?))
            }
            comptime_intrinsic::LIST_SET => {
                let (Some(list_expr), Some(idx_expr), Some(val_expr)) =
                    (inputs.get(0), inputs.get(1), inputs.get(2))
                else {
                    return Err(VmError::InvalidOperation(
                        "list_set expects (list_ref, idx, val)".into(),
                    ));
                };
                if inputs.len() != 3 {
                    return Err(VmError::InvalidOperation(
                        "list_set expects (list_ref, idx, val)".into(),
                    ));
                }
                let list_ref = self.eval_expr_as_slot_ref(body, list_expr, false)?;
                let idx_v = match self.eval_expr_tier0(body, idx_expr)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let idx = read_usize_val(&self.arena, self.pool(), idx_v)? as u32;
                let val = match self.eval_expr_tier0(body, val_expr)? {
                    EvalFlow::Value(v) => self.materialize_val(v)?,
                    flow => return Ok(flow),
                };
                let pool = self.host.pool();
                self.slots.write_ref_val(
                    &mut self.arena,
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
            | comptime_intrinsic::TYPE_BIT_WIDTH_OF
            | comptime_intrinsic::TYPE_FIELD_OFFSET_OF
            | comptime_intrinsic::TYPE_HAS_NICHE
            | comptime_intrinsic::TYPE_NEEDS_DROP => {
                let mut args = SmallVec::<[TermId; 2]>::new();
                for expr in inputs.iter() {
                    let value = match self.eval_expr_tier0(body, expr)? {
                        EvalFlow::Value(v) => v,
                        flow => return Ok(flow),
                    };
                    args.push(self.freeze_to_term(value, FreezeMode::MaterializeClosed)?);
                }
                Ok(EvalFlow::Value(self.eval_layout_intrinsic(op_id, &args)?))
            }
            comptime_intrinsic::TYPE_VARIANT_TAG_OFFSET_OF => {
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
            _ => Err(VmError::InvalidOperation(format!(
                "unknown comptime intrinsic op_id {op_id}"
            ))),
        }
    }

    /// Substitute active generic `call_type_args`, active trait default-method `Self` bindings,
    /// and active positional `comptime` parameters (`owner_decl * 1024 + 512 + local_idx`) into
    /// `Rigid` / `Bound(0, i)` type terms encountered while executing an unspecialized polymorphic
    /// `comptime fn`.
    pub(crate) fn resolve_active_type_term(&self, term: TermId) -> TermId {
        if self.call_type_args.is_empty()
            && self.frames.is_empty()
            && self.trait_self_stack.is_empty()
        {
            return term;
        }
        self.resolve_type_term_with(term, 0)
    }

    fn resolve_type_term_with(&self, term: TermId, depth: u32) -> TermId {
        if depth > 16 {
            return term;
        }
        let tid = self.host.tid();
        match self.pool().view(term) {
            TermData::Rigid { decl: rdecl, .. } => {
                // 1. Default trait method `Self` (`Rigid { decl: trait_decl }`).
                for &(trait_decl, concrete_self) in self.trait_self_stack.iter().rev() {
                    if rdecl == trait_decl {
                        return concrete_self;
                    }
                }
                // 2. Clause type parameters (`fn_decl * 1024 + 1 + idx`).
                for (fn_decl, top) in self.call_type_args.iter().rev() {
                    let base = fn_decl.0.wrapping_mul(1024);
                    if rdecl.0 > base && rdecl.0 - base < 512 {
                        let idx = (rdecl.0 - base - 1) as usize;
                        if let Some(&mapped) = top.get(idx) {
                            return mapped;
                        }
                    }
                }
                // 3. Positional `comptime` parameters (`fn_decl * 1024 + 512 + local_idx`).
                for frame in self.frames.iter().rev() {
                    let base = frame.decl.0.wrapping_mul(1024);
                    let offset = rdecl.0.wrapping_sub(base);
                    if (512..1024).contains(&offset) {
                        let loc_idx = (offset - 512) as usize;
                        if let Some(&binding) = frame.locals.get(loc_idx) {
                            let val = match binding {
                                LocalBinding::Val(v) => v,
                                LocalBinding::Cell(c) => {
                                    self.slots.peek_cell_val(c).unwrap_or(ComptimeVal::UNINIT)
                                }
                            };
                            if !val.is_uninit()
                                && let Some(mapped) = val.as_term()
                            {
                                return mapped;
                            }
                        }
                    }
                }
                term
            }
            TermData::Bound {
                depth: 0, index, ..
            } => {
                if let Some((_, top)) = self.call_type_args.last()
                    && let Some(&mapped) = top.get(index as usize)
                {
                    return mapped;
                }
                // Positional parameters in `DeclSigData::capabilities` occupy `depth = 0`,
                // `index = type_params.len() + k` (non-Runtime params first, then Runtime params).
                if let Some(frame) = self.frames.last()
                    && let Some(mapped) = self.resolve_positional_bound_in_frame(frame, index)
                {
                    return mapped;
                }
                term
            }
            TermData::AssociatedType {
                interface,
                member,
                subject,
                args,
            } => {
                let subject = self.resolve_type_term_with(subject, depth + 1);
                let args: SmallVec<[TermId; 4]> = args
                    .into_iter()
                    .map(|a| self.resolve_type_term_with(a, depth + 1))
                    .collect();
                self.pool().intern_term(
                    tid,
                    &TermKey::AssociatedType {
                        interface,
                        member,
                        subject,
                        args: &args,
                    },
                )
            }
            TermData::Nominal { decl, args } => {
                let mut changed = false;
                let mut new_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
                for a in args {
                    let ra = self.resolve_type_term_with(a, depth + 1);
                    changed |= ra != a;
                    new_args.push(ra);
                }
                if changed {
                    self.pool().intern_term(
                        tid,
                        &TermKey::Nominal {
                            decl,
                            args: &new_args,
                        },
                    )
                } else {
                    term
                }
            }
            TermData::NormalForm { head, args, sort } => {
                let mut changed = false;
                let mut new_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
                for a in args {
                    let ra = self.resolve_type_term_with(a, depth + 1);
                    changed |= ra != a;
                    new_args.push(ra);
                }
                if changed {
                    self.pool().intern_term(
                        tid,
                        &TermKey::NormalForm {
                            head,
                            args: &new_args,
                            sort,
                        },
                    )
                } else {
                    term
                }
            }
            TermData::ValFunction { decl, args } => {
                let mut changed = false;
                let mut new_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
                for a in args {
                    let ra = self.resolve_type_term_with(a, depth + 1);
                    changed |= ra != a;
                    new_args.push(ra);
                }
                if changed {
                    self.pool().intern_term(
                        tid,
                        &TermKey::ValFunction {
                            decl,
                            args: &new_args,
                        },
                    )
                } else {
                    term
                }
            }
            TermData::Optional(inner) => {
                let r = self.resolve_type_term_with(inner, depth + 1);
                if r != inner {
                    self.pool().intern_term(tid, &TermKey::Optional(r))
                } else {
                    term
                }
            }
            TermData::Pointer(inner) => {
                let r = self.resolve_type_term_with(inner, depth + 1);
                if r != inner {
                    self.pool().intern_term(tid, &TermKey::Pointer(r))
                } else {
                    term
                }
            }
            TermData::Tuple(elems) => {
                let mut changed = false;
                let mut new_elems: SmallVec<[TermId; 4]> = SmallVec::with_capacity(elems.len());
                for e in elems {
                    let re = self.resolve_type_term_with(e, depth + 1);
                    changed |= re != e;
                    new_elems.push(re);
                }
                if changed {
                    self.pool().intern_term(tid, &TermKey::Tuple(&new_elems))
                } else {
                    term
                }
            }
            _ => term,
        }
    }

    pub(crate) fn term_has_symbolic_type_param(&self, term: TermId) -> bool {
        match self.pool().view(term) {
            TermData::Rigid { .. }
            | TermData::Bound { .. }
            | TermData::Hole { .. }
            | TermData::DomainMarker(_) => true,
            TermData::AssociatedType { subject, args, .. } => {
                self.term_has_symbolic_type_param(subject)
                    || args
                        .into_iter()
                        .any(|a| self.term_has_symbolic_type_param(a))
            }
            TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => args
                .into_iter()
                .any(|a| self.term_has_symbolic_type_param(a)),
            TermData::Optional(i) | TermData::Pointer(i) => self.term_has_symbolic_type_param(i),
            TermData::Tuple(es) => es.into_iter().any(|e| self.term_has_symbolic_type_param(e)),
            TermData::Record(fs) => fs
                .into_iter()
                .any(|(_, ft)| self.term_has_symbolic_type_param(ft)),
            _ => false,
        }
    }

    /// Recover a concrete machine integer `IntDomain` from active polymorphic type arguments
    /// when a wrapping arithmetic instruction inside a generic `comptime fn` has an unresolved
    /// `Rigid`/`Bound` expression type.
    pub(crate) fn resolve_active_int_domain(&self) -> Option<IntDomain> {
        for (_, frame_tys) in self.call_type_args.iter().rev() {
            for &t in frame_tys {
                let d = IntDomain::from_type_term(self.pool(), t);
                if d != IntDomain::BigInt {
                    return Some(d);
                }
            }
        }
        None
    }

    /// Evaluate a `target.Scalar.*` (or other `TARGET_INTRINSIC_FAMILY_ID`) intrinsic at comptime.
    pub(crate) fn eval_target_intrinsic_val(
        &mut self,
        canonical_name: &str,
        args: &[ComptimeVal],
        arg0_ty: TermId,
        result_ty: TermId,
    ) -> VmResult<ComptimeVal> {
        use semantic_pool::Primitive;
        let op = canonical_name.rsplit('.').next().unwrap_or(canonical_name);

        // Determine the concrete primitive scalar type from arg0_ty, result_ty, or active generic
        // type arguments (e.g. `math.wrapping_add<u8>(a, b)` where `arg0_ty` is `Rigid(T)`).
        let prim = {
            let mut found = match self.pool().view(arg0_ty) {
                TermData::Primitive(p) => Some(p),
                _ => None,
            };
            if found.is_none() {
                found = match self.pool().view(result_ty) {
                    TermData::Primitive(p) => Some(p),
                    _ => None,
                };
            }
            if found.is_none() {
                for (_, frame_tys) in self.call_type_args.iter().rev() {
                    for &t in frame_tys {
                        if let TermData::Primitive(p) = self.pool().view(t) {
                            found = Some(p);
                            break;
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                }
            }
            found
        };

        let ptr_bits = (self.host.target_data().pointer_bytes() as u32) * 8;
        let (bits, is_signed) = match prim {
            Some(Primitive::U8) => (8u32, false),
            Some(Primitive::I8) => (8u32, true),
            Some(Primitive::U16) => (16u32, false),
            Some(Primitive::I16) => (16u32, true),
            Some(Primitive::U32) => (32u32, false),
            Some(Primitive::I32) => (32u32, true),
            Some(Primitive::U64) => (64u32, false),
            Some(Primitive::I64) => (64u32, true),
            Some(Primitive::U128) => (128u32, false),
            Some(Primitive::I128) => (128u32, true),
            Some(Primitive::SizedInt { signed, width }) => (width.into(), signed),
            Some(Primitive::Usize) => (ptr_bits, false),
            Some(Primitive::Isize) => (ptr_bits, true),
            _ => (64u32, false),
        };
        let mask: u128 = if bits >= 128 {
            u128::MAX
        } else {
            (1u128 << bits) - 1
        };
        let wrap_to_prim = |vm: &mut Self, raw: u128| -> VmResult<ComptimeVal> {
            let masked = raw & mask;
            if is_signed {
                let sign_bit = 1u128 << (bits - 1);
                let signed_val = if (masked & sign_bit) != 0 {
                    (masked | (!mask)) as i128
                } else {
                    masked as i128
                };
                vm.arena.from_i128(signed_val)
            } else {
                vm.arena.from_u128(masked)
            }
        };
        let read_i128 = |vm: &mut Self, idx: usize| -> VmResult<i128> {
            let v = *args.get(idx).ok_or_else(|| {
                VmError::InvalidOperation(format!("intrinsic `{canonical_name}` missing arg {idx}"))
            })?;
            let term = vm.freeze_to_term(v, FreezeMode::MaterializeClosed)?;
            match vm.pool().view(term) {
                TermData::ValInt(bi) => {
                    let l0 = bi.limbs.first().copied().unwrap_or(0) as u128;
                    let l1 = bi.limbs.get(1).copied().unwrap_or(0) as u128;
                    let l2 = bi.limbs.get(2).copied().unwrap_or(0) as u128;
                    let l3 = bi.limbs.get(3).copied().unwrap_or(0) as u128;
                    let mag = l0 | (l1 << 32) | (l2 << 64) | (l3 << 96);
                    Ok(if bi.negative {
                        mag.wrapping_neg() as i128
                    } else {
                        mag as i128
                    })
                }
                _ => Err(VmError::InvalidOperation(format!(
                    "intrinsic `{canonical_name}` expects integer argument {idx}"
                ))),
            }
        };
        let read_u128 = |vm: &mut Self, idx: usize| -> VmResult<u128> {
            Ok((read_i128(vm, idx)? as u128) & mask)
        };
        let read_ieee = |vm: &mut Self, idx: usize| {
            let val = *args.get(idx).ok_or_else(|| {
                VmError::InvalidOperation(format!("intrinsic `{canonical_name}` missing arg {idx}"))
            })?;
            crate::val_ops::machine_float_bits(&vm.arena, vm.host.pool(), val)
        };
        let matching_float = |vm: &mut Self, idx: usize, format| {
            let (other, bits) = read_ieee(vm, idx)?;
            if other != format {
                return Err(VmError::InvalidOperation(format!(
                    "intrinsic `{canonical_name}` requires matching floating formats"
                )));
            }
            Ok(bits)
        };
        let read_f64 = |vm: &mut Self, idx: usize| -> VmResult<f64> {
            let v = *args.get(idx).ok_or_else(|| {
                VmError::InvalidOperation(format!("intrinsic `{canonical_name}` missing arg {idx}"))
            })?;
            let term = vm.freeze_to_term(v, FreezeMode::MaterializeClosed)?;
            match vm.pool().view(term) {
                TermData::ValFloat64(b) => Ok(f64::from_bits(b)),
                TermData::ValFloat32(b) => Ok(f32::from_bits(b) as f64),
                TermData::ValFloat16(b) => Ok(crate::ops_kernel::f16_bits_to_f64(b)),
                TermData::ValBFloat16(b) => Ok(crate::ops_kernel::bf16_bits_to_f64(b)),
                TermData::ValInt(bi) => {
                    let l0 = bi.limbs.first().copied().unwrap_or(0) as u64;
                    let l1 = bi.limbs.get(1).copied().unwrap_or(0) as u64;
                    let mag = (l0 | (l1 << 32)) as f64;
                    Ok(if bi.negative { -mag } else { mag })
                }
                _ => Err(VmError::InvalidOperation(format!(
                    "intrinsic `{canonical_name}` expects float argument {idx}"
                ))),
            }
        };
        let make_float = |vm: &mut Self, val: f64| -> VmResult<ComptimeVal> {
            let tid = vm.host.tid();
            match prim {
                Some(Primitive::F16) => Ok(ComptimeVal::from_f16_bits(
                    crate::ops_kernel::f64_to_f16_bits(val),
                )),
                Some(Primitive::Bf16) => Ok(ComptimeVal::from_bf16_bits(
                    crate::ops_kernel::f64_to_bf16_bits(val),
                )),
                Some(Primitive::F32) => {
                    let t = vm
                        .pool()
                        .intern_term(tid, &TermKey::ValFloat32((val as f32).to_bits()));
                    Ok(ComptimeVal::term(t))
                }
                _ => vm.arena.from_f64(val),
            }
        };

        match op {
            "wrapping_add" => {
                let a = read_u128(self, 0)?;
                let b = read_u128(self, 1)?;
                wrap_to_prim(self, a.wrapping_add(b))
            }
            "wrapping_sub" => {
                let a = read_u128(self, 0)?;
                let b = read_u128(self, 1)?;
                wrap_to_prim(self, a.wrapping_sub(b))
            }
            "wrapping_mul" => {
                let a = read_u128(self, 0)?;
                let b = read_u128(self, 1)?;
                wrap_to_prim(self, a.wrapping_mul(b))
            }
            "bit_and" => {
                let a = read_u128(self, 0)?;
                let b = read_u128(self, 1)?;
                wrap_to_prim(self, a & b)
            }
            "bit_or" => {
                let a = read_u128(self, 0)?;
                let b = read_u128(self, 1)?;
                wrap_to_prim(self, a | b)
            }
            "bit_xor" => {
                let a = read_u128(self, 0)?;
                let b = read_u128(self, 1)?;
                wrap_to_prim(self, a ^ b)
            }
            "wrapping_shl" | "shl" => {
                let a = read_u128(self, 0)?;
                let sh = (read_i128(self, 1)? as u32) & (bits - 1);
                wrap_to_prim(self, a.wrapping_shl(sh))
            }
            "wrapping_shr" | "shr" => {
                let sh = (read_i128(self, 1)? as u32) & (bits - 1);
                if is_signed {
                    let a = read_i128(self, 0)?;
                    let shift_hi = 128 - bits;
                    let sext = (a << shift_hi) >> shift_hi;
                    self.arena.from_i128(sext >> sh)
                } else {
                    let a = read_u128(self, 0)?;
                    wrap_to_prim(self, a.wrapping_shr(sh))
                }
            }
            "ctpop" => {
                let a = read_u128(self, 0)?;
                self.arena.from_u128(a.count_ones() as u128)
            }
            "ctlz" => {
                let a = read_u128(self, 0)?;
                let lz = if a == 0 {
                    bits
                } else {
                    a.leading_zeros().saturating_sub(128 - bits)
                };
                self.arena.from_u128(lz as u128)
            }
            "cttz" => {
                let a = read_u128(self, 0)?;
                let tz = if a == 0 { bits } else { a.trailing_zeros() };
                self.arena.from_u128(tz as u128)
            }
            "bitreverse" => {
                let a = read_u128(self, 0)?;
                let rev = a.reverse_bits() >> (128 - bits);
                wrap_to_prim(self, rev)
            }
            "bswap" => {
                let a = read_u128(self, 0)?;
                let swapped = match bits {
                    16 => (a as u16).swap_bytes() as u128,
                    32 => (a as u32).swap_bytes() as u128,
                    64 => (a as u64).swap_bytes() as u128,
                    128 => a.swap_bytes(),
                    _ => a,
                };
                wrap_to_prim(self, swapped)
            }
            "fshl" => {
                let a = read_u128(self, 0)?;
                let b = read_u128(self, 1)?;
                let sh = (read_i128(self, 2)? as u32) % bits;
                let res = if sh == 0 {
                    a
                } else {
                    ((a << sh) | (b >> (bits - sh))) & mask
                };
                wrap_to_prim(self, res)
            }
            "fshr" => {
                let a = read_u128(self, 0)?;
                let b = read_u128(self, 1)?;
                let sh = (read_i128(self, 2)? as u32) % bits;
                let res = if sh == 0 {
                    b
                } else {
                    ((a << (bits - sh)) | (b >> sh)) & mask
                };
                wrap_to_prim(self, res)
            }
            "add_sat" | "sub_sat" => {
                if is_signed {
                    let min_s = if bits >= 128 {
                        i128::MIN
                    } else {
                        -(1i128 << (bits - 1))
                    };
                    let max_s = if bits >= 128 {
                        i128::MAX
                    } else {
                        (1i128 << (bits - 1)) - 1
                    };
                    let a = read_i128(self, 0)?;
                    let b = read_i128(self, 1)?;
                    let r = if op == "add_sat" {
                        a.saturating_add(b)
                    } else {
                        a.saturating_sub(b)
                    };
                    self.arena.from_i128(r.clamp(min_s, max_s))
                } else {
                    let a = read_u128(self, 0)?;
                    let b = read_u128(self, 1)?;
                    let r = if op == "add_sat" {
                        a.saturating_add(b).min(mask)
                    } else {
                        a.saturating_sub(b)
                    };
                    self.arena.from_u128(r)
                }
            }
            "min" | "max" => {
                if is_signed {
                    let a = read_i128(self, 0)?;
                    let b = read_i128(self, 1)?;
                    self.arena
                        .from_i128(if op == "min" { a.min(b) } else { a.max(b) })
                } else {
                    let a = read_u128(self, 0)?;
                    let b = read_u128(self, 1)?;
                    self.arena
                        .from_u128(if op == "min" { a.min(b) } else { a.max(b) })
                }
            }
            "abs" => {
                let a = read_i128(self, 0)?;
                wrap_to_prim(self, a.wrapping_abs() as u128)
            }
            "add_overflow" | "sub_overflow" | "mul_overflow" => {
                let overflow = if is_signed {
                    let min_s = if bits >= 128 {
                        i128::MIN
                    } else {
                        -(1i128 << (bits - 1))
                    };
                    let max_s = if bits >= 128 {
                        i128::MAX
                    } else {
                        (1i128 << (bits - 1)) - 1
                    };
                    let a = read_i128(self, 0)?;
                    let b = read_i128(self, 1)?;
                    let (v, ov128) = match op {
                        "add_overflow" => a.overflowing_add(b),
                        "sub_overflow" => a.overflowing_sub(b),
                        _ => a.overflowing_mul(b),
                    };
                    ov128 || v < min_s || v > max_s
                } else {
                    let a = read_u128(self, 0)?;
                    let b = read_u128(self, 1)?;
                    let (v, ov128) = match op {
                        "add_overflow" => a.overflowing_add(b),
                        "sub_overflow" => a.overflowing_sub(b),
                        _ => a.overflowing_mul(b),
                    };
                    ov128 || v > mask
                };
                Ok(ComptimeVal::bool(overflow))
            }
            "mul_high" => {
                let a = read_u128(self, 0)?;
                let b = read_u128(self, 1)?;
                if bits <= 64 {
                    if is_signed {
                        let shift_hi = 128 - bits;
                        let sa = ((a as i128) << shift_hi) >> shift_hi;
                        let sb = ((b as i128) << shift_hi) >> shift_hi;
                        self.arena.from_i128((sa * sb) >> bits)
                    } else {
                        self.arena.from_u128((a * b) >> bits)
                    }
                } else {
                    // 128x128 -> high 128 bits
                    let a_lo = a & 0xFFFF_FFFF_FFFF_FFFF;
                    let a_hi = a >> 64;
                    let b_lo = b & 0xFFFF_FFFF_FFFF_FFFF;
                    let b_hi = b >> 64;
                    let p0 = a_lo * b_lo;
                    let p1 = a_lo * b_hi;
                    let p2 = a_hi * b_lo;
                    let p3 = a_hi * b_hi;
                    let mid =
                        (p0 >> 64) + (p1 & 0xFFFF_FFFF_FFFF_FFFF) + (p2 & 0xFFFF_FFFF_FFFF_FFFF);
                    let mut hi = p3 + (p1 >> 64) + (p2 >> 64) + (mid >> 64);
                    if is_signed {
                        if (a as i128) < 0 {
                            hi = hi.wrapping_sub(b);
                        }
                        if (b as i128) < 0 {
                            hi = hi.wrapping_sub(a);
                        }
                        self.arena.from_i128(hi as i128)
                    } else {
                        self.arena.from_u128(hi)
                    }
                }
            }
            "sqrt" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.sqrt())
            }
            "fabs" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.abs())
            }
            "floor" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.floor())
            }
            "ceil" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.ceil())
            }
            "trunc" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.trunc())
            }
            "round" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.round())
            }
            "roundeven" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.round_ties_even())
            }
            "sin" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.sin())
            }
            "cos" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.cos())
            }
            "tan" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.tan())
            }
            "asin" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.asin())
            }
            "acos" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.acos())
            }
            "atan" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.atan())
            }
            "atan2" => {
                let y = read_f64(self, 0)?;
                let x = read_f64(self, 1)?;
                make_float(self, y.atan2(x))
            }
            "sinh" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.sinh())
            }
            "cosh" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.cosh())
            }
            "tanh" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.tanh())
            }
            "asinh" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.asinh())
            }
            "acosh" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.acosh())
            }
            "atanh" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.atanh())
            }
            "exp" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.exp())
            }
            "exp2" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.exp2())
            }
            "expm1" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.exp_m1())
            }
            "log" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.ln())
            }
            "log2" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.log2())
            }
            "log10" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.log10())
            }
            "log1p" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.ln_1p())
            }
            "cbrt" => {
                let x = read_f64(self, 0)?;
                make_float(self, x.cbrt())
            }
            "pow" => {
                let a = read_f64(self, 0)?;
                let b = read_f64(self, 1)?;
                make_float(self, a.powf(b))
            }
            "powi" => {
                let a = read_f64(self, 0)?;
                let e = read_i128(self, 1)? as i32;
                make_float(self, a.powi(e))
            }
            "ldexp" | "nextafter" => {
                let (format, x) = read_ieee(self, 0)?;
                let bits = if op == "ldexp" {
                    format.scale_pow2(x, read_i128(self, 1)? as i32)
                } else {
                    format.next_after(x, matching_float(self, 1, format)?)
                };
                crate::val_ops::machine_float_value(&mut self.arena, format, bits)
            }
            "hypot" => {
                let a = read_f64(self, 0)?;
                let b = read_f64(self, 1)?;
                make_float(self, a.hypot(b))
            }
            "fma" => {
                use comptime_runtime::{float16::Float16Format, ieee::IeeeFormat};
                let (format, a) = read_ieee(self, 0)?;
                let b = matching_float(self, 1, format)?;
                let c = matching_float(self, 2, format)?;
                let bits = match format {
                    IeeeFormat::F16 | IeeeFormat::Bf16 => {
                        let half = if format == IeeeFormat::F16 {
                            Float16Format::Binary16
                        } else {
                            Float16Format::BFloat16
                        };
                        u64::from(self.budget.with_runtime_budget(|budget| {
                            half.fused_multiply_add(a as u16, b as u16, c as u16, budget)
                        })?)
                    }
                    IeeeFormat::F32 => {
                        let decode = |x| f32::from_bits(x as u32);
                        u64::from(decode(a).mul_add(decode(b), decode(c)).to_bits())
                    }
                    IeeeFormat::F64 => f64::from_bits(a)
                        .mul_add(f64::from_bits(b), f64::from_bits(c))
                        .to_bits(),
                };
                crate::val_ops::machine_float_value(&mut self.arena, format, bits)
            }
            "copysign" => {
                let a = read_f64(self, 0)?;
                let b = read_f64(self, 1)?;
                make_float(self, a.copysign(b))
            }
            "fdim" => {
                let a = read_f64(self, 0)?;
                let b = read_f64(self, 1)?;
                make_float(
                    self,
                    if a.is_nan() || b.is_nan() {
                        f64::NAN
                    } else if a > b {
                        a - b
                    } else {
                        0.0
                    },
                )
            }
            "minimum" => {
                let a = read_f64(self, 0)?;
                let b = read_f64(self, 1)?;
                let r = if a.is_nan() || b.is_nan() {
                    f64::NAN
                } else if a == 0.0 && b == 0.0 {
                    if a.is_sign_negative() || b.is_sign_negative() {
                        -0.0
                    } else {
                        0.0
                    }
                } else if a < b {
                    a
                } else {
                    b
                };
                make_float(self, r)
            }
            "maximum" => {
                let a = read_f64(self, 0)?;
                let b = read_f64(self, 1)?;
                let r = if a.is_nan() || b.is_nan() {
                    f64::NAN
                } else if a == 0.0 && b == 0.0 {
                    if a.is_sign_positive() || b.is_sign_positive() {
                        0.0
                    } else {
                        -0.0
                    }
                } else if a > b {
                    a
                } else {
                    b
                };
                make_float(self, r)
            }
            "minimumnum" | "maximumnum" => {
                let a = read_f64(self, 0)?;
                let b = read_f64(self, 1)?;
                let value = match (a.is_nan(), b.is_nan()) {
                    (true, true) => f64::NAN,
                    (true, false) => b,
                    (false, true) => a,
                    (false, false) => {
                        // IEEE number extrema order -0 below +0 in either operand order.
                        if a.total_cmp(&b).is_lt() == (op == "minimumnum") {
                            a
                        } else {
                            b
                        }
                    }
                };
                make_float(self, value)
            }
            "isnan" | "isinf" | "isfinite" | "isnormal" | "issubnormal" | "signbit" => {
                use std::num::FpCategory;
                let (format, bits) = read_ieee(self, 0)?;
                let category = format.classify(bits);
                let result = match op {
                    "isnan" => category == FpCategory::Nan,
                    "isinf" => category == FpCategory::Infinite,
                    "isfinite" => !matches!(category, FpCategory::Nan | FpCategory::Infinite),
                    "isnormal" => category == FpCategory::Normal,
                    "issubnormal" => category == FpCategory::Subnormal,
                    "signbit" => bits & format.sign_mask() != 0,
                    _ => unreachable!(),
                };
                Ok(ComptimeVal::bool(result))
            }
            _ => Err(VmError::InvalidOperation(format!(
                "unsupported comptime target intrinsic `{canonical_name}`"
            ))),
        }
    }

    /// Zero-`SemanticPool`-pollution fast path for hot builtin intrinsics (`str_concat`,
    /// `str_slice`, `str_byte_length`, `str_byte`, `str_from_char`, `list_length`, `list_concat`,
    /// `comptime_integer_div_trunc`, `comptime_integer_rem_trunc`), falling back to
    /// `eval_named_builtin_intrinsic` for reflection/synthesis builtins.
    pub(crate) fn eval_named_builtin_intrinsic_val(
        &mut self,
        bname: &str,
        args: &[ComptimeVal],
        result_ty: TermId,
    ) -> VmResult<ComptimeVal> {
        match bname {
            "code_seq" if args.len() >= 2 => {
                let h1 = args[0].as_code().ok_or_else(|| {
                    VmError::CmttError(
                        "`code_seq` first argument must be a CMTT expression code fragment".into(),
                    )
                })?;
                let h2 = args[1].as_code().ok_or_else(|| {
                    VmError::CmttError(
                        "`code_seq` second argument must be a CMTT expression code fragment".into(),
                    )
                })?;
                let f1 = Arc::clone(self.code_store.get_expr(h1)?);
                let f2 = Arc::clone(self.code_store.get_expr(h2)?);
                let composed = crate::cmtt::compose_seq_fragments(&f1, &f2)?;
                validate_runtime_interface(self.host, self.staged_synth, &composed)?;
                let h = self.code_store.insert_expr(Arc::new(composed));
                return Ok(ComptimeVal::code(h));
            }
            "code_branch" if args.len() >= 3 => {
                let hc = args[0].as_code().ok_or_else(|| {
                    VmError::CmttError(
                        "`code_branch` condition must be a CMTT expression code fragment".into(),
                    )
                })?;
                let ht = args[1].as_code().ok_or_else(|| {
                    VmError::CmttError(
                        "`code_branch` then-branch must be a CMTT expression code fragment".into(),
                    )
                })?;
                let he = args[2].as_code().ok_or_else(|| {
                    VmError::CmttError(
                        "`code_branch` else-branch must be a CMTT expression code fragment".into(),
                    )
                })?;
                let fc = Arc::clone(self.code_store.get_expr(hc)?);
                let ft = Arc::clone(self.code_store.get_expr(ht)?);
                let fe = Arc::clone(self.code_store.get_expr(he)?);
                let composed = crate::cmtt::compose_branch_fragments(&fc, &ft, &fe, self.pool())?;
                validate_runtime_interface(self.host, self.staged_synth, &composed)?;
                let h = self.code_store.insert_expr(Arc::new(composed));
                return Ok(ComptimeVal::code(h));
            }
            "code_wrap_expr"
            | "code_bind_port"
            | "code_from_binding"
            | "code_binding_tuple_elem"
            | "code_binding_type"
            | "tuple_pat_prep_bind"
            | "tuple_pat_prep_try_bind"
            | "tuple_pat_prep_test"
            | "pattern_input_constant_as" => {
                return self.eval_tuple_pattern_builtin_val(bname, args);
            }
            "str_concat" if args.len() >= 2 => {
                if let (Some(a), Some(b)) = (
                    self.arena.read_str(self.pool(), args[0]).map(str::to_owned),
                    self.arena.read_str(self.pool(), args[1]).map(str::to_owned),
                ) {
                    return self.arena.alloc_str_concat(&a, &b);
                }
            }
            "str_byte_length" | "comptime_str_byte_length" if !args.is_empty() => {
                if let Some(s) = self.arena.read_str(self.pool(), args[0]) {
                    let len = s.len();
                    return self.arena.from_usize(len);
                }
            }
            "str_byte" | "comptime_str_byte" if args.len() >= 2 => {
                if let Some(s) = self.arena.read_str(self.pool(), args[0]) {
                    let returns_opt = matches!(self.pool().view(result_ty), TermData::Optional(_));
                    if returns_opt {
                        let opt_b = read_usize_val(&self.arena, self.pool(), args[1])
                            .ok()
                            .and_then(|idx| s.as_bytes().get(idx).copied())
                            .map(ComptimeVal::from_u8);
                        return self.arena.alloc_optional(result_ty, opt_b);
                    }
                    let idx = read_usize_val(&self.arena, self.pool(), args[1])?;
                    let b = *s.as_bytes().get(idx).ok_or(VmError::IndexOutOfBounds {
                        index: idx as i128,
                        len: s.len(),
                    })?;
                    return Ok(ComptimeVal::from_u8(b));
                }
            }
            "str_from_char" if !args.is_empty() => {
                if let Some(ch) = crate::val_ops::read_char_val(self.pool(), args[0]) {
                    let mut buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut buf);
                    return self.arena.alloc_str(s);
                }
            }
            "str_slice" | "comptime_str_slice" if args.len() >= 3 => {
                if let Some(s) = self.arena.read_str(self.pool(), args[0]).map(str::to_owned) {
                    let returns_opt = matches!(self.pool().view(result_ty), TermData::Optional(_));
                    if returns_opt {
                        let opt_slice = match (
                            read_usize_val(&self.arena, self.pool(), args[1]),
                            read_usize_val(&self.arena, self.pool(), args[2]),
                        ) {
                            (Ok(start), Ok(end))
                                if start <= end
                                    && end <= s.len()
                                    && s.is_char_boundary(start)
                                    && s.is_char_boundary(end) =>
                            {
                                Some(self.arena.alloc_str(&s[start..end])?)
                            }
                            _ => None,
                        };
                        return self.arena.alloc_optional(result_ty, opt_slice);
                    }
                    let start = read_usize_val(&self.arena, self.pool(), args[1])?;
                    let end = read_usize_val(&self.arena, self.pool(), args[2])?;
                    if start <= end
                        && end <= s.len()
                        && s.is_char_boundary(start)
                        && s.is_char_boundary(end)
                    {
                        return self.arena.alloc_str(&s[start..end]);
                    }
                    return Err(VmError::InvalidOperation(format!(
                        "invalid str_slice range {start}..{end} for len {}",
                        s.len()
                    )));
                }
            }
            "list_length" if !args.is_empty() => {
                if let Some(list_arg) = args.last().copied()
                    && let Some(ArenaObj::List { elems, .. } | ArenaObj::Tuple { elems }) =
                        self.arena.get(list_arg)
                {
                    let len = elems.len();
                    return self.arena.from_usize(len);
                }
            }
            "list_concat" if args.len() >= 2 => {
                let eff_result_ty = if args.len() >= 3 {
                    let raw_elem = self.freeze_to_term(args[0], FreezeMode::MaterializeClosed)?;
                    let elem_ty = self.resolve_active_type_term(raw_elem);
                    let tid = self.host.tid();
                    match self.host.pool().view(result_ty) {
                        TermData::NormalForm { head, sort, .. } => self.host.pool().intern_term(
                            tid,
                            &TermKey::NormalForm {
                                head,
                                args: &[elem_ty],
                                sort,
                            },
                        ),
                        TermData::Nominal { decl, .. } => self.host.pool().intern_term(
                            tid,
                            &TermKey::Nominal {
                                decl,
                                args: &[elem_ty],
                            },
                        ),
                        _ => self.resolve_active_type_term(result_ty),
                    }
                } else {
                    self.resolve_active_type_term(result_ty)
                };
                let pool = self.host.pool();
                let lhs = args[args.len() - 2];
                let rhs = args[args.len() - 1];
                return eval_list_concat_val(&mut self.arena, pool, lhs, rhs, eff_result_ty);
            }
            "comptime_array_from_list" if args.len() >= 3 => {
                let raw_elem = self.freeze_to_term(args[0], FreezeMode::MaterializeClosed)?;
                let elem_ty = self.resolve_active_type_term(raw_elem);
                let expected_len =
                    crate::val_ops::read_usize_val(&self.arena, self.host.pool(), args[1])?;
                let raw_len = self.freeze_to_term(args[1], FreezeMode::MaterializeClosed)?;
                let len_term = self.resolve_active_type_term(raw_len);
                let tid = self.host.tid();
                let eff_result_ty = match self.host.pool().view(result_ty) {
                    TermData::NormalForm { head, sort, .. } => self.host.pool().intern_term(
                        tid,
                        &TermKey::NormalForm {
                            head,
                            args: &[elem_ty, len_term],
                            sort,
                        },
                    ),
                    _ => {
                        if let Some(arr_decl) =
                            self.host.fcu().and_then(|f| f.protocols.array_nf_decl)
                        {
                            self.host.pool().intern_term(
                                tid,
                                &TermKey::NormalForm {
                                    head: arr_decl,
                                    args: &[elem_ty, len_term],
                                    sort: semantic_pool::Sort::Type,
                                },
                            )
                        } else {
                            self.resolve_active_type_term(result_ty)
                        }
                    }
                };
                let list_arg = args[2];
                let elems: Vec<ComptimeVal> = if let Some(obj) = self.arena.get(list_arg) {
                    match obj {
                        ArenaObj::List { elems, .. } | ArenaObj::Tuple { elems } => elems.to_vec(),
                        other => {
                            return Err(VmError::TypeMismatch {
                                expected: "comptime list",
                                detail: format!("`comptime_array_from_list` got arena {other:?}"),
                            });
                        }
                    }
                } else if let Some(term) = list_arg.as_term() {
                    match self.host.pool().view(term) {
                        TermData::ValListConcat { parts, .. } => {
                            parts.into_iter().map(ComptimeVal::term).collect()
                        }
                        TermData::ValTuple(parts) => {
                            parts.into_iter().map(ComptimeVal::term).collect()
                        }
                        TermData::ValNominal { fields, .. } => {
                            fields.into_iter().map(ComptimeVal::term).collect()
                        }
                        _ => {
                            return Err(VmError::TypeMismatch {
                                expected: "comptime list",
                                detail: format!(
                                    "`comptime_array_from_list` called on non-list value: {:?}",
                                    self.host.pool().view(term)
                                ),
                            });
                        }
                    }
                } else {
                    return Err(VmError::TypeMismatch {
                        expected: "comptime list",
                        detail: format!("`comptime_array_from_list` called on {list_arg}"),
                    });
                };
                if elems.len() != expected_len {
                    return Err(VmError::CompileError(format!(
                        "Array.from_comptime_list: list length {} does not match Array length {expected_len}",
                        elems.len()
                    )));
                }
                return self.arena.alloc_list(eff_result_ty, elems);
            }
            "comptime_integer_div_trunc" if args.len() >= 2 => {
                let target = self.host.target_data();
                return eval_int_binary_val(
                    &mut self.arena,
                    self.host.pool(),
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    IntegerOp::DivideTrunc,
                    args[0],
                    args[1],
                    IntDomain::BigInt,
                );
            }
            "comptime_integer_rem_trunc" if args.len() >= 2 => {
                let target = self.host.target_data();
                return eval_int_binary_val(
                    &mut self.arena,
                    self.host.pool(),
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    IntegerOp::RemainderTrunc,
                    args[0],
                    args[1],
                    IntDomain::BigInt,
                );
            }
            "build_package_metadata" => {
                return self.eval_build_package_metadata_call(None, args, result_ty);
            }
            "object_get" | "object_length" | "object_key" => {
                let obj_arg_idx = match bname {
                    "object_length" => args.len().saturating_sub(1),
                    "object_key" => args.len().saturating_sub(2),
                    "object_get" if args.len() >= 3 => 1,
                    "object_get" => 0,
                    _ => 0,
                };
                let prov_opt = args
                    .get(obj_arg_idx)
                    .and_then(|&v| self.find_provenance_on_val(v));
                if let Some(prov) = prov_opt {
                    let prev_suppress = self.suppress_freeze_whole;
                    self.suppress_freeze_whole = true;
                    let mut arg_terms: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len());
                    for &a in args {
                        let frozen = self.freeze_to_term(a, FreezeMode::MaterializeClosed);
                        match frozen {
                            Ok(t) => arg_terms.push(t),
                            Err(e) => {
                                self.suppress_freeze_whole = prev_suppress;
                                return Err(e);
                            }
                        }
                    }
                    self.suppress_freeze_whole = prev_suppress;
                    match bname {
                        "object_get" => {
                            for probe in &mut self.has_key_probes {
                                probe.touched_non_key = true;
                            }
                            let (ty_arg, key_arg) = if arg_terms.len() >= 3 {
                                (Some(arg_terms[0]), Some(arg_terms[2]))
                            } else if arg_terms.len() == 2 {
                                (None, Some(arg_terms[1]))
                            } else {
                                (None, None)
                            };
                            if let Some(kt) = key_arg {
                                let key_str = match self.pool().view(kt) {
                                    TermData::ValSymbol(s) | TermData::ValString(s) => {
                                        Some(self.pool().sym_str(s).to_string())
                                    }
                                    _ => None,
                                };
                                if let Some(ks) = key_str {
                                    self.record_object_get_provenance(&prov, &ks, ty_arg);
                                } else {
                                    self.record_whole_provenance(&prov);
                                }
                            } else {
                                self.record_whole_provenance(&prov);
                            }
                        }
                        "object_length" | "object_key" => {
                            let covered_by_probe = self
                                .has_key_probes
                                .last()
                                .is_some_and(|p| !p.touched_non_key);
                            if !covered_by_probe {
                                self.record_object_keys_provenance(&prov);
                            }
                        }
                        _ => {}
                    }
                    let res = self.eval_named_builtin_intrinsic(bname, &arg_terms, result_ty)?;
                    return Ok(ComptimeVal::term(res));
                }
            }
            _ => {}
        }

        let mut arg_terms: SmallVec<[TermId; 8]> = SmallVec::with_capacity(args.len());
        for &a in args {
            arg_terms.push(self.freeze_to_term(a, FreezeMode::MaterializeClosed)?);
        }
        let res = self.eval_named_builtin_intrinsic(bname, &arg_terms, result_ty)?;
        Ok(ComptimeVal::term(res))
    }

    /// Outlined cold path for checked `meta.patterns.TuplePatternView` session intrinsics
    /// so their local variables do not inflate `eval_named_builtin_intrinsic_val`'s stack frame.
    #[inline(never)]
    fn eval_tuple_pattern_builtin_val(
        &mut self,
        bname: &str,
        args: &[ComptimeVal],
    ) -> VmResult<ComptimeVal> {
        let read_u64 = |vm: &Self, idx: usize| -> VmResult<u64> {
            let v = *args.get(idx).ok_or_else(|| {
                VmError::CmttError(format!("intrinsic `{bname}` missing argument {idx}"))
            })?;
            vm.arena
                .read_i128(vm.pool(), v)
                .and_then(|n| u64::try_from(n).ok())
                .ok_or_else(|| {
                    VmError::CmttError(format!("intrinsic `{bname}` argument {idx} must be u64"))
                })
        };
        let read_u32 = |vm: &Self, idx: usize| -> VmResult<u32> {
            let v = *args.get(idx).ok_or_else(|| {
                VmError::CmttError(format!("intrinsic `{bname}` missing argument {idx}"))
            })?;
            vm.arena
                .read_i128(vm.pool(), v)
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| {
                    VmError::CmttError(format!("intrinsic `{bname}` argument {idx} must be u32"))
                })
        };

        match bname {
            "code_wrap_expr" => {
                let code_v = *args.first().ok_or_else(|| {
                    VmError::CmttError("`code_wrap_expr` missing code argument".into())
                })?;
                let h = code_v.as_code().ok_or_else(|| {
                    VmError::CmttError(
                        "`code_wrap_expr` expects a CMTT expression code fragment".into(),
                    )
                })?;
                let raw_res_core = self.code_store.get_expr(h)?.result_ty.core;
                let norm_core = self.normalize_closed_type_term(raw_res_core)?;
                let session = self.tuple_pattern_session.as_mut().ok_or_else(|| {
                    VmError::CmttError(
                        "`code_wrap_expr` requires an active `TuplePatternView` session".into(),
                    )
                })?;
                let (sid, hid, _) = session.wrap_expr(&self.code_store, h)?;
                if let Some(bf) = session.bound_fragments.get_mut(hid as usize) {
                    bf.result_ty.core = norm_core;
                }
                let sid_v = self.arena.from_u64(sid)?;
                self.arena.alloc_tuple(vec![
                    sid_v,
                    ComptimeVal::from_u32(hid),
                    ComptimeVal::term(norm_core),
                ])
            }
            "code_bind_port" => {
                let expr_sid = read_u64(self, 0)?;
                let expr_hid = read_u32(self, 1)?;
                let port_v = *args.get(2).ok_or_else(|| {
                    VmError::CmttError("`code_bind_port` missing port symbol argument".into())
                })?;
                let port_term = self.freeze_to_term(port_v, FreezeMode::MaterializeClosed)?;
                let port_sym = match self.pool().view(port_term) {
                    TermData::ValSymbol(sym) => sym,
                    _ => {
                        return Err(VmError::CmttError(
                            "`code_bind_port` port argument must be a Symbol".into(),
                        ));
                    }
                };
                let bind_sid = read_u64(self, 3)?;
                let bind_id = read_u32(self, 4)?;
                let pool = self.host.pool();
                let session = self.tuple_pattern_session.as_mut().ok_or_else(|| {
                    VmError::CmttError(
                        "`code_bind_port` requires an active `TuplePatternView` session".into(),
                    )
                })?;
                let (sid, hid, res_ty) = session.bind_port(
                    &self.code_store,
                    pool,
                    expr_sid,
                    expr_hid,
                    port_sym,
                    bind_sid,
                    bind_id,
                )?;
                let sid_v = self.arena.from_u64(sid)?;
                self.arena.alloc_tuple(vec![
                    sid_v,
                    ComptimeVal::from_u32(hid),
                    ComptimeVal::term(res_ty),
                ])
            }
            "code_from_binding" => {
                let bind_sid = read_u64(self, 0)?;
                let bind_id = read_u32(self, 1)?;
                let tid = self.host.tid();
                let pool = self.host.pool();
                let session = self.tuple_pattern_session.as_mut().ok_or_else(|| {
                    VmError::CmttError(
                        "`code_from_binding` requires an active `TuplePatternView` session".into(),
                    )
                })?;
                let (sid, hid, res_ty) = session.code_from_binding(
                    &mut self.code_store,
                    pool,
                    tid,
                    bind_sid,
                    bind_id,
                )?;
                let sid_v = self.arena.from_u64(sid)?;
                self.arena.alloc_tuple(vec![
                    sid_v,
                    ComptimeVal::from_u32(hid),
                    ComptimeVal::term(res_ty),
                ])
            }
            "code_binding_tuple_elem" => {
                let bind_sid = read_u64(self, 0)?;
                let bind_id = read_u32(self, 1)?;
                let idx_v = *args.get(2).ok_or_else(|| {
                    VmError::CmttError("`code_binding_tuple_elem` missing index argument".into())
                })?;
                let index = read_usize_val(&self.arena, self.pool(), idx_v)?;
                let binding_ty_core = self
                    .tuple_pattern_session
                    .as_ref()
                    .ok_or_else(|| {
                        VmError::CmttError(
                            "`code_binding_tuple_elem` requires an active `TuplePatternView` session"
                                .into(),
                        )
                    })?
                    .get_binding(bind_sid, bind_id)?
                    .ty
                    .core;
                let norm_binding_ty = self.normalize_closed_type_term(binding_ty_core)?;
                if norm_binding_ty != binding_ty_core
                    && let Some(sess) = self.tuple_pattern_session.as_mut()
                    && let Some(b) = sess.bindings.get_mut(bind_id as usize)
                {
                    b.ty.core = norm_binding_ty;
                }
                let is_tuple_nf = match self.pool().view(norm_binding_ty) {
                    TermData::NormalForm { head, .. } => {
                        self.host.normal_form_role(head)
                            == Some(semantic_pool::NormalFormRole::Tuple)
                    }
                    _ => false,
                };
                let tid = self.host.tid();
                let pool = self.host.pool();
                let session = self.tuple_pattern_session.as_mut().ok_or_else(|| {
                    VmError::CmttError(
                        "`code_binding_tuple_elem` requires an active `TuplePatternView` session"
                            .into(),
                    )
                })?;
                let (sid, hid, elem_ty) = session.code_binding_tuple_elem(
                    &mut self.code_store,
                    pool,
                    tid,
                    bind_sid,
                    bind_id,
                    index,
                    is_tuple_nf,
                )?;
                let sid_v = self.arena.from_u64(sid)?;
                self.arena.alloc_tuple(vec![
                    sid_v,
                    ComptimeVal::from_u32(hid),
                    ComptimeVal::term(elem_ty),
                ])
            }
            "code_binding_type" => {
                let bind_sid = read_u64(self, 0)?;
                let bind_id = read_u32(self, 1)?;
                let raw_ty = self
                    .tuple_pattern_session
                    .as_ref()
                    .ok_or_else(|| {
                        VmError::CmttError(
                            "`code_binding_type` requires an active `TuplePatternView` session"
                                .into(),
                        )
                    })?
                    .get_binding(bind_sid, bind_id)?
                    .ty
                    .core;
                let norm_ty = self.normalize_closed_type_term(raw_ty)?;
                Ok(ComptimeVal::term(norm_ty))
            }
            "tuple_pat_prep_bind" => {
                let expr_sid = read_u64(self, 0)?;
                let expr_hid = read_u32(self, 1)?;
                let pool = self.host.pool();
                let session = self.tuple_pattern_session.as_mut().ok_or_else(|| {
                    VmError::CmttError(
                        "`tuple_pat_prep_bind` requires an active `TuplePatternView` session"
                            .into(),
                    )
                })?;
                let (sid, step_id, binding_id) =
                    session.prep_bind(&self.code_store, pool, expr_sid, expr_hid)?;
                let sid_v = self.arena.from_u64(sid)?;
                self.arena.alloc_tuple(vec![
                    sid_v,
                    ComptimeVal::from_u32(step_id),
                    ComptimeVal::from_u32(binding_id),
                ])
            }
            "tuple_pat_prep_try_bind" => {
                let expr_sid = read_u64(self, 0)?;
                let expr_hid = read_u32(self, 1)?;
                let pool = self.host.pool();
                let session = self.tuple_pattern_session.as_mut().ok_or_else(|| {
                    VmError::CmttError(
                        "`tuple_pat_prep_try_bind` requires an active `TuplePatternView` session"
                            .into(),
                    )
                })?;
                let (sid, step_id, binding_id) =
                    session.prep_try_bind(&self.code_store, pool, expr_sid, expr_hid)?;
                let sid_v = self.arena.from_u64(sid)?;
                self.arena.alloc_tuple(vec![
                    sid_v,
                    ComptimeVal::from_u32(step_id),
                    ComptimeVal::from_u32(binding_id),
                ])
            }
            "tuple_pat_prep_test" => {
                let expr_sid = read_u64(self, 0)?;
                let expr_hid = read_u32(self, 1)?;
                let pool = self.host.pool();
                let session = self.tuple_pattern_session.as_mut().ok_or_else(|| {
                    VmError::CmttError(
                        "`tuple_pat_prep_test` requires an active `TuplePatternView` session"
                            .into(),
                    )
                })?;
                let (sid, step_id) =
                    session.prep_test(&self.code_store, pool, expr_sid, expr_hid)?;
                let sid_v = self.arena.from_u64(sid)?;
                self.arena
                    .alloc_tuple(vec![sid_v, ComptimeVal::from_u32(step_id)])
            }
            "pattern_input_constant_as" => {
                let ty_v = *args.first().ok_or_else(|| {
                    VmError::CmttError(
                        "`pattern_input_constant_as` missing target type argument".into(),
                    )
                })?;
                let target_ty_raw = self.freeze_to_term(ty_v, FreezeMode::MaterializeClosed)?;
                let target_ty = self.resolve_active_type_term(target_ty_raw);
                let sid = read_u64(self, 1)?;
                let input_id = read_u32(self, 2)?;
                let tid = self.host.tid();
                let pool = self.host.pool();
                let matched = self
                    .tuple_pattern_session
                    .as_ref()
                    .ok_or_else(|| {
                        VmError::CmttError(
                            "`pattern_input_constant_as` requires an active `TuplePatternView` session"
                                .into(),
                        )
                    })?
                    .constant_as(pool, tid, target_ty, sid, input_id)?;
                let opt_ty = pool.intern_term(tid, &TermKey::Optional(target_ty));
                self.arena
                    .alloc_optional(opt_ty, matched.map(ComptimeVal::term))
            }
            _ => unreachable!("unexpected tuple pattern builtin `{bname}`"),
        }
    }

    /// The shape of an argument list does not authorize reflection into
    /// an opaque normal form. Consult the same binding as is_tuple before
    /// decoding the constructor's ordinary collected argument.
    fn reflected_tuple_fields(&mut self, subject: TermId) -> Option<Vec<TermId>> {
        match self.pool().view(subject) {
            TermData::Tuple(fields) => Some(fields.into_iter().collect()),
            TermData::NormalForm { head, args, .. }
                if self.effective_nf_role(head) == Some(semantic_pool::NormalFormRole::Tuple) =>
            {
                let &[items] = args.as_slice() else {
                    return None;
                };
                let mut fields = Vec::new();
                crate::reflection::flatten_list_term(self.pool(), items, &mut fields).ok()?;
                Some(fields)
            }
            _ => None,
        }
    }

    fn eval_named_builtin_intrinsic(
        &mut self,
        bname: &str,
        args: &[TermId],
        _result_ty: TermId,
    ) -> VmResult<TermId> {
        let tid = self.host.tid();
        if let Some(kind) = bname
            .strip_prefix("type_predicate_")
            .and_then(fcu::decl_table::type_kind_query)
        {
            let [subject] = args else {
                return Err(VmError::InvalidOperation(format!(
                    "{bname} expects one type argument"
                )));
            };
            return eval_type_kind(self.host, self.staged_synth, kind, *subject);
        }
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
            "tuple_concat" => {
                if args.len() < 2 {
                    return Ok(TermId::VAL_UNIT);
                }
                let mut combined: SmallVec<[TermId; 8]> = SmallVec::new();
                for &t in &args[..2] {
                    match self.pool().view(t) {
                        TermData::ValUnit => {}
                        TermData::ValTuple(elems) => combined.extend(elems),
                        _ => combined.push(t),
                    }
                }
                if combined.is_empty() {
                    Ok(TermId::VAL_UNIT)
                } else {
                    Ok(self.pool().intern_term(tid, &TermKey::ValTuple(&combined)))
                }
            }
            "try_integer_convert" | "try_u32_to_char" | "comptime_try_u32_to_char" => {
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
            "str_byte_length" | "comptime_str_byte_length" | "symbol_byte_length" => {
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
            "str_byte" | "comptime_str_byte" | "symbol_byte" => {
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
            "implicit_caller" | "implicit_module" | "implicit_package" => {
                let field_idx = match bname {
                    "implicit_package" => 0usize,
                    "implicit_module" => 1usize,
                    _ => 2usize,
                };
                if let Some(&ctx_term) = args.first() {
                    if let TermData::ValNominal { fields, .. } = self.pool().view(ctx_term) {
                        if let Some(val) = fields.into_iter().nth(field_idx) {
                            return Ok(val);
                        }
                    }
                }
                let fallback = self.pool().intern_sym(tid, "");
                Ok(self.pool().intern_term(tid, &TermKey::ValString(fallback)))
            }
            "implicit_file" => {
                let sym = self
                    .implicit_call_site
                    .map(|s| s.file_name)
                    .unwrap_or_else(|| self.pool().intern_sym(tid, ""));
                Ok(self.pool().intern_term(tid, &TermKey::ValString(sym)))
            }
            "implicit_line" => {
                let line = self.implicit_call_site.map(|s| s.line as u64).unwrap_or(0);
                Ok(crate::ops_kernel::intern_u64_term(self.pool(), tid, line))
            }
            "implicit_src" => {
                if let Some(site) = self.implicit_call_site {
                    let file_path = self.pool().sym_str(site.file_name).to_string();
                    let span = fcu::SourceSpan::new(site.span.start, site.span.end);
                    return Ok(crate::reflection::make_source_span_term(
                        self.host, _result_ty, &file_path, span,
                    ));
                }
                Ok(crate::reflection::make_source_span_term(
                    self.host,
                    _result_ty,
                    "<synthetic>",
                    fcu::SourceSpan::new(0, 0),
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
                let len = args
                    .first()
                    .and_then(|&subject| self.reflected_tuple_fields(subject))
                    .map(|fields| fields.len() as u64);
                let val = len.map(|n| crate::ops_kernel::intern_u64_term(self.pool(), tid, n));
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: val,
                    },
                ))
            }
            "bounded_stack_bytes" => {
                // `builtin.bindings.bounded_stack_bytes_operation` passes `(F: Type, entry_fn: F)`;
                // direct reflection callers may pass `(entry_fn)` alone.
                let target = args
                    .get(1)
                    .copied()
                    .or_else(|| args.first().copied())
                    .ok_or_else(|| {
                        VmError::InvalidOperation(
                            "bounded_stack_bytes requires a function argument".to_string(),
                        )
                    })?;
                let effective_ret_ty =
                    if matches!(self.pool().view(_result_ty), TermData::Optional(_)) {
                        _result_ty
                    } else {
                        self.pool()
                            .intern_term(tid, &TermKey::Optional(TermId::USIZE))
                    };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::BoundedStackBytes,
                    target,
                    effective_ret_ty,
                )
            }
            "tuple_elem" => {
                let elem = if let &[subject, index] = args {
                    term_to_usize(self.pool(), index)
                        .ok()
                        .and_then(|idx| self.reflected_tuple_fields(subject)?.get(idx).copied())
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
            "emit_diagnostic" | "compile_error_at" => {
                let fatal = bname == "compile_error_at";
                let offset = usize::from(!fatal);
                self.allow_memoize = false;
                let level = if fatal {
                    0
                } else {
                    args.first()
                        .and_then(|&t| term_to_usize(self.pool(), t).ok())
                        .unwrap_or(0)
                };
                let severity = match level {
                    0 => crate::error::DiagnosticSeverity::Error,
                    1 => crate::error::DiagnosticSeverity::Warning,
                    _ => crate::error::DiagnosticSeverity::Note,
                };
                let message = args
                    .get(offset)
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValString(s) | TermData::ValSymbol(s) => {
                            Some(self.pool().sym_str(s).to_string())
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                let start = args
                    .get(offset + 2)
                    .and_then(|&t| term_to_usize(self.pool(), t).ok())
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0);
                let end = args
                    .get(offset + 3)
                    .and_then(|&t| term_to_usize(self.pool(), t).ok())
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0);
                let span = if (start > 0 || end > 0) && start <= end {
                    body_ir::SourceRange::new(start, end)
                } else {
                    body_ir::SourceRange::DUMMY
                };
                self.diagnostics.push(crate::error::EmittedDiagnostic {
                    severity,
                    message: message.clone(),
                    span,
                });
                if fatal {
                    Err(VmError::CompileError(message))
                } else {
                    Ok(TermId::VAL_UNIT)
                }
            }
            "list_length" => {
                if let Some(&list_term) = args.last() {
                    if let Some(items) = self.pool().flat_list_elements(list_term) {
                        return Ok(crate::ops_kernel::intern_u64_term(
                            self.pool(),
                            tid,
                            items.len() as u64,
                        ));
                    }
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
                        _ => {
                            return Err(VmError::TypeMismatch {
                                expected: "comptime list or tuple",
                                detail: format!(
                                    "`list_length` called on non-list value: {:?}",
                                    self.pool().view(list_term)
                                ),
                            });
                        }
                    };
                    return Ok(crate::ops_kernel::intern_u64_term(self.pool(), tid, len));
                }
                Err(VmError::TypeMismatch {
                    expected: "comptime list or tuple",
                    detail: "`list_length` requires a list argument".into(),
                })
            }
            "list_concat" => {
                // Accepts `(a, b)` or `(T, a, b)` -> returns concatenated list.
                let eff_result_ty = if args.len() >= 3 {
                    let elem_ty = self.resolve_active_type_term(args[0]);
                    match self.pool().view(_result_ty) {
                        TermData::NormalForm { head, sort, .. } => self.pool().intern_term(
                            tid,
                            &TermKey::NormalForm {
                                head,
                                args: &[elem_ty],
                                sort,
                            },
                        ),
                        TermData::Nominal { decl, .. } => self.pool().intern_term(
                            tid,
                            &TermKey::Nominal {
                                decl,
                                args: &[elem_ty],
                            },
                        ),
                        _ => self.resolve_active_type_term(_result_ty),
                    }
                } else {
                    self.resolve_active_type_term(_result_ty)
                };
                let (a, b) = if args.len() >= 2 {
                    (args[args.len() - 2], args[args.len() - 1])
                } else {
                    return Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValListConcat {
                            ty: eff_result_ty,
                            parts: &[],
                        },
                    ));
                };
                let est_elems =
                    crate::val_ops::estimate_list_term_len_rec(self.pool(), a, 0).saturating_add(
                        crate::val_ops::estimate_list_term_len_rec(self.pool(), b, 0),
                    );
                let est_bytes = est_elems.saturating_mul(std::mem::size_of::<TermId>());
                self.arena.charge_bytes(est_bytes)?;
                let mut combined: Vec<TermId> = Vec::with_capacity(est_elems);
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
                let actual_bytes = combined.len().saturating_mul(std::mem::size_of::<TermId>());
                if actual_bytes > est_bytes {
                    self.arena.charge_bytes(actual_bytes - est_bytes)?;
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: eff_result_ty,
                        parts: &combined,
                    },
                ))
            }
            "comptime_array_from_list" if args.len() >= 3 => {
                let elem_ty = self.resolve_active_type_term(args[0]);
                let len_term = self.resolve_active_type_term(args[1]);
                let expected_len = crate::ops_kernel::term_to_integer(self.pool(), len_term)
                    .ok()
                    .and_then(|bi| bi.to_u128().ok())
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(|| VmError::TypeMismatch {
                        expected: "non-negative usize",
                        detail: format!(
                            "`comptime_array_from_list` invalid array length: {:?}",
                            self.pool().view(len_term)
                        ),
                    })?;
                let eff_result_ty = match self.pool().view(_result_ty) {
                    TermData::NormalForm { head, sort, .. } => self.pool().intern_term(
                        tid,
                        &TermKey::NormalForm {
                            head,
                            args: &[elem_ty, len_term],
                            sort,
                        },
                    ),
                    _ => {
                        if let Some(arr_decl) =
                            self.host.fcu().and_then(|f| f.protocols.array_nf_decl)
                        {
                            self.pool().intern_term(
                                tid,
                                &TermKey::NormalForm {
                                    head: arr_decl,
                                    args: &[elem_ty, len_term],
                                    sort: semantic_pool::Sort::Type,
                                },
                            )
                        } else {
                            self.resolve_active_type_term(_result_ty)
                        }
                    }
                };
                let items: Vec<TermId> = match self.pool().view(args[2]) {
                    TermData::ValListConcat { parts, .. } => parts.into_iter().collect(),
                    TermData::ValTuple(parts) => parts.into_iter().collect(),
                    TermData::ValNominal { fields, .. } => fields.into_iter().collect(),
                    _ => {
                        return Err(VmError::TypeMismatch {
                            expected: "comptime list",
                            detail: format!(
                                "`comptime_array_from_list` called on non-list value: {:?}",
                                self.pool().view(args[2])
                            ),
                        });
                    }
                };
                if items.len() != expected_len {
                    return Err(VmError::CompileError(format!(
                        "Array.from_comptime_list: list length {} does not match Array length {expected_len}",
                        items.len()
                    )));
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: eff_result_ty,
                        parts: &items,
                    },
                ))
            }
            "str_slice" | "comptime_str_slice" => {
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
                let mut total_len = 0usize;
                for &a in args {
                    if let TermData::ValString(sym) = self.pool().view(a) {
                        total_len = total_len.saturating_add(self.pool().sym_str(sym).len());
                    }
                }
                self.arena.charge_bytes(total_len)?;
                let mut out = String::with_capacity(total_len);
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
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "struct_field_types requires a struct type argument".into(),
                    ));
                };
                match self.pool().view(t) {
                    TermData::Rigid { .. }
                    | TermData::Bound { .. }
                    | TermData::Hole { .. }
                    | TermData::DomainMarker(_) => {}
                    TermData::Nominal { decl, args: targs } => {
                        let arg_vec: SmallVec<[TermId; 4]> = targs.into_iter().collect();
                        if let Some(staged) = self.staged_synth.lookup_nominal(decl) {
                            if !staged.variants.is_empty() {
                                return Err(VmError::InvalidOperation(
                                    "struct_field_types requires a struct type".into(),
                                ));
                            }
                            for f in &staged.fields {
                                types.push(f.ty);
                            }
                        } else if let Ok(hdr) = self.host.ensure_nominal_header(decl) {
                            if !matches!(
                                hdr.kind,
                                fcu::DeclKind::Struct | fcu::DeclKind::SyntheticStruct
                            ) {
                                return Err(VmError::InvalidOperation(
                                    "struct_field_types requires a struct type".into(),
                                ));
                            }
                            let expected_params =
                                self.pool().extra_slice(hdr.type_params).len() / 4;
                            if expected_params > 0 && arg_vec.len() < expected_params {
                                return Err(VmError::InvalidOperation(
                                    "struct_field_types cannot inspect an unapplied generic struct"
                                        .into(),
                                ));
                            }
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
                        } else {
                            return Err(VmError::InvalidOperation(
                                "struct_field_types requires a concrete struct type".into(),
                            ));
                        }
                    }
                    _ => {
                        return Err(VmError::InvalidOperation(
                            "struct_field_types requires a concrete struct type".into(),
                        ));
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
            "type_predicate_is_optional" | "type_predicate_is_error" => {
                let &[t] = args else {
                    return Err(VmError::InvalidOperation(format!(
                        "{bname} expects one type argument"
                    )));
                };
                if matches!(
                    self.pool().view(t),
                    TermData::Rigid { .. }
                        | TermData::Bound { .. }
                        | TermData::Hole { .. }
                        | TermData::DomainMarker(_)
                        | TermData::ComptimeCall { .. }
                        | TermData::AssociatedType { .. }
                        | TermData::FieldType { .. }
                ) {
                    return Err(VmError::InvalidOperation(format!(
                        "{bname} cannot evaluate symbolic type argument"
                    )));
                }
                let res = match bname {
                    "type_predicate_is_optional" => {
                        matches!(self.pool().view(t), TermData::Optional(_))
                    }
                    "type_predicate_is_error" => matches!(
                        self.pool().view(t),
                        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                    ),
                    _ => false,
                };
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "type_predicate_has_field" => {
                let res = if args.len() >= 2 {
                    match (self.pool().view(args[0]), self.pool().view(args[1])) {
                        (TermData::Nominal { decl, .. }, TermData::ValSymbol(fname)) => {
                            self.host.ensure_nominal_header(decl).is_ok_and(|hdr| {
                                let target_name = self.pool().try_sym_str(fname);
                                self.pool()
                                    .extra_slice(hdr.fields)
                                    .chunks_exact(2)
                                    .any(|p| {
                                        let ns = SymId(p[0]);
                                        ns == fname
                                            || (target_name.is_some()
                                                && self.pool().try_sym_str(ns) == target_name)
                                    })
                            })
                        }
                        (TermData::Record(entries), TermData::ValSymbol(fname)) => {
                            let target_name = self.pool().try_sym_str(fname);
                            entries.into_iter().any(|(ns, _)| {
                                ns == fname
                                    || (target_name.is_some()
                                        && self.pool().try_sym_str(ns) == target_name)
                            })
                        }
                        _ => false,
                    }
                } else {
                    false
                };
                Ok(self.pool().intern_term(tid, &TermKey::ValBool(res)))
            }
            "struct_field_names" => {
                let mut names: SmallVec<[TermId; 8]> = SmallVec::new();
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "struct_field_names requires a struct type argument".into(),
                    ));
                };
                match self.pool().view(t) {
                    TermData::Rigid { .. }
                    | TermData::Bound { .. }
                    | TermData::Hole { .. }
                    | TermData::DomainMarker(_) => {}
                    TermData::Nominal { decl, args: targs } => {
                        let arg_len = targs.len();
                        if let Some(staged) = self.staged_synth.lookup_nominal(decl) {
                            if !staged.variants.is_empty() {
                                return Err(VmError::InvalidOperation(
                                    "struct_field_names requires a struct type".into(),
                                ));
                            }
                            let field_syms: SmallVec<[SymId; 8]> =
                                staged.fields.iter().map(|f| f.name).collect();
                            for fsym in field_syms {
                                names.push(self.pool().intern_term(tid, &TermKey::ValSymbol(fsym)));
                            }
                        } else if let Ok(hdr) = self.host.ensure_nominal_header(decl) {
                            if !matches!(
                                hdr.kind,
                                fcu::DeclKind::Struct | fcu::DeclKind::SyntheticStruct
                            ) {
                                return Err(VmError::InvalidOperation(
                                    "struct_field_names requires a struct type".into(),
                                ));
                            }
                            let expected_params =
                                self.pool().extra_slice(hdr.type_params).len() / 4;
                            if expected_params > 0 && arg_len < expected_params {
                                return Err(VmError::InvalidOperation(
                                    "struct_field_names cannot inspect an unapplied generic struct"
                                        .into(),
                                ));
                            }
                            let raw: Vec<u32> = self.pool().extra_slice(hdr.fields).to_vec();
                            for pair in raw.chunks_exact(2) {
                                names.push(
                                    self.pool()
                                        .intern_term(tid, &TermKey::ValSymbol(SymId(pair[0]))),
                                );
                            }
                        } else {
                            return Err(VmError::InvalidOperation(
                                "struct_field_names requires a concrete struct type".into(),
                            ));
                        }
                    }
                    _ => {
                        return Err(VmError::InvalidOperation(
                            "struct_field_names requires a concrete struct type".into(),
                        ));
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
            "record_field_names" => {
                let mut names: SmallVec<[TermId; 8]> = SmallVec::new();
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "record_field_names requires a record type argument".into(),
                    ));
                };
                match self.pool().view(t) {
                    TermData::Record(entries) => {
                        let syms: SmallVec<[SymId; 8]> =
                            entries.into_iter().map(|(s, _)| s).collect();
                        for sym in syms {
                            names.push(self.pool().intern_term(tid, &TermKey::ValSymbol(sym)));
                        }
                    }
                    _ => {
                        return Err(VmError::InvalidOperation(
                            "record_field_names requires an anonymous record type".into(),
                        ));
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
            "record_field_types" => {
                let mut ftypes: SmallVec<[TermId; 8]> = SmallVec::new();
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "record_field_types requires a record type argument".into(),
                    ));
                };
                match self.pool().view(t) {
                    TermData::Record(entries) => {
                        for (_, ft) in entries {
                            ftypes.push(ft);
                        }
                    }
                    _ => {
                        return Err(VmError::InvalidOperation(
                            "record_field_types requires an anonymous record type".into(),
                        ));
                    }
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: _result_ty,
                        variant: None,
                        fields: &ftypes,
                    },
                ))
            }
            "newtype_representation" => {
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "newtype_representation requires a type argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::NewtypeRepresentation,
                    t,
                    _result_ty,
                )
            }
            "struct_field_spans" => {
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "struct_field_spans requires a type argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::StructFieldSpans,
                    t,
                    _result_ty,
                )
            }
            "record_field_spans" => {
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "record_field_spans requires a type argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::RecordFieldSpans,
                    t,
                    _result_ty,
                )
            }
            "enum_variant_spans" => {
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "enum_variant_spans requires an enum type argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::EnumVariantSpans,
                    t,
                    _result_ty,
                )
            }
            "enum_variant_field_spans" => {
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "enum_variant_field_spans requires an enum type argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::EnumVariantFieldSpans,
                    t,
                    _result_ty,
                )
            }
            "enum_group_paths" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::GroupPaths,
                    _result_ty,
                )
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
            "enum_symbol_values" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::SymbolValues,
                    _result_ty,
                )
            }
            "enum_bit_width" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::BitWidth,
                    _result_ty,
                )
            }
            "enum_bit_base_type" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::BitBaseType,
                    _result_ty,
                )
            }
            "enum_bit_masks" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::BitMasks,
                    _result_ty,
                )
            }
            "enum_bit_values" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::BitValues,
                    _result_ty,
                )
            }
            "enum_bit_offsets" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_enum_structure(
                    self.host,
                    self.staged_synth,
                    subj,
                    body_ir::EnumStructureQuery::BitOffsets,
                    _result_ty,
                )
            }
            "type_id" => {
                let Some(&subj) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "type_id requires a type argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::TypeId,
                    subj,
                    _result_ty,
                )
            }
            "type_attributes" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::DefinitionAttributes,
                    subj,
                    _result_ty,
                )
            }
            "struct_field_attributes" => {
                let Some(&subj) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "struct_field_attributes requires a struct type argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::StructFieldAttributes,
                    subj,
                    _result_ty,
                )
            }
            "enum_variant_attributes" => {
                let Some(&subj) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "enum_variant_attributes requires an enum type argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::EnumVariantAttributes,
                    subj,
                    _result_ty,
                )
            }
            "field_value" => {
                if args.len() < 2 {
                    return Err(VmError::InvalidOperation(
                        "field_value expects (value, field_name)".into(),
                    ));
                }
                let val_t = args[0];
                let fname = crate::reflection::extract_sym(self.pool(), args[1])?;
                match self.pool().view(val_t) {
                    TermData::ValNominal {
                        ty,
                        variant: None,
                        fields,
                    } => {
                        let decl_fields = crate::reflection::nominal_or_record_fields(
                            self.host,
                            self.staged_synth,
                            ty,
                        )?;
                        let idx = decl_fields
                            .iter()
                            .position(|f| f.name == fname)
                            .ok_or(VmError::UnknownField(fname))?;
                        fields
                            .into_iter()
                            .nth(idx)
                            .ok_or(VmError::FieldOutOfBounds {
                                index: idx as u32,
                                len: decl_fields.len(),
                            })
                    }
                    TermData::ValRecord(entries) => entries
                        .into_iter()
                        .find(|(k, _)| *k == fname)
                        .map(|(_, v)| v)
                        .ok_or(VmError::UnknownField(fname)),
                    other => Err(VmError::TypeMismatch {
                        expected: "struct or record value",
                        detail: format!("field_value on {other:?}"),
                    }),
                }
            }
            "construct_struct" => {
                if args.len() < 2 {
                    return Err(VmError::InvalidOperation(
                        "construct_struct expects (Type, fields)".into(),
                    ));
                }
                let target_ty = self.resolve_active_type_term(args[0]);
                let fields_val = args[1];
                let field_vals: SmallVec<[TermId; 8]> = match self.pool().view(fields_val) {
                    TermData::ValUnit => SmallVec::new(),
                    TermData::ValTuple(es) => es.into_iter().collect(),
                    TermData::ValRecord(entries) => entries.into_iter().map(|(_, v)| v).collect(),
                    TermData::ValNominal { fields, .. }
                        if fields.len() == 1
                            && matches!(self.pool().view(fields[0]), TermData::ValRecord(_)) =>
                    {
                        if let TermData::ValRecord(entries) = self.pool().view(fields[0]) {
                            entries.into_iter().map(|(_, v)| v).collect()
                        } else {
                            SmallVec::new()
                        }
                    }
                    _ => smallvec::smallvec![fields_val],
                };
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: target_ty,
                        variant: None,
                        fields: &field_vals,
                    },
                ))
            }
            "construct_enum" => {
                if args.len() < 3 {
                    return Err(VmError::InvalidOperation(
                        "construct_enum expects (Type, variant_index, fields)".into(),
                    ));
                }
                let enum_ty = self.resolve_active_type_term(args[0]);
                let vi = term_to_usize(self.pool(), args[1])? as u32;
                let fields_val = args[2];
                let field_vals: SmallVec<[TermId; 8]> = match self.pool().view(fields_val) {
                    TermData::ValUnit => SmallVec::new(),
                    TermData::ValTuple(es) => es.into_iter().collect(),
                    _ => smallvec::smallvec![fields_val],
                };
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: enum_ty,
                        variant: Some(vi),
                        fields: &field_vals,
                    },
                ))
            }
            "comptime_enum_variant_index" => {
                let Some(&val_t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "comptime_enum_variant_index expects 1 argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::ComptimeEnumVariantIndex,
                    val_t,
                    _result_ty,
                )
            }
            "comptime_enum_variant_field_values" => {
                let Some(&val_t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "comptime_enum_variant_field_values expects 1 argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::ComptimeEnumVariantFieldValues,
                    val_t,
                    _result_ty,
                )
            }
            "enum_encoding" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                let code: u64 = if let TermData::Nominal { decl, .. } = self.pool().view(subj) {
                    if !crate::synth::is_staged_decl(decl) {
                        let _ = self.host.ensure_nominal_header(decl);
                    }
                    if let Some(fcu) = self.host.fcu() {
                        if fcu.symbol_enums.read().contains_key(&decl) {
                            1
                        } else if fcu.pattern_enums.read().contains_key(&decl) {
                            2
                        } else {
                            0
                        }
                    } else {
                        0
                    }
                } else {
                    0
                };
                Ok(crate::ops_kernel::intern_u64_term(self.pool(), tid, code))
            }
            "union_field_names" => {
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "union_field_names requires a union type argument".into(),
                    ));
                };
                let mut names: SmallVec<[TermId; 8]> = SmallVec::new();
                if let TermData::Nominal { decl, .. } = self.pool().view(t) {
                    if let Some(staged) = self.staged_synth.lookup_nominal(decl) {
                        let fsyms: SmallVec<[SymId; 8]> =
                            staged.fields.iter().map(|f| f.name).collect();
                        for fsym in fsyms {
                            names.push(self.pool().intern_term(tid, &TermKey::ValSymbol(fsym)));
                        }
                    } else if let Ok(hdr) = self.host.ensure_nominal_header(decl)
                        && hdr.kind == fcu::DeclKind::Union
                    {
                        let raw: Vec<u32> = self.pool().extra_slice(hdr.fields).to_vec();
                        for pair in raw.chunks_exact(2) {
                            names.push(
                                self.pool()
                                    .intern_term(tid, &TermKey::ValSymbol(SymId(pair[0]))),
                            );
                        }
                    } else {
                        return Err(VmError::InvalidOperation(
                            "union_field_names requires a concrete union type".into(),
                        ));
                    }
                } else {
                    return Err(VmError::InvalidOperation(
                        "union_field_names requires a concrete union type".into(),
                    ));
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: _result_ty,
                        parts: &names,
                    },
                ))
            }
            "union_field_types" => {
                let Some(&t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "union_field_types requires a union type argument".into(),
                    ));
                };
                let mut types: SmallVec<[TermId; 8]> = SmallVec::new();
                if let TermData::Nominal { decl, args: targs } = self.pool().view(t) {
                    let arg_vec: SmallVec<[TermId; 4]> = targs.into_iter().collect();
                    if let Some(staged) = self.staged_synth.lookup_nominal(decl) {
                        for f in &staged.fields {
                            types.push(f.ty);
                        }
                    } else if let Ok(hdr) = self.host.ensure_nominal_header(decl)
                        && hdr.kind == fcu::DeclKind::Union
                    {
                        let raw: Vec<u32> = self.pool().extra_slice(hdr.fields).to_vec();
                        for pair in raw.chunks_exact(2) {
                            let mut ft = TermId(pair[1]);
                            if !arg_vec.is_empty() {
                                ft = semantic_pool::subst_term(self.pool(), tid, ft, 0, &arg_vec);
                            }
                            types.push(ft);
                        }
                    } else {
                        return Err(VmError::InvalidOperation(
                            "union_field_types requires a concrete union type".into(),
                        ));
                    }
                } else {
                    return Err(VmError::InvalidOperation(
                        "union_field_types requires a concrete union type".into(),
                    ));
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: _result_ty,
                        parts: &types,
                    },
                ))
            }
            "union_field_spans" => {
                let Some(&subj) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "union_field_spans requires a union type argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::StructFieldSpans,
                    subj,
                    _result_ty,
                )
            }
            "union_field_attributes" => {
                let Some(&subj) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "union_field_attributes requires a union type argument".into(),
                    ));
                };
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::StructFieldAttributes,
                    subj,
                    _result_ty,
                )
            }
            "union_is_c_abi" => {
                let Some(&raw_t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "union_is_c_abi requires a union type argument".into(),
                    ));
                };
                let t = self.resolve_active_type_term(raw_t);
                let is_c = if let TermData::Nominal { decl, .. } = self.pool().view(t) {
                    if let Some(staged) = self.staged_synth.lookup_nominal(decl) {
                        staged.is_c_abi
                    } else {
                        self.host
                            .checked_decl_flags(decl)?
                            .contains(fcu::DeclFlags::C_ABI)
                    }
                } else {
                    false
                };
                Ok(if is_c {
                    TermId::VAL_TRUE
                } else {
                    TermId::VAL_FALSE
                })
            }
            "struct_field_visibilities" => {
                let Some(&raw_t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "struct_field_visibilities requires a struct or record type".into(),
                    ));
                };
                let t = self.resolve_active_type_term(raw_t);
                let fields =
                    crate::reflection::nominal_or_record_fields(self.host, self.staged_synth, t)?;
                let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(fields.len());
                let decl_opt = match self.pool().view(t) {
                    TermData::Nominal { decl, .. } if !crate::synth::is_staged_decl(decl) => {
                        let _ = self.host.ensure_nominal_header(decl);
                        Some(decl)
                    }
                    _ => None,
                };
                for idx in 0..fields.len() {
                    let vis_code: u64 = decl_opt
                        .and_then(|d| {
                            self.host
                                .fcu()
                                .and_then(|f| f.decls.field_visibility(d, idx))
                        })
                        .map(u64::from)
                        .unwrap_or(1);
                    out.push(crate::ops_kernel::intern_u64_term(
                        self.pool(),
                        tid,
                        vis_code,
                    ));
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: _result_ty,
                        parts: &out,
                    },
                ))
            }
            "struct_field_is_visible" => {
                if args.len() < 3 {
                    return Err(VmError::InvalidOperation(
                        "struct_field_is_visible expects (Type, index, Context)".into(),
                    ));
                }
                let subj = self.resolve_active_type_term(args[0]);
                let fidx = term_to_usize(self.pool(), args[1])?;
                let ctx_term = args[2];
                let visible = if let TermData::Nominal { decl, .. } = self.pool().view(subj)
                    && !crate::synth::is_staged_decl(decl)
                {
                    let _ = self.host.ensure_nominal_header(decl);
                    let fcu = self.host.fcu();
                    let vis = fcu.and_then(|f| f.decls.field_visibility(decl, fidx));
                    match vis {
                        Some(1) | None => true,
                        Some(code) => {
                            let (caller_pkg, caller_mod) =
                                if let TermData::ValNominal { fields, .. } =
                                    self.pool().view(ctx_term)
                                {
                                    let p = fields
                                        .into_iter()
                                        .next()
                                        .and_then(|t| match self.pool().view(t) {
                                            TermData::ValString(s) => {
                                                Some(self.pool().sym_str(s).to_string())
                                            }
                                            _ => None,
                                        })
                                        .unwrap_or_default();
                                    let m = if let TermData::ValNominal { fields: fs, .. } =
                                        self.pool().view(ctx_term)
                                    {
                                        fs.into_iter()
                                            .nth(1)
                                            .and_then(|t| match self.pool().view(t) {
                                                TermData::ValString(s) => {
                                                    Some(self.pool().sym_str(s).to_string())
                                                }
                                                _ => None,
                                            })
                                            .unwrap_or_default()
                                    } else {
                                        String::new()
                                    };
                                    (p, m)
                                } else {
                                    (String::new(), String::new())
                                };
                            if let Some(fcu) = fcu
                                && let Some(meta) = fcu.decls.meta(decl)
                            {
                                let decl_pkg = fcu
                                    .packages
                                    .package_name(meta.pkg)
                                    .and_then(|s| self.pool().try_sym_str(s))
                                    .unwrap_or("");
                                if caller_pkg != decl_pkg {
                                    false
                                } else if code == 0 {
                                    true
                                } else {
                                    let decl_mod =
                                        fcu.modules.module_path(meta.module, self.pool());
                                    caller_mod == decl_mod
                                        || caller_mod.starts_with(&format!("{decl_mod}."))
                                }
                            } else {
                                true
                            }
                        }
                    }
                } else {
                    true
                };
                Ok(if visible {
                    TermId::VAL_TRUE
                } else {
                    TermId::VAL_FALSE
                })
            }
            "struct_is_bit_packed" | "struct_is_byte_packed" => {
                let Some(&raw_t) = args.first() else {
                    return Ok(TermId::VAL_FALSE);
                };
                let t = self.resolve_active_type_term(raw_t);
                let want = if bname == "struct_is_bit_packed" {
                    semantic_pool::PackedMode::Bit as u8
                } else {
                    semantic_pool::PackedMode::Byte as u8
                };
                let matched = if let TermData::Nominal { decl, .. } = self.pool().view(t) {
                    if let Some(sn) = self.staged_synth.lookup_nominal(decl) {
                        sn.packed_mode as u8 == want
                    } else if let Ok(hdr) = self.host.ensure_nominal_header(decl) {
                        hdr.packed_mode == want
                    } else {
                        false
                    }
                } else {
                    false
                };
                Ok(if matched {
                    TermId::VAL_TRUE
                } else {
                    TermId::VAL_FALSE
                })
            }
            "struct_field_byte_offsets" => {
                let Some(&raw_t) = args.first() else {
                    return Err(VmError::InvalidOperation(
                        "struct_field_byte_offsets requires a struct or record type".into(),
                    ));
                };
                let t = self.resolve_active_type_term(raw_t);
                self.target_sensitive = true;
                crate::reflection::eval_struct_field_byte_offsets(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    t,
                    _result_ty,
                )
            }
            "struct_field_default_entry" => {
                if args.len() < 2 {
                    return Err(VmError::InvalidOperation(
                        "struct_field_default_entry expects (Type, index)".into(),
                    ));
                }
                let subj = self.resolve_active_type_term(args[0]);
                let fidx = term_to_usize(self.pool(), args[1])?;
                let val_opt = if let TermData::Nominal { decl, .. } = self.pool().view(subj)
                    && !crate::synth::is_staged_decl(decl)
                {
                    let _ = self.host.ensure_nominal_header(decl);
                    self.host
                        .member_default_values(decl)
                        .and_then(|defs| defs.get(fidx).copied().flatten())
                } else {
                    None
                };
                match val_opt {
                    Some(v) => Ok(self
                        .pool()
                        .intern_term(tid, &TermKey::ValRecord(&[(SymId::EMPTY, v)]))),
                    None => Ok(self.pool().intern_term(tid, &TermKey::ValRecord(&[]))),
                }
            }
            "object_get_entry_as" => {
                if args.len() < 3 {
                    return Err(VmError::InvalidOperation(
                        "object_get_entry_as expects (Type, Object, Symbol)".into(),
                    ));
                }
                let wanted = self.resolve_active_type_term(args[0]);
                let obj_t = args[1];
                let ks = crate::reflection::extract_sym(self.pool(), args[2])?;
                let rec_term = match self.pool().view(obj_t) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_t,
                };
                let is_int_prim = |t: TermId| {
                    matches!(
                        self.pool().view(t),
                        TermData::Primitive(
                            semantic_pool::Primitive::Integer
                                | semantic_pool::Primitive::I8
                                | semantic_pool::Primitive::I16
                                | semantic_pool::Primitive::I32
                                | semantic_pool::Primitive::I64
                                | semantic_pool::Primitive::I128
                                | semantic_pool::Primitive::Isize
                                | semantic_pool::Primitive::U8
                                | semantic_pool::Primitive::U16
                                | semantic_pool::Primitive::U32
                                | semantic_pool::Primitive::U64
                                | semantic_pool::Primitive::U128
                                | semantic_pool::Primitive::Usize
                                | semantic_pool::Primitive::SizedInt { .. }
                        )
                    )
                };
                let is_float_prim = |t: TermId| {
                    matches!(
                        self.pool().view(t),
                        TermData::Primitive(
                            semantic_pool::Primitive::Float
                                | semantic_pool::Primitive::F16
                                | semantic_pool::Primitive::Bf16
                                | semantic_pool::Primitive::F32
                                | semantic_pool::Primitive::F64
                        )
                    )
                };
                let val_matches =
                    |ev: TermId, actual: TermId, is_typed: bool, target: TermId| -> bool {
                        if target == TermId::ANY_TYPE {
                            return true;
                        }
                        if is_typed {
                            actual == target
                                || actual == TermId::ANY_TYPE
                                || (actual == TermId::INTEGER && is_int_prim(target))
                                || (actual == TermId::FLOAT && is_float_prim(target))
                        } else {
                            actual == target
                                || actual == TermId::ANY_TYPE
                                || (matches!(self.pool().view(ev), TermData::ValInt(_))
                                    && is_int_prim(target))
                                || (matches!(
                                    self.pool().view(ev),
                                    TermData::ValDecimal(_)
                                        | TermData::ValFloat32(_)
                                        | TermData::ValFloat64(_)
                                ) && is_float_prim(target))
                        }
                    };
                let mut matched_val: Option<(TermId, TermId)> = None;
                let (entries, is_typed) =
                    crate::reflection::extract_object_entries(self.pool(), tid, rec_term);
                if let Some(entries) = entries {
                    for (ek, ety, ev) in entries.into_iter().rev() {
                        if ek == ks {
                            if val_matches(ev, ety, is_typed, wanted) {
                                matched_val = Some((wanted, ev));
                            } else if let TermData::Optional(inner) = self.pool().view(wanted) {
                                if let TermData::ValOptional { value: None, .. } =
                                    self.pool().view(ev)
                                {
                                    matched_val = Some((
                                        wanted,
                                        self.pool().intern_term(
                                            tid,
                                            &TermKey::ValOptional {
                                                ty: wanted,
                                                value: None,
                                            },
                                        ),
                                    ));
                                } else if val_matches(ev, ety, is_typed, inner) {
                                    matched_val = Some((
                                        wanted,
                                        self.pool().intern_term(
                                            tid,
                                            &TermKey::ValOptional {
                                                ty: wanted,
                                                value: Some(ev),
                                            },
                                        ),
                                    ));
                                }
                            }
                            break;
                        }
                    }
                }
                match matched_val {
                    Some((et, v)) => Ok(self
                        .pool()
                        .intern_term(tid, &TermKey::ValTypedRecord(&[(ks, et, v)]))),
                    None => Ok(self.pool().intern_term(tid, &TermKey::ValTypedRecord(&[]))),
                }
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
                let (Some(entries), _) =
                    crate::reflection::extract_object_entries(self.pool(), tid, rec_term)
                else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_entry_type on {:?}", self.pool().view(rec_term)),
                    });
                };
                let idx = term_to_usize(self.pool(), idx_arg)?;
                let (_, ety, _) = entries.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
                    index: idx as i128,
                    len: entries.len(),
                })?;
                Ok(ety)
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
                let (Some(entries), is_typed) =
                    crate::reflection::extract_object_entries(self.pool(), tid, rec_term)
                else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_value on {:?}", self.pool().view(rec_term)),
                    });
                };
                let idx = term_to_usize(self.pool(), idx_arg)?;
                let (_, actual, val) =
                    entries.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
                        index: idx as i128,
                        len: entries.len(),
                    })?;
                let matches_ty = ty_arg.is_none_or(|raw_wanted| {
                    let wanted = self.resolve_active_type_term(raw_wanted);
                    if wanted == TermId::ANY_TYPE {
                        return true;
                    }
                    if is_typed {
                        actual == wanted || actual == TermId::ANY_TYPE
                    } else {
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
                                            | semantic_pool::Primitive::SizedInt { .. }
                                            | semantic_pool::Primitive::Usize
                                            | semantic_pool::Primitive::I8
                                            | semantic_pool::Primitive::I16
                                            | semantic_pool::Primitive::I32
                                            | semantic_pool::Primitive::I64
                                            | semantic_pool::Primitive::I128
                                            | semantic_pool::Primitive::Isize
                                    )
                                ))
                    }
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
                        let (entries, is_typed) =
                            crate::reflection::extract_object_entries(self.pool(), tid, rec_term);
                        if let Some(entries) = entries {
                            // Last-write-wins matching attribute merge precedence.
                            for (ek, actual, ev) in entries.into_iter().rev() {
                                if ek == ks {
                                    let matches_ty =
                                        ty_arg.is_none_or(|raw_wanted| {
                                            let wanted = self.resolve_active_type_term(raw_wanted);
                                            if wanted == TermId::ANY_TYPE {
                                                return true;
                                            }
                                            if is_typed {
                                                actual == wanted || actual == TermId::ANY_TYPE
                                            } else {
                                                actual == wanted
                                                    || actual == TermId::ANY_TYPE
                                                    || (matches!(
                                                        self.pool().view(ev),
                                                        TermData::ValInt(_)
                                                    ) && matches!(
                                                    self.pool().view(wanted),
                                                    TermData::Primitive(
                                                        semantic_pool::Primitive::Integer
                                                            | semantic_pool::Primitive::U8
                                                            | semantic_pool::Primitive::U16
                                                            | semantic_pool::Primitive::U32
                                                            | semantic_pool::Primitive::U64
                                                            | semantic_pool::Primitive::U128
                                                            | semantic_pool::Primitive::SizedInt {
                                                                ..
                                                            }
                                                            | semantic_pool::Primitive::Usize
                                                            | semantic_pool::Primitive::I8
                                                            | semantic_pool::Primitive::I16
                                                            | semantic_pool::Primitive::I32
                                                            | semantic_pool::Primitive::I64
                                                            | semantic_pool::Primitive::I128
                                                            | semantic_pool::Primitive::Isize
                                                    )
                                                ))
                                            }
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
                let (Some(mut entries), _) =
                    crate::reflection::extract_object_entries(self.pool(), tid, l_rec)
                else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_concat lhs {:?}", self.pool().view(l_rec)),
                    });
                };
                let (Some(rhs), _) =
                    crate::reflection::extract_object_entries(self.pool(), tid, r_rec)
                else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_concat rhs {:?}", self.pool().view(r_rec)),
                    });
                };
                entries.extend(rhs);
                Ok(self
                    .pool()
                    .intern_term(tid, &TermKey::ValTypedRecord(&entries)))
            }
            "official_entry" => {
                let [domain, key, value] = args else {
                    return Err(VmError::InvalidOperation(
                        "official_entry expects (Type, Symbol, T)".into(),
                    ));
                };
                let key = crate::reflection::extract_sym(self.pool(), *key)?;
                let name = self.pool().sym_str(key);
                if !crate::reflection::OFFICIAL_ATTRIBUTE_KEYS.contains(&name) {
                    return Err(VmError::InvalidOperation(format!(
                        "unknown reserved attribute key `{name}`"
                    )));
                }
                let domain = self.resolve_active_type_term(*domain);
                Ok(self
                    .pool()
                    .intern_term(tid, &TermKey::ValTypedRecord(&[(key, domain, *value)])))
            }
            "object_append" => {
                // `(comptime T, Object, ?Symbol, T) -> Object` or `(Object, ?Symbol, T) -> Object`.
                let (ty_arg, obj_arg, key_arg, val_arg) = if args.len() >= 4 {
                    (Some(args[0]), args[1], args[2], args[3])
                } else if args.len() == 3 {
                    (None, args[0], args[1], args[2])
                } else {
                    return Err(VmError::InvalidOperation(
                        "object_append expects (T, Object, ?Symbol, T)".into(),
                    ));
                };
                let rec_term = match self.pool().view(obj_arg) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_arg,
                };
                let (Some(mut entries), _) =
                    crate::reflection::extract_object_entries(self.pool(), tid, rec_term)
                else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_append on {:?}", self.pool().view(rec_term)),
                    });
                };
                let key = match self.pool().view(key_arg) {
                    TermData::ValOptional { value: None, .. } => SymId::EMPTY,
                    TermData::ValOptional { value: Some(v), .. } => {
                        crate::reflection::extract_sym(self.pool(), v)?
                    }
                    _ => crate::reflection::extract_sym(self.pool(), key_arg)?,
                };
                let ety = ty_arg
                    .map(|t| self.resolve_active_type_term(t))
                    .filter(|&t| t != TermId::ANY_TYPE)
                    .unwrap_or_else(|| {
                        crate::reflection::infer_value_type_basic(self.pool(), tid, val_arg)
                    });
                crate::reflection::check_object_write(self.pool().sym_str(key))?;
                entries.push((key, ety, val_arg));
                Ok(self
                    .pool()
                    .intern_term(tid, &TermKey::ValTypedRecord(&entries)))
            }
            "object_replace" => {
                // `(comptime T, Object, Integer, T) -> Object` or `(Object, Integer, T) -> Object`.
                let (ty_arg, obj_arg, idx_arg, val_arg) = if args.len() >= 4 {
                    (Some(args[0]), args[1], args[2], args[3])
                } else if args.len() == 3 {
                    (None, args[0], args[1], args[2])
                } else {
                    return Err(VmError::InvalidOperation(
                        "object_replace expects (T, Object, Integer, T)".into(),
                    ));
                };
                let rec_term = match self.pool().view(obj_arg) {
                    TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                    _ => obj_arg,
                };
                let (Some(mut entries), _) =
                    crate::reflection::extract_object_entries(self.pool(), tid, rec_term)
                else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_replace on {:?}", self.pool().view(rec_term)),
                    });
                };
                let idx = term_to_usize(self.pool(), idx_arg)?;
                if idx >= entries.len() {
                    return Err(VmError::IndexOutOfBounds {
                        index: idx as i128,
                        len: entries.len(),
                    });
                }
                let ety = ty_arg
                    .map(|t| self.resolve_active_type_term(t))
                    .filter(|&t| t != TermId::ANY_TYPE)
                    .unwrap_or_else(|| {
                        crate::reflection::infer_value_type_basic(self.pool(), tid, val_arg)
                    });
                crate::reflection::check_object_write(self.pool().sym_str(entries[idx].0))?;
                entries[idx].1 = ety;
                entries[idx].2 = val_arg;
                Ok(self
                    .pool()
                    .intern_term(tid, &TermKey::ValTypedRecord(&entries)))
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
                let (Some(mut entries), _) =
                    crate::reflection::extract_object_entries(self.pool(), tid, rec_term)
                else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_remove on {:?}", self.pool().view(rec_term)),
                    });
                };
                let idx = term_to_usize(self.pool(), idx_arg)?;
                if idx >= entries.len() {
                    return Err(VmError::IndexOutOfBounds {
                        index: idx as i128,
                        len: entries.len(),
                    });
                }
                entries.remove(idx);
                Ok(self
                    .pool()
                    .intern_term(tid, &TermKey::ValTypedRecord(&entries)))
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
                let (Some(entries), _) =
                    crate::reflection::extract_object_entries(self.pool(), tid, rec_term)
                else {
                    return Err(VmError::TypeMismatch {
                        expected: "Object",
                        detail: format!("object_slice on {:?}", self.pool().view(rec_term)),
                    });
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
                    .intern_term(tid, &TermKey::ValTypedRecord(&entries[start..end])))
            }
            "declaration_span" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                let (file_path, span) = crate::reflection::resolve_decl_span_info(self.host, subj);
                Ok(crate::reflection::make_source_span_term(
                    self.host, _result_ty, &file_path, span,
                ))
            }
            "comptime_field_entry" => {
                let [value, field, domain] = args else {
                    return Err(VmError::InvalidOperation(
                        "comptime_field_entry expects (value, Symbol, Type)".into(),
                    ));
                };
                self.comptime_field_entry(*value, *field, *domain)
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
                if fnames.len() != ftypes.len() {
                    return Err(VmError::InvalidOperation(
                        "inconsistent struct field packet".into(),
                    ));
                }
                let align = match args.get(3) {
                    Some(&arg) => u32::try_from(term_to_usize(self.pool(), arg)?)
                        .map_err(|_| VmError::IntegerOverflow)?,
                    None => 0,
                };
                let packed = match args.get(4).map(|&arg| self.pool().view(arg)) {
                    Some(TermData::ValBool(true)) => semantic_pool::PackedMode::Byte,
                    Some(TermData::ValBool(false)) | None => semantic_pool::PackedMode::None,
                    _ => {
                        return Err(VmError::InvalidOperation(
                            "invalid struct packing mode".into(),
                        ));
                    }
                };
                let mut fields = Vec::with_capacity(fnames.len());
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
                    packed,
                    align,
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
            "link_library" => {
                self.allow_memoize = false;
                if let Some(&arg0) = args.first()
                    && let TermData::ValString(s) | TermData::ValSymbol(s) = self.pool().view(arg0)
                {
                    let lib = self.pool().sym_str(s).to_string();
                    self.staged_synth.stage_link_library(lib);
                }
                Ok(TermId::VAL_UNIT)
            }
            "symbol_to_str" => {
                let s = args
                    .first()
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValSymbol(sym) | TermData::ValString(sym) => Some(sym),
                        _ => None,
                    })
                    .unwrap_or(SymId::EMPTY);
                Ok(self.pool().intern_term(tid, &TermKey::ValString(s)))
            }
            "str_to_symbol" => {
                let s = args
                    .first()
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValString(sym) | TermData::ValSymbol(sym) => Some(sym),
                        _ => None,
                    })
                    .unwrap_or(SymId::EMPTY);
                Ok(self.pool().intern_term(tid, &TermKey::ValSymbol(s)))
            }
            "int_to_str" => {
                let txt = args
                    .first()
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValInt(big) => big.to_i32().map(|n| n.to_string()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "0".to_string());
                let sym = self.pool().intern_sym(tid, &txt);
                Ok(self.pool().intern_term(tid, &TermKey::ValString(sym)))
            }
            "abi_fn_type" => {
                let ret = args.first().copied().unwrap_or(TermId::VOID);
                let mut arg_tys = Vec::new();
                if let Some(&t) = args.get(1) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut arg_tys)?;
                }
                let abi = args
                    .get(2)
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => {
                            semantic_pool::AbiKind::from_sym_str(self.pool().sym_str(s))
                        }
                        _ => None,
                    })
                    .unwrap_or(semantic_pool::AbiKind::C);
                let is_unsafe = args
                    .get(3)
                    .is_some_and(|&t| matches!(self.pool().view(t), TermData::ValBool(true)));
                let is_variadic = args
                    .get(4)
                    .is_some_and(|&t| matches!(self.pool().view(t), TermData::ValBool(true)));
                let params: SmallVec<[semantic_pool::ParamSpec; 8]> = arg_tys
                    .into_iter()
                    .map(|ty| semantic_pool::ParamSpec {
                        ty,
                        sort: semantic_pool::Sort::Runtime,
                    })
                    .collect();
                let mut inner = self.pool().intern_term(
                    tid,
                    &TermKey::Function {
                        params: &params,
                        result: ret,
                    },
                );
                if is_unsafe {
                    inner = self
                        .pool()
                        .intern_term(tid, &TermKey::UnsafeFunction(inner));
                }
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::AbiFunction {
                        abi,
                        variadic: is_variadic,
                        inner,
                    },
                ))
            }
            "reflect_callable" => {
                let raw = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::ReflectCallable,
                    raw,
                    _result_ty,
                )
            }
            "value_type" => {
                let v = args.first().copied().unwrap_or(TermId::VAL_UNIT);
                let ty = match self.pool().view(v) {
                    TermData::ValNominal { ty, .. } => ty,
                    TermData::ValBool(_) => TermId::BOOL,
                    TermData::ValChar(_) => TermId::CHAR,
                    TermData::ValString(_) => TermId::STR,
                    TermData::ValSymbol(_) => TermId::SYMBOL,
                    TermData::ValInt(_) => TermId::INTEGER,
                    TermData::ValDecimal(_) => TermId::FLOAT,
                    TermData::ValFloat16(_) => TermId::F16,
                    TermData::ValBFloat16(_) => TermId::BF16,
                    TermData::ValFloat32(_) => TermId::F32,
                    TermData::ValFloat64(_) => TermId::F64,
                    TermData::ValUnit => TermId::VOID,
                    TermData::ValRecord(_) => TermId::OBJECT,
                    _ if self.pool().sort(v) == semantic_pool::Sort::Type => TermId::TYPE,
                    _ => TermId::ANY_TYPE,
                };
                Ok(ty)
            }
            "value_as" => Ok(args.first().copied().unwrap_or(TermId::VAL_UNIT)),
            "build_impl" | "build_trait_impl" => {
                self.allow_memoize = false;
                let is_trait_impl = bname == "build_trait_impl";
                // None is an ownership/orphan failure. A well-owned batch can still
                // conflict with an earlier publication (Some(false)).
                let status = |pool: &semantic_pool::SemanticPool, value| {
                    pool.intern_term(
                        tid,
                        &TermKey::ValOptional {
                            ty: _result_ty,
                            value,
                        },
                    )
                };
                let target_ty = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                let (trait_ty, assoc_bindings, methods_arg_idx) = if is_trait_impl {
                    let tr_ty = args.get(1).copied().unwrap_or(TermId::ANY_TYPE);
                    if !self.staged_synth.owns_trait_impl(
                        self.pool(),
                        self.host.fcu(),
                        target_ty,
                        tr_ty,
                    ) {
                        return Ok(status(self.pool(), None));
                    }
                    let mut assocs: Vec<(SymId, TermId)> = Vec::new();
                    if let Some(&assoc_obj) = args.get(2) {
                        if let TermData::ValRecord(entries) = self.pool().view(assoc_obj) {
                            for (k, v) in entries {
                                assocs.push((k, v));
                            }
                        }
                    }
                    (Some(tr_ty), assocs, 3usize)
                } else {
                    if !self
                        .staged_synth
                        .owns_impl_target(self.pool(), self.host.fcu(), target_ty)
                    {
                        return Ok(status(self.pool(), None));
                    }
                    (None, Vec::new(), 1usize)
                };
                let sym_visibility = self.pool().intern_sym(tid, "visibility");
                let sym_stage = self.pool().intern_sym(tid, "stage");
                let mut method_vals = Vec::new();
                if let Some(&t) = args.get(methods_arg_idx) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut method_vals)?;
                }
                let sym_name = self.pool().intern_sym(tid, "name");
                let sym_is_inline = self.pool().intern_sym(tid, "is_inline");
                let sym_is_unsafe = self.pool().intern_sym(tid, "is_unsafe");
                let sym_abi = self.pool().intern_sym(tid, "abi");
                let sym_params = self.pool().intern_sym(tid, "params");
                let sym_return_type = self.pool().intern_sym(tid, "return_type");
                let sym_return_reach = self.pool().intern_sym(tid, "return_reach_params");
                let sym_error_row = self.pool().intern_sym(tid, "error_row");
                let sym_body_source = self.pool().intern_sym(tid, "body_source");
                let sym_is_variadic = self.pool().intern_sym(tid, "is_variadic");
                let sym_is_weak = self.pool().intern_sym(tid, "is_weak");
                let sym_link_name = self.pool().intern_sym(tid, "link_name");
                let sym_tb_names = self.pool().intern_sym(tid, "type_binding_names");
                let sym_tb_vals = self.pool().intern_sym(tid, "type_binding_values");
                let sym_param_type = self.pool().intern_sym(tid, "param_type");
                let sym_is_named_opt = self.pool().intern_sym(tid, "is_named_optional");
                let sym_default_src = self.pool().intern_sym(tid, "default_source");

                let mut staged_methods = Vec::with_capacity(method_vals.len());
                for mv in method_vals {
                    // Resolve enum labels instead of relying on declaration order.
                    let mut variant_field = |field| -> VmResult<SymId> {
                        let value = self.read_named_field_resolved(mv, field)?;
                        let TermData::ValNominal {
                            ty,
                            variant: Some(i),
                            ..
                        } = self.pool().view(value)
                        else {
                            return Err(VmError::InvalidOperation(
                                "malformed method metadata".into(),
                            ));
                        };
                        let TermData::Nominal { decl, .. } = self.pool().view(ty) else {
                            return Err(VmError::InvalidOperation(
                                "missing method metadata type".into(),
                            ));
                        };
                        self.resolve_variant_name(decl, i).ok_or_else(|| {
                            VmError::InvalidOperation("unknown method metadata variant".into())
                        })
                    };
                    let visibility = variant_field(sym_visibility)?;
                    let stage = variant_field(sym_stage)?;
                    let is_public = match self.pool().sym_str(visibility) {
                        "public" => true,
                        "package" => false,
                        _ => return Ok(status(self.pool(), Some(TermId::VAL_FALSE))),
                    };
                    let (is_comptime, is_pure) = match self.pool().sym_str(stage) {
                        "runtime_fn" => (false, false),
                        "comptime_fn" => (true, false),
                        "pure_comptime_fn" => (true, true),
                        _ => return Ok(status(self.pool(), Some(TermId::VAL_FALSE))),
                    };
                    let m_name = self
                        .read_named_field_resolved(mv, sym_name)
                        .ok()
                        .and_then(|t| match self.pool().view(t) {
                            TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                            _ => None,
                        })
                        .unwrap_or(SymId::EMPTY);
                    let is_inline = self
                        .read_named_field_resolved(mv, sym_is_inline)
                        .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
                    let is_unsafe = self
                        .read_named_field_resolved(mv, sym_is_unsafe)
                        .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
                    let is_variadic = self
                        .read_named_field_resolved(mv, sym_is_variadic)
                        .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
                    let is_weak = self
                        .read_named_field_resolved(mv, sym_is_weak)
                        .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
                    let abi = self
                        .read_named_field_resolved(mv, sym_abi)
                        .ok()
                        .and_then(|t| match self.pool().view(t) {
                            TermData::ValOptional {
                                value: Some(payload),
                                ..
                            } => match self.pool().view(payload) {
                                TermData::ValSymbol(s) | TermData::ValString(s) => {
                                    semantic_pool::AbiKind::from_sym_str(self.pool().sym_str(s))
                                }
                                _ => None,
                            },
                            TermData::ValSymbol(s) | TermData::ValString(s) => {
                                semantic_pool::AbiKind::from_sym_str(self.pool().sym_str(s))
                            }
                            _ => None,
                        });
                    let link_name = self
                        .read_named_field_resolved(mv, sym_link_name)
                        .ok()
                        .and_then(|t| match self.pool().view(t) {
                            TermData::ValOptional {
                                value: Some(payload),
                                ..
                            } => match self.pool().view(payload) {
                                TermData::ValString(s) | TermData::ValSymbol(s) => {
                                    Some(self.pool().sym_str(s).to_string())
                                }
                                _ => None,
                            },
                            TermData::ValString(s) => Some(self.pool().sym_str(s).to_string()),
                            _ => None,
                        });
                    let return_type = self
                        .read_named_field_resolved(mv, sym_return_type)
                        .unwrap_or(TermId::VOID);
                    let error_row = self
                        .read_named_field_resolved(mv, sym_error_row)
                        .ok()
                        .and_then(|t| match self.pool().view(t) {
                            TermData::ValOptional {
                                value: Some(payload),
                                ..
                            } => Some(payload),
                            TermData::ValOptional { value: None, .. } => None,
                            _ if self.pool().sort(t) == semantic_pool::Sort::Type => Some(t),
                            _ => None,
                        });
                    let body_source = self
                        .read_named_field_resolved(mv, sym_body_source)
                        .ok()
                        .and_then(|t| match self.pool().view(t) {
                            TermData::ValOptional {
                                value: Some(payload),
                                ..
                            } => match self.pool().view(payload) {
                                TermData::ValString(s) => Some(self.pool().sym_str(s).to_string()),
                                _ => None,
                            },
                            TermData::ValString(s) => Some(self.pool().sym_str(s).to_string()),
                            _ => None,
                        });
                    let mut raw_params = Vec::new();
                    if let Ok(plist) = self.read_named_field_resolved(mv, sym_params) {
                        crate::reflection::flatten_list_term(self.pool(), plist, &mut raw_params)?;
                    }
                    let mut params = Vec::with_capacity(raw_params.len());
                    let mut param_defaults = Vec::with_capacity(raw_params.len());
                    for pv in raw_params {
                        let pn = self
                            .read_named_field_resolved(pv, sym_name)
                            .ok()
                            .and_then(|t| match self.pool().view(t) {
                                TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                                _ => None,
                            })
                            .unwrap_or(SymId::EMPTY);
                        let pt = self
                            .read_named_field_resolved(pv, sym_param_type)
                            .unwrap_or(TermId::ANY_TYPE);
                        let is_named = self
                            .read_named_field_resolved(pv, sym_is_named_opt)
                            .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
                        let def_src = self
                            .read_named_field_resolved(pv, sym_default_src)
                            .ok()
                            .and_then(|t| match self.pool().view(t) {
                                TermData::ValOptional {
                                    value: Some(payload),
                                    ..
                                } => match self.pool().view(payload) {
                                    TermData::ValString(s) => {
                                        Some(self.pool().sym_str(s).to_string())
                                    }
                                    _ => None,
                                },
                                TermData::ValString(s) => Some(self.pool().sym_str(s).to_string()),
                                _ => None,
                            });
                        params.push((pn, pt));
                        param_defaults.push((is_named, def_src));
                    }
                    let mut raw_reach = Vec::new();
                    if let Ok(rlist) = self.read_named_field_resolved(mv, sym_return_reach) {
                        crate::reflection::flatten_list_term(self.pool(), rlist, &mut raw_reach)?;
                    }
                    let mut return_reach_slots = Vec::with_capacity(raw_reach.len());
                    for rv in raw_reach {
                        let Some(rsym) = (match self.pool().view(rv) {
                            TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                            _ => None,
                        }) else {
                            return Ok(status(self.pool(), Some(TermId::VAL_FALSE)));
                        };
                        let Some(slot) = params.iter().position(|&(pn, _)| pn == rsym) else {
                            return Ok(status(self.pool(), Some(TermId::VAL_FALSE)));
                        };
                        return_reach_slots.push(slot as u32);
                    }
                    let mut tb_names = Vec::new();
                    if let Ok(nl) = self.read_named_field_resolved(mv, sym_tb_names) {
                        crate::reflection::flatten_list_term(self.pool(), nl, &mut tb_names)?;
                    }
                    let mut tb_vals = Vec::new();
                    if let Ok(vl) = self.read_named_field_resolved(mv, sym_tb_vals) {
                        crate::reflection::flatten_list_term(self.pool(), vl, &mut tb_vals)?;
                    }
                    let mut type_bindings = Vec::with_capacity(tb_names.len().min(tb_vals.len()));
                    for (&bn, &bv) in tb_names.iter().zip(tb_vals.iter()) {
                        if let TermData::ValSymbol(s) | TermData::ValString(s) =
                            self.pool().view(bn)
                        {
                            type_bindings.push((s, bv));
                        }
                    }
                    staged_methods.push(crate::synth::StagedMethodDef {
                        name: m_name,
                        is_public,
                        is_comptime,
                        is_pure,
                        is_unsafe,
                        is_inline,
                        is_variadic,
                        is_weak,
                        abi,
                        link_name,
                        params,
                        param_defaults,
                        return_type,
                        return_reach_slots,
                        error_row,
                        body_source,
                        type_bindings,
                    });
                }
                if let Some(tr_ty) = trait_ty
                    && let Some(trait_decl) =
                        crate::synth::extract_trait_decl(self.pool(), self.host.fcu(), tr_ty)
                {
                    if !crate::synth::is_staged_decl(trait_decl) {
                        let _ = self.host.ensure_trait_header(trait_decl);
                    }
                    // Prewarm nominal headers & protocol impl buckets (`Copy`/`Drop`/`Linear`/
                    // `trait_decl`) for the target type and its fields so `stage_impl` sees
                    // source-declared impls even during early `ConstEval` (#0216).
                    let mut prewarm_traits: smallvec::SmallVec<[DeclId; 5]> =
                        smallvec::smallvec![trait_decl];
                    if let Some(fcu) = self.host.fcu() {
                        for pt in [
                            fcu.protocols.copy_trait,
                            fcu.protocols.drop_trait,
                            fcu.protocols.linear_trait,
                            fcu.protocols.clone_trait,
                        ]
                        .into_iter()
                        .flatten()
                        {
                            if !prewarm_traits.contains(&pt) {
                                prewarm_traits.push(pt);
                            }
                        }
                    }
                    let mut worklist: smallvec::SmallVec<[TermId; 8]> =
                        smallvec::smallvec![target_ty];
                    let mut seen: smallvec::SmallVec<[TermId; 8]> = smallvec::SmallVec::new();
                    while let Some(cur_ty) = worklist.pop() {
                        if seen.len() >= 16 || seen.contains(&cur_ty) {
                            continue;
                        }
                        seen.push(cur_ty);
                        if let Some(head) =
                            crate::synth::type_head_of_committed_term(self.pool(), cur_ty)
                        {
                            for &tr in &prewarm_traits {
                                if !crate::synth::is_staged_decl(tr) {
                                    let _ = self.host.ensure_impl_bucket(tr, head);
                                }
                            }
                        }
                        if let TermData::Nominal { decl, args } = self.pool().view(cur_ty)
                            && !crate::synth::is_staged_decl(decl)
                        {
                            let arg_vec: smallvec::SmallVec<[TermId; 4]> =
                                args.into_iter().collect();
                            if let Ok(hdr) = self.host.ensure_nominal_header(decl) {
                                let (field_words, variant_words): (Vec<u32>, Vec<u32>) = self
                                    .host
                                    .fcu()
                                    .map(|f| {
                                        (
                                            f.pool.extra_slice(hdr.fields).to_vec(),
                                            f.pool.extra_slice(hdr.variants).to_vec(),
                                        )
                                    })
                                    .unwrap_or_default();
                                let mut push_field_ty = |raw_ft: TermId| {
                                    let ft = match self.pool().view(raw_ft) {
                                        TermData::Bound { index, .. } => {
                                            arg_vec.get(index as usize).copied().unwrap_or(raw_ft)
                                        }
                                        _ => raw_ft,
                                    };
                                    worklist.push(ft);
                                };
                                for w in field_words.chunks_exact(2) {
                                    push_field_ty(TermId(w[1]));
                                }
                                if !variant_words.is_empty() {
                                    let count = variant_words[0] as usize;
                                    let mut cursor = 1usize;
                                    for _ in 0..count {
                                        if cursor + 3 > variant_words.len() {
                                            break;
                                        }
                                        let fcount = variant_words[cursor + 2] as usize;
                                        cursor += 3;
                                        for _ in 0..fcount {
                                            if cursor + 2 > variant_words.len() {
                                                break;
                                            }
                                            push_field_ty(TermId(variant_words[cursor + 1]));
                                            cursor += 2;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                let max_synth = self.budget.max_synth_defs;
                let result = self.staged_synth.stage_impl(
                    self.host.pool(),
                    self.host.fcu(),
                    target_ty,
                    trait_ty,
                    assoc_bindings,
                    staged_methods,
                    max_synth,
                )?;
                Ok(status(
                    self.pool(),
                    Some(if result.is_some() {
                        TermId::VAL_TRUE
                    } else {
                        TermId::VAL_FALSE
                    }),
                ))
            }
            "build_enum_paths" => {
                self.allow_memoize = false;
                let name = args
                    .first()
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                        _ => None,
                    })
                    .unwrap_or(SymId::EMPTY);
                let mut path_lists = Vec::new();
                if let Some(&t) = args.get(2) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut path_lists)?;
                }
                let mut shape_terms = Vec::new();
                if let Some(&t) = args.get(3) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut shape_terms)?;
                }
                let mut fname_lists = Vec::new();
                if let Some(&t) = args.get(4) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut fname_lists)?;
                }
                let mut ftype_lists = Vec::new();
                if let Some(&t) = args.get(5) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut ftype_lists)?;
                }
                let mut variants = Vec::with_capacity(path_lists.len());
                for (vi, &path_t) in path_lists.iter().enumerate() {
                    let vname = match self.pool().view(path_t) {
                        TermData::ValSymbol(sym) | TermData::ValString(sym) => sym,
                        _ => {
                            let mut segs = Vec::new();
                            crate::reflection::flatten_list_term(self.pool(), path_t, &mut segs)?;
                            segs.last()
                                .and_then(|&s| match self.pool().view(s) {
                                    TermData::ValSymbol(sym) | TermData::ValString(sym) => {
                                        Some(sym)
                                    }
                                    _ => None,
                                })
                                .unwrap_or(SymId::EMPTY)
                        }
                    };
                    let shape = shape_terms
                        .get(vi)
                        .and_then(|&st| match self.pool().view(st) {
                            TermData::ValSymbol(sym) | TermData::ValString(sym) => {
                                match self.pool().sym_str(sym) {
                                    "tuple" => Some(semantic_pool::VariantShape::Tuple),
                                    "struct" => Some(semantic_pool::VariantShape::Struct),
                                    _ => Some(semantic_pool::VariantShape::Unit),
                                }
                            }
                            _ => None,
                        })
                        .unwrap_or(semantic_pool::VariantShape::Unit);
                    let mut v_fnames = Vec::new();
                    if let Some(&fnl) = fname_lists.get(vi) {
                        if matches!(
                            self.pool().view(fnl),
                            TermData::ValSymbol(_) | TermData::ValString(_)
                        ) {
                            v_fnames.push(fnl);
                        } else {
                            let _ = crate::reflection::flatten_list_term(
                                self.pool(),
                                fnl,
                                &mut v_fnames,
                            );
                        }
                    }
                    let mut v_ftypes = Vec::new();
                    if let Some(&ftl) = ftype_lists.get(vi) {
                        if matches!(
                            self.pool().view(ftl),
                            TermData::ValListConcat { .. }
                                | TermData::ValTuple(_)
                                | TermData::ValNominal { .. }
                        ) {
                            let _ = crate::reflection::flatten_list_term(
                                self.pool(),
                                ftl,
                                &mut v_ftypes,
                            );
                        } else {
                            v_ftypes.push(ftl);
                        }
                    }
                    let mut fields = SmallVec::with_capacity(v_ftypes.len());
                    for (fi, &ft) in v_ftypes.iter().enumerate() {
                        let fsym = v_fnames
                            .get(fi)
                            .and_then(|&fn_t| match self.pool().view(fn_t) {
                                TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                                _ => None,
                            })
                            .unwrap_or(SymId::EMPTY);
                        fields.push(crate::synth::SynthFieldSpec { name: fsym, ty: ft });
                    }
                    variants.push(crate::synth::SynthVariantSpec {
                        name: vname,
                        shape,
                        fields,
                    });
                }
                if variants.is_empty() {
                    return Err(VmError::SynthError(
                        "enum must declare at least one variant".into(),
                    ));
                }
                let max_synth = self.budget.max_synth_defs;
                let staged_decl = self.staged_synth.stage_enum(
                    self.host.pool(),
                    name,
                    variants,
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
            "build_union" => {
                self.allow_memoize = false;
                if !self.host.allows_item_synthesis() {
                    return Err(VmError::PhaseMismatch {
                        op: "build_union",
                        detail: "meta.definitions item builders cannot be invoked outside comptime item-generation phase",
                    });
                }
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
                if fnames.len() != ftypes.len() || fnames.is_empty() {
                    return Err(VmError::SynthError(
                        "union requires at least one field with aligned names and types".into(),
                    ));
                }
                let is_c_abi = args
                    .get(3)
                    .is_some_and(|&t| matches!(self.pool().view(t), TermData::ValBool(true)));
                let mut fields = Vec::with_capacity(fnames.len());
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
                let staged_decl = self.staged_synth.stage_union(
                    self.host.pool(),
                    name,
                    fields,
                    is_c_abi,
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
            "build_trait" => {
                self.allow_memoize = false;
                if !self.host.allows_item_synthesis() {
                    return Err(VmError::PhaseMismatch {
                        op: "build_trait",
                        detail: "meta.definitions item builders cannot be invoked outside comptime item-generation phase",
                    });
                }
                let name = args
                    .first()
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                        _ => None,
                    })
                    .unwrap_or(SymId::EMPTY);
                let is_pure_comptime = args
                    .get(1)
                    .is_some_and(|&t| matches!(self.pool().view(t), TermData::ValBool(true)));
                let mut supertraits = Vec::new();
                if let Some(&t) = args.get(2) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut supertraits)?;
                }
                let mut raw_assocs = Vec::new();
                if let Some(&t) = args.get(3) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut raw_assocs)?;
                }
                let sym_name = self.pool().intern_sym(tid, "name");
                let sym_is_type = self.pool().intern_sym(tid, "is_type");
                let sym_item_type = self.pool().intern_sym(tid, "item_type");
                let mut assoc_items = Vec::with_capacity(raw_assocs.len());
                for av in raw_assocs {
                    let aname = self
                        .read_named_field_resolved(av, sym_name)
                        .ok()
                        .and_then(|t| match self.pool().view(t) {
                            TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                            _ => None,
                        })
                        .unwrap_or(SymId::EMPTY);
                    let is_type = self
                        .read_named_field_resolved(av, sym_is_type)
                        .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
                    let item_type = self
                        .read_named_field_resolved(av, sym_item_type)
                        .ok()
                        .and_then(|t| match self.pool().view(t) {
                            TermData::ValOptional {
                                value: Some(payload),
                                ..
                            } => Some(payload),
                            TermData::ValOptional { value: None, .. } => None,
                            _ if self.pool().sort(t) == semantic_pool::Sort::Type => Some(t),
                            _ => None,
                        });
                    assoc_items.push(crate::synth::StagedTraitAssocSpec {
                        name: aname,
                        is_type,
                        item_type: item_type.map_or(semantic_pool::OptTermId::NONE, |t| t.some()),
                    });
                }
                let mut raw_methods = Vec::new();
                if let Some(&t) = args.get(4) {
                    crate::reflection::flatten_list_term(self.pool(), t, &mut raw_methods)?;
                }
                let mut methods = Vec::with_capacity(raw_methods.len());
                for mv in raw_methods {
                    let Some(md) = self.parse_staged_method_def(mv)? else {
                        return Err(VmError::SynthError(
                            "malformed method specification in TraitBuilder.Build".into(),
                        ));
                    };
                    methods.push(md);
                }
                let max_synth = self.budget.max_synth_defs;
                let staged_decl = self.staged_synth.stage_trait(
                    self.host.pool(),
                    name,
                    is_pure_comptime,
                    supertraits,
                    assoc_items,
                    methods,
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
            "build_function" => {
                self.allow_memoize = false;
                if !self.host.allows_item_synthesis() {
                    return Err(VmError::PhaseMismatch {
                        op: "build_function",
                        detail: "meta.definitions item builders cannot be invoked outside comptime item-generation phase",
                    });
                }
                let mv = args.first().copied().unwrap_or(TermId::VAL_UNIT);
                let Some(method) = self.parse_staged_method_def(mv)? else {
                    return Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValOptional {
                            ty: _result_ty,
                            value: None,
                        },
                    ));
                };
                let fn_name = method.name;
                let max_synth = self.budget.max_synth_defs;
                let staged =
                    self.staged_synth
                        .stage_function(self.host.pool(), method, max_synth)?;
                if staged.is_none() {
                    return Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValOptional {
                            ty: _result_ty,
                            value: None,
                        },
                    ));
                }
                let path_sym = self.pool().intern_term(tid, &TermKey::ValSymbol(fn_name));
                let inner_ty = match self.pool().view(_result_ty) {
                    TermData::Optional(inner) => inner,
                    _ => _result_ty,
                };
                let path_list = self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: inner_ty,
                        parts: &[path_sym],
                    },
                );
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: Some(path_list),
                    },
                ))
            }
            "build_type_alias" => {
                self.allow_memoize = false;
                if !self.host.allows_item_synthesis() {
                    return Err(VmError::PhaseMismatch {
                        op: "build_type_alias",
                        detail: "meta.definitions item builders cannot be invoked outside comptime item-generation phase",
                    });
                }
                let name = args
                    .first()
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                        _ => None,
                    })
                    .unwrap_or(SymId::EMPTY);
                let target_ty = args.get(1).copied().unwrap_or(TermId::VOID);
                let is_public = args
                    .get(2)
                    .is_some_and(|&t| matches!(self.pool().view(t), TermData::ValBool(true)));
                let max_synth = self.budget.max_synth_defs;
                let staged = self.staged_synth.stage_type_alias(
                    self.host.pool(),
                    name,
                    target_ty,
                    is_public,
                    max_synth,
                )?;
                if staged.is_none() {
                    return Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValOptional {
                            ty: _result_ty,
                            value: None,
                        },
                    ));
                }
                let path_sym = self.pool().intern_term(tid, &TermKey::ValSymbol(name));
                let inner_ty = match self.pool().view(_result_ty) {
                    TermData::Optional(inner) => inner,
                    _ => _result_ty,
                };
                let path_list = self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: inner_ty,
                        parts: &[path_sym],
                    },
                );
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: Some(path_list),
                    },
                ))
            }
            "build_module" => {
                self.allow_memoize = false;
                if !self.host.allows_item_synthesis() {
                    return Err(VmError::PhaseMismatch {
                        op: "build_module",
                        detail: "meta.definitions item builders cannot be invoked outside comptime item-generation phase",
                    });
                }
                let name = args
                    .first()
                    .and_then(|&t| match self.pool().view(t) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                        _ => None,
                    })
                    .unwrap_or(SymId::EMPTY);
                let is_public = args
                    .get(1)
                    .is_some_and(|&t| matches!(self.pool().view(t), TermData::ValBool(true)));
                let extract_paths = |pool: &semantic_pool::SemanticPool,
                                     arg_opt: Option<&TermId>|
                 -> VmResult<Vec<Vec<SymId>>> {
                    let mut raw_lists = Vec::new();
                    if let Some(&t) = arg_opt {
                        crate::reflection::flatten_list_term(pool, t, &mut raw_lists)?;
                    }
                    let mut out = Vec::with_capacity(raw_lists.len());
                    for pl in raw_lists {
                        let mut seg_terms = Vec::new();
                        crate::reflection::flatten_list_term(pool, pl, &mut seg_terms)?;
                        let segs: Vec<SymId> = seg_terms
                            .into_iter()
                            .filter_map(|st| match pool.view(st) {
                                TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                                _ => None,
                            })
                            .collect();
                        out.push(segs);
                    }
                    Ok(out)
                };
                let item_paths = extract_paths(self.pool(), args.get(2))?;
                let submodule_paths = extract_paths(self.pool(), args.get(3))?;
                let max_synth = self.budget.max_synth_defs;
                let staged = self.staged_synth.stage_module(
                    self.host.pool(),
                    name,
                    is_public,
                    item_paths,
                    submodule_paths,
                    max_synth,
                )?;
                if staged.is_none() {
                    return Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValOptional {
                            ty: _result_ty,
                            value: None,
                        },
                    ));
                }
                let path_sym = self.pool().intern_term(tid, &TermKey::ValSymbol(name));
                let inner_ty = match self.pool().view(_result_ty) {
                    TermData::Optional(inner) => inner,
                    _ => _result_ty,
                };
                let path_list = self.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: inner_ty,
                        parts: &[path_sym],
                    },
                );
                Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: _result_ty,
                        value: Some(path_list),
                    },
                ))
            }
            "iir_verify_handle" => self.eval_iir_verify_handle(args),
            "iir_func_symbol" => self.eval_iir_func_symbol(args, _result_ty),
            "iir_func_param_names" => self.eval_iir_func_param_names(args, _result_ty),
            "iir_func_param_types" => self.eval_iir_func_param_types(args, _result_ty),
            "iir_func_return_type" => self.eval_iir_func_return_type(args, _result_ty),
            "iir_func_op_count" => self.eval_iir_func_op_count(args, _result_ty),
            "iir_func_block_count" => self.eval_iir_func_block_count(args, _result_ty),
            "iir_func_body_sexpr" => self.eval_iir_func_body_sexpr(args, _result_ty),
            "iir_emit_artifact" => self.eval_iir_emit_artifact(args),
            "meta_runtime_encode_flat" => self.eval_meta_runtime_encode_flat(args),
            "meta_runtime_decode_flat" => self.eval_meta_runtime_decode_flat(args),
            "meta_runtime_cache_key" => self.eval_meta_runtime_cache_key(args),
            "meta_runtime_invoke_command" => self.eval_meta_runtime_invoke_command(args),
            "meta_runtime_invoke_fn" => self.eval_meta_runtime_invoke_fn(args),
            "meta_runtime_invoke_pipeline" => self.eval_meta_runtime_invoke_pipeline(args),
            "meta_runtime_invoke_pipeline_tool" => {
                self.eval_meta_runtime_invoke_pipeline_tool(args)
            }
            "type_name" => {
                let subj = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                crate::reflection::eval_reflect_unary(
                    self.host,
                    self.staged_synth,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    body_ir::ReflectUnaryOp::TypeName,
                    subj,
                    _result_ty,
                )
            }
            _ => Err(VmError::InvalidOperation(format!(
                "unknown named builtin intrinsic .{bname}'builtin"
            ))),
        }
    }

    /// Parse a `meta.definitions.FunctionBuilder` nominal value into a [`crate::synth::StagedMethodDef`].
    fn parse_staged_method_def(
        &mut self,
        mv: TermId,
    ) -> VmResult<Option<crate::synth::StagedMethodDef>> {
        let tid = self.host.tid();
        let sym_visibility = self.pool().intern_sym(tid, "visibility");
        let sym_stage = self.pool().intern_sym(tid, "stage");
        let sym_name = self.pool().intern_sym(tid, "name");
        let sym_is_inline = self.pool().intern_sym(tid, "is_inline");
        let sym_is_unsafe = self.pool().intern_sym(tid, "is_unsafe");
        let sym_abi = self.pool().intern_sym(tid, "abi");
        let sym_params = self.pool().intern_sym(tid, "params");
        let sym_return_type = self.pool().intern_sym(tid, "return_type");
        let sym_return_reach = self.pool().intern_sym(tid, "return_reach_params");
        let sym_error_row = self.pool().intern_sym(tid, "error_row");
        let sym_body_source = self.pool().intern_sym(tid, "body_source");
        let sym_is_variadic = self.pool().intern_sym(tid, "is_variadic");
        let sym_is_weak = self.pool().intern_sym(tid, "is_weak");
        let sym_link_name = self.pool().intern_sym(tid, "link_name");
        let sym_tb_names = self.pool().intern_sym(tid, "type_binding_names");
        let sym_tb_vals = self.pool().intern_sym(tid, "type_binding_values");
        let sym_param_type = self.pool().intern_sym(tid, "param_type");
        let sym_is_named_opt = self.pool().intern_sym(tid, "is_named_optional");
        let sym_default_src = self.pool().intern_sym(tid, "default_source");

        let mut variant_field = |field| -> VmResult<SymId> {
            let value = self.read_named_field_resolved(mv, field)?;
            let TermData::ValNominal {
                ty,
                variant: Some(i),
                ..
            } = self.pool().view(value)
            else {
                return Err(VmError::InvalidOperation(
                    "malformed method metadata".into(),
                ));
            };
            let TermData::Nominal { decl, .. } = self.pool().view(ty) else {
                return Err(VmError::InvalidOperation(
                    "missing method metadata type".into(),
                ));
            };
            self.resolve_variant_name(decl, i)
                .ok_or_else(|| VmError::InvalidOperation("unknown method metadata variant".into()))
        };
        let visibility = variant_field(sym_visibility)?;
        let stage = variant_field(sym_stage)?;
        let is_public = match self.pool().sym_str(visibility) {
            "public" => true,
            "package" => false,
            _ => return Ok(None),
        };
        let (is_comptime, is_pure) = match self.pool().sym_str(stage) {
            "runtime_fn" => (false, false),
            "comptime_fn" => (true, false),
            "pure_comptime_fn" => (true, true),
            _ => return Ok(None),
        };
        let m_name = self
            .read_named_field_resolved(mv, sym_name)
            .ok()
            .and_then(|t| match self.pool().view(t) {
                TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                _ => None,
            })
            .unwrap_or(SymId::EMPTY);
        let is_inline = self
            .read_named_field_resolved(mv, sym_is_inline)
            .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
        let is_unsafe = self
            .read_named_field_resolved(mv, sym_is_unsafe)
            .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
        let is_variadic = self
            .read_named_field_resolved(mv, sym_is_variadic)
            .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
        let is_weak = self
            .read_named_field_resolved(mv, sym_is_weak)
            .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
        let abi = self
            .read_named_field_resolved(mv, sym_abi)
            .ok()
            .and_then(|t| match self.pool().view(t) {
                TermData::ValOptional {
                    value: Some(payload),
                    ..
                } => match self.pool().view(payload) {
                    TermData::ValSymbol(s) | TermData::ValString(s) => {
                        semantic_pool::AbiKind::from_sym_str(self.pool().sym_str(s))
                    }
                    _ => None,
                },
                TermData::ValSymbol(s) | TermData::ValString(s) => {
                    semantic_pool::AbiKind::from_sym_str(self.pool().sym_str(s))
                }
                _ => None,
            });
        let link_name = self
            .read_named_field_resolved(mv, sym_link_name)
            .ok()
            .and_then(|t| match self.pool().view(t) {
                TermData::ValOptional {
                    value: Some(payload),
                    ..
                } => match self.pool().view(payload) {
                    TermData::ValString(s) | TermData::ValSymbol(s) => {
                        Some(self.pool().sym_str(s).to_string())
                    }
                    _ => None,
                },
                TermData::ValString(s) => Some(self.pool().sym_str(s).to_string()),
                _ => None,
            });
        let return_type = self
            .read_named_field_resolved(mv, sym_return_type)
            .unwrap_or(TermId::VOID);
        let error_row = self
            .read_named_field_resolved(mv, sym_error_row)
            .ok()
            .and_then(|t| match self.pool().view(t) {
                TermData::ValOptional {
                    value: Some(payload),
                    ..
                } => Some(payload),
                TermData::ValOptional { value: None, .. } => None,
                _ if self.pool().sort(t) == semantic_pool::Sort::Type => Some(t),
                _ => None,
            });
        let body_source = self
            .read_named_field_resolved(mv, sym_body_source)
            .ok()
            .and_then(|t| match self.pool().view(t) {
                TermData::ValOptional {
                    value: Some(payload),
                    ..
                } => match self.pool().view(payload) {
                    TermData::ValString(s) => Some(self.pool().sym_str(s).to_string()),
                    _ => None,
                },
                TermData::ValString(s) => Some(self.pool().sym_str(s).to_string()),
                _ => None,
            });
        let mut raw_params = Vec::new();
        if let Ok(plist) = self.read_named_field_resolved(mv, sym_params) {
            crate::reflection::flatten_list_term(self.pool(), plist, &mut raw_params)?;
        }
        let mut params = Vec::with_capacity(raw_params.len());
        let mut param_defaults = Vec::with_capacity(raw_params.len());
        for pv in raw_params {
            let pn = self
                .read_named_field_resolved(pv, sym_name)
                .ok()
                .and_then(|t| match self.pool().view(t) {
                    TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                    _ => None,
                })
                .unwrap_or(SymId::EMPTY);
            let pt = self
                .read_named_field_resolved(pv, sym_param_type)
                .unwrap_or(TermId::ANY_TYPE);
            let is_named = self
                .read_named_field_resolved(pv, sym_is_named_opt)
                .is_ok_and(|t| matches!(self.pool().view(t), TermData::ValBool(true)));
            let def_src = self
                .read_named_field_resolved(pv, sym_default_src)
                .ok()
                .and_then(|t| match self.pool().view(t) {
                    TermData::ValOptional {
                        value: Some(payload),
                        ..
                    } => match self.pool().view(payload) {
                        TermData::ValString(s) => Some(self.pool().sym_str(s).to_string()),
                        _ => None,
                    },
                    TermData::ValString(s) => Some(self.pool().sym_str(s).to_string()),
                    _ => None,
                });
            params.push((pn, pt));
            param_defaults.push((is_named, def_src));
        }
        let mut raw_reach = Vec::new();
        if let Ok(rlist) = self.read_named_field_resolved(mv, sym_return_reach) {
            crate::reflection::flatten_list_term(self.pool(), rlist, &mut raw_reach)?;
        }
        let mut return_reach_slots = Vec::with_capacity(raw_reach.len());
        for rv in raw_reach {
            let Some(rsym) = (match self.pool().view(rv) {
                TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                _ => None,
            }) else {
                return Ok(None);
            };
            let Some(slot) = params.iter().position(|&(pn, _)| pn == rsym) else {
                return Ok(None);
            };
            return_reach_slots.push(slot as u32);
        }
        let mut tb_names = Vec::new();
        if let Ok(nl) = self.read_named_field_resolved(mv, sym_tb_names) {
            crate::reflection::flatten_list_term(self.pool(), nl, &mut tb_names)?;
        }
        let mut tb_vals = Vec::new();
        if let Ok(vl) = self.read_named_field_resolved(mv, sym_tb_vals) {
            crate::reflection::flatten_list_term(self.pool(), vl, &mut tb_vals)?;
        }
        let mut type_bindings = Vec::with_capacity(tb_names.len().min(tb_vals.len()));
        for (&bn, &bv) in tb_names.iter().zip(tb_vals.iter()) {
            if let TermData::ValSymbol(s) | TermData::ValString(s) = self.pool().view(bn) {
                type_bindings.push((s, bv));
            }
        }
        Ok(Some(crate::synth::StagedMethodDef {
            name: m_name,
            is_public,
            is_comptime,
            is_pure,
            is_unsafe,
            is_inline,
            is_variadic,
            is_weak,
            abi,
            link_name,
            params,
            param_defaults,
            return_type,
            return_reach_slots,
            error_row,
            body_source,
            type_bindings,
        }))
    }

    fn eval_match_arms_or_plan(
        &mut self,
        body: &Arc<BodyIr>,
        scrutinee: TermId,
        match_plan: body_ir::MatchPlanIdx,
        arms: &[MatchArmRef],
    ) -> VmResult<EvalFlow> {
        // A DAG leaf is a candidate, never a source of local identities.
        // Recheck it before installing bindings. A disagreement must not
        // commit partial bindings or execute an unmatched arm.
        let candidate = if !match_plan.is_none()
            && let Some(plan) = body.match_plans.get(match_plan.index())
            && !arms
                .iter()
                .any(|a| !a.guard.is_none() || pat_contains_guard_or_then(body, a.pattern))
        {
            eval_match_plan_dag(
                self.host,
                self.staged_synth,
                &mut self.budget,
                plan.as_ref(),
                scrutinee,
            )?
            .and_then(|index| arms.get(index as usize))
        } else {
            None
        };

        // Guarded matches always run in source order. For an unguarded
        // mismatch, discard partial bindings before trying the source arms.
        for arm in candidate.into_iter().chain(arms) {
            let mut bindings: SmallVec<[(LocalIdx, TermId); 8]> = SmallVec::new();
            if !arm.pattern.is_none()
                && !self.match_pat_in_body(body, arm.pattern, scrutinee, &mut bindings)?
            {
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

    pub(crate) fn validate_pattern_enum_variant_fields(
        &mut self,
        decl: semantic_pool::OptDeclId,
        index: u32,
        vals: &[ComptimeVal],
    ) -> VmResult<()> {
        let Some(d) = decl.get() else {
            return Ok(());
        };
        let Some(pe) = self
            .host
            .fcu()
            .and_then(|f| f.pattern_enums.read().get(&d).cloned())
        else {
            return Ok(());
        };
        let Some(vspec) = pe.variants.get(index as usize) else {
            return Ok(());
        };
        let is_whole_value = vspec.fields.len() == 1
            && vspec.fields[0].bit_start == 0
            && vspec.fields[0].bit_width == pe.bit_width;
        if vspec.ranges.is_empty() && !(is_whole_value && vspec.fixed_mask != 0) {
            return Ok(());
        }
        let mut acc = if is_whole_value { 0 } else { vspec.fixed_value };
        for (fi, &fv) in vals.iter().enumerate() {
            if let Some(fspec) = vspec.fields.get(fi)
                && let Some((fw, fbits)) = self.pack_val_bits_lsb(fv, fspec.ty)?
            {
                let w = fspec.bit_width.min(fw);
                let mask = if w >= 128 {
                    u128::MAX
                } else {
                    (1u128 << w) - 1
                };
                if fspec.bit_start < 128 {
                    acc |= (fbits & mask) << fspec.bit_start;
                }
            }
        }
        if !vspec.matches_bits(acc) {
            return Err(VmError::InvalidOperation(format!(
                "pattern enum variant payload `{acc}` is outside the variant's allowed encoding"
            )));
        }
        Ok(())
    }

    fn pack_val_bits_lsb(&mut self, val: ComptimeVal, ty: TermId) -> VmResult<Option<(u32, u128)>> {
        let term = self.freeze_to_term(val, FreezeMode::MaterializeClosed)?;
        let pool = self.host.pool();
        match pool.view(term) {
            TermData::ValBool(b) => Ok(Some((1, u128::from(b)))),
            TermData::ValChar(c) => Ok(Some((32, u128::from(c as u32)))),
            TermData::ValFloat16(bits) => Ok(Some((16, u128::from(bits)))),
            TermData::ValBFloat16(bits) => Ok(Some((16, u128::from(bits)))),
            TermData::ValFloat32(bits) => Ok(Some((32, u128::from(bits)))),
            TermData::ValFloat64(bits) => Ok(Some((64, u128::from(bits)))),
            TermData::ValBitVec(bv) => {
                let mut acc = 0u128;
                for (i, &w) in bv.words.iter().take(4).enumerate() {
                    acc |= u128::from(w) << (i * 32);
                }
                Ok(Some((bv.width, acc)))
            }
            TermData::ValInt(bi) => {
                let w = match pool.view(ty) {
                    TermData::Primitive(Primitive::I8 | Primitive::U8) => 8,
                    TermData::Primitive(Primitive::I16 | Primitive::U16) => 16,
                    TermData::Primitive(Primitive::I32 | Primitive::U32) => 32,
                    TermData::Primitive(Primitive::I64 | Primitive::U64) => 64,
                    TermData::Primitive(Primitive::I128 | Primitive::U128) => 128,
                    TermData::Primitive(Primitive::Isize | Primitive::Usize) => {
                        self.target_sensitive = true;
                        self.host.target_data().pointer_bits() as u32
                    }
                    TermData::Primitive(Primitive::BitVec(bw)) => bw,
                    TermData::Primitive(Primitive::SizedInt { width, .. }) => width.into(),
                    _ => return Ok(None),
                };
                let mut mag = 0u128;
                for (i, &l) in bi.limbs.iter().take(4).enumerate() {
                    mag |= u128::from(l) << (i * 32);
                }
                let raw = if bi.negative { mag.wrapping_neg() } else { mag };
                let mask = if w >= 128 {
                    u128::MAX
                } else {
                    (1u128 << w) - 1
                };
                Ok(Some((w, raw & mask)))
            }
            TermData::ValNominal {
                ty: nom_ty,
                variant: Some(vidx),
                fields,
            } => {
                let field_vals: SmallVec<[TermId; 8]> = fields.into_iter().collect();
                let TermData::Nominal { decl, .. } = pool.view(nom_ty) else {
                    return Ok(None);
                };
                let Some(pe) = self
                    .host
                    .fcu()
                    .and_then(|f| f.pattern_enums.read().get(&decl).cloned())
                else {
                    return Ok(None);
                };
                let Some(vspec) = pe.variants.get(vidx as usize) else {
                    return Ok(None);
                };
                let is_whole_value = vspec.fields.len() == 1
                    && vspec.fields[0].bit_start == 0
                    && vspec.fields[0].bit_width == pe.bit_width;
                let mut acc = if is_whole_value { 0 } else { vspec.fixed_value };
                for (fi, &fv) in field_vals.iter().enumerate() {
                    if let Some(fspec) = vspec.fields.get(fi) {
                        let Some((fw, fbits)) =
                            self.pack_val_bits_lsb(ComptimeVal::term(fv), fspec.ty)?
                        else {
                            return Ok(None);
                        };
                        let w = fspec.bit_width.min(fw);
                        let mask = if w >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << w) - 1
                        };
                        if fspec.bit_start < 128 {
                            acc |= (fbits & mask) << fspec.bit_start;
                        }
                    }
                }
                Ok(Some((pe.bit_width, acc)))
            }
            TermData::ValNominal {
                ty: nom_ty,
                variant: None,
                fields,
            } => {
                let field_vals: SmallVec<[TermId; 8]> = fields.into_iter().collect();
                let TermData::Nominal { decl, args } = pool.view(nom_ty) else {
                    return Ok(None);
                };
                let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                let Ok(hdr) = self.host.ensure_nominal_header(decl) else {
                    return Ok(None);
                };
                if hdr.kind == DeclKind::Newtype {
                    let decl_fields = crate::decode_nominal_fields(self.host.pool(), hdr.fields);
                    if let (Some(&fv), Some(df)) = (field_vals.first(), decl_fields.first()) {
                        let fty = if arg_vec.is_empty() {
                            df.ty
                        } else {
                            semantic_pool::subst_term(
                                self.host.pool(),
                                self.host.tid(),
                                df.ty,
                                0,
                                &arg_vec,
                            )
                        };
                        return self.pack_val_bits_lsb(ComptimeVal::term(fv), fty);
                    }
                    return Ok(None);
                }
                if !matches!(hdr.kind, DeclKind::Struct | DeclKind::SyntheticStruct)
                    || hdr.packed_mode != semantic_pool::PackedMode::Bit as u8
                {
                    return Ok(None);
                }
                let decl_fields = crate::decode_nominal_fields(self.host.pool(), hdr.fields);
                let mut acc = 0u128;
                let mut bit_off = 0u32;
                for (fi, &fv) in field_vals.iter().enumerate() {
                    let fty = decl_fields
                        .get(fi)
                        .map(|df| {
                            if arg_vec.is_empty() {
                                df.ty
                            } else {
                                semantic_pool::subst_term(
                                    self.host.pool(),
                                    self.host.tid(),
                                    df.ty,
                                    0,
                                    &arg_vec,
                                )
                            }
                        })
                        .unwrap_or(TermId::ANY_TYPE);
                    let Some((fw, fbits)) = self.pack_val_bits_lsb(ComptimeVal::term(fv), fty)?
                    else {
                        return Ok(None);
                    };
                    let mask = if fw >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << fw) - 1
                    };
                    if bit_off < 128 {
                        acc |= (fbits & mask) << bit_off;
                    }
                    bit_off += fw;
                }
                Ok(Some((bit_off, acc)))
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn try_eval_nominal_unary_conv(
        &mut self,
        op: body_ir::UnaryConvOp,
        val: ComptimeVal,
        target_ty: TermId,
    ) -> VmResult<Option<ComptimeVal>> {
        if !matches!(
            op,
            body_ir::UnaryConvOp::PrimitiveConvert
                | body_ir::UnaryConvOp::BitConvert
                | body_ir::UnaryConvOp::TakeBits
        ) {
            return Ok(None);
        }
        let target_view = self.host.pool().view(target_ty);
        // 1. Nominal -> BitVec / integer (`c.as(u8)`, `c'bitvec`, `c.as(BitVec<8>)`).
        if let TermData::Primitive(p) = target_view {
            if let Primitive::BitVec(width) = p {
                if let Some(packed_term) = self.try_pack_val_to_bitvec(val, width)? {
                    return Ok(Some(ComptimeVal::term(packed_term)));
                }
            } else if matches!(
                p,
                Primitive::I8
                    | Primitive::I16
                    | Primitive::I32
                    | Primitive::I64
                    | Primitive::I128
                    | Primitive::Isize
                    | Primitive::U8
                    | Primitive::U16
                    | Primitive::U32
                    | Primitive::U64
                    | Primitive::U128
                    | Primitive::Usize
                    | Primitive::Integer
            ) {
                let term = self.freeze_to_term(val, FreezeMode::MaterializeClosed)?;
                if matches!(self.host.pool().view(term), TermData::ValNominal { .. })
                    && let Some((w, bits)) =
                        self.pack_val_bits_lsb(ComptimeVal::term(term), TermId::ANY_TYPE)?
                    && let Some(unpacked) = self.unpack_bits_lsb_to_term(bits, w, target_ty)?
                {
                    return Ok(Some(ComptimeVal::term(unpacked)));
                }
            }
            return Ok(None);
        }
        // 2. Integer / BitVec -> PatternEnum / bit-packed struct / newtype (`170u8.as(Color)`).
        if matches!(target_view, TermData::Nominal { .. })
            && matches!(
                op,
                body_ir::UnaryConvOp::PrimitiveConvert | body_ir::UnaryConvOp::BitConvert
            )
        {
            let term = self.freeze_to_term(val, FreezeMode::MaterializeClosed)?;
            let raw_bits_opt = match self.host.pool().view(term) {
                TermData::ValInt(iv) => {
                    let mut mag = 0u128;
                    for (i, &limb) in iv.limbs.iter().take(4).enumerate() {
                        mag |= (limb as u128) << (i * 32);
                    }
                    let bits = if iv.negative { mag.wrapping_neg() } else { mag };
                    Some((128u32, bits))
                }
                TermData::ValBitVec(bv) => {
                    let mut acc = 0u128;
                    for (i, &w) in bv.words.iter().take(4).enumerate() {
                        acc |= (w as u128) << (i * 32);
                    }
                    Some((bv.width, acc))
                }
                _ => None,
            };
            if let Some((src_w, raw_bits)) = raw_bits_opt
                && let Some(unpacked) = self.unpack_bits_lsb_to_term(raw_bits, src_w, target_ty)?
            {
                return Ok(Some(ComptimeVal::term(unpacked)));
            }
        }
        Ok(None)
    }

    fn unpack_bits_lsb_to_term(
        &mut self,
        raw_bits: u128,
        src_width: u32,
        ty: TermId,
    ) -> VmResult<Option<TermId>> {
        let tid = self.host.tid();
        let target_ptr_bits = self.host.target_data().pointer_bits() as u32;
        match self.host.pool().view(ty) {
            TermData::Primitive(Primitive::BitVec(w)) => {
                let mask = if w >= 128 {
                    u128::MAX
                } else {
                    (1u128 << w) - 1
                };
                let masked = raw_bits & mask;
                let word_count = (w as usize).div_ceil(32).max(1);
                let mut words = SmallVec::<[u32; 4]>::new();
                let mut rem = masked;
                for _ in 0..word_count {
                    words.push((rem & 0xFFFF_FFFF) as u32);
                    rem >>= 32;
                }
                Ok(Some(self.host.pool().intern_term(
                    tid,
                    &TermKey::ValBitVec {
                        width: w,
                        words: &words,
                    },
                )))
            }
            TermData::Primitive(Primitive::Bool) => {
                let b = (raw_bits & 1) != 0;
                Ok(Some(if b {
                    TermId::VAL_TRUE
                } else {
                    TermId::VAL_FALSE
                }))
            }
            TermData::Primitive(Primitive::Char) => {
                let c = char::from_u32(raw_bits as u32).unwrap_or('\0');
                Ok(Some(
                    self.host.pool().intern_term(tid, &TermKey::ValChar(c)),
                ))
            }
            TermData::Primitive(p)
                if matches!(
                    p,
                    Primitive::I8
                        | Primitive::I16
                        | Primitive::I32
                        | Primitive::I64
                        | Primitive::I128
                        | Primitive::Isize
                        | Primitive::U8
                        | Primitive::U16
                        | Primitive::U32
                        | Primitive::U64
                        | Primitive::U128
                        | Primitive::Usize
                        | Primitive::Integer
                ) =>
            {
                let (w, signed) = match p {
                    Primitive::I8 => (8u32, true),
                    Primitive::I16 => (16, true),
                    Primitive::I32 => (32, true),
                    Primitive::I64 => (64, true),
                    Primitive::I128 => (128, true),
                    Primitive::Isize => (target_ptr_bits, true),
                    Primitive::U8 => (8, false),
                    Primitive::U16 => (16, false),
                    Primitive::U32 => (32, false),
                    Primitive::U64 => (64, false),
                    Primitive::U128 => (128, false),
                    Primitive::Usize => (target_ptr_bits, false),
                    Primitive::Integer => (src_width.min(128), false),
                    _ => unreachable!(),
                };
                let mask = if w >= 128 {
                    u128::MAX
                } else {
                    (1u128 << w) - 1
                };
                let masked = raw_bits & mask;
                let signed_val = if signed && w > 0 && w < 128 && ((masked >> (w - 1)) & 1) != 0 {
                    (masked | !mask) as i128
                } else if signed && w >= 128 {
                    masked as i128
                } else {
                    masked as i128
                };
                if !signed && masked > i128::MAX as u128 {
                    let big = semantic_pool::BigIntData::from_u128(masked);
                    Ok(Some(self.host.pool().intern_term(
                        tid,
                        &TermKey::ValIntBig {
                            negative: false,
                            limbs: &big.limbs,
                        },
                    )))
                } else if let Ok(i32_v) = i32::try_from(signed_val) {
                    Ok(Some(
                        self.host
                            .pool()
                            .intern_term(tid, &TermKey::ValIntI32(i32_v)),
                    ))
                } else {
                    let neg = signed_val < 0;
                    let big = semantic_pool::BigIntData::from_u128(signed_val.unsigned_abs());
                    Ok(Some(self.host.pool().intern_term(
                        tid,
                        &TermKey::ValIntBig {
                            negative: neg,
                            limbs: &big.limbs,
                        },
                    )))
                }
            }
            TermData::Nominal { decl, args } => {
                let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                if let Some(pe) = self
                    .host
                    .fcu()
                    .and_then(|f| f.pattern_enums.read().get(&decl).cloned())
                    && !pe.is_dst
                {
                    let mask = if pe.bit_width >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << pe.bit_width) - 1
                    };
                    let masked = raw_bits & mask;
                    for (vidx, vspec) in pe.variants.iter().enumerate() {
                        if vspec.matches_bits(masked) {
                            let mut field_terms: SmallVec<[TermId; 8]> =
                                SmallVec::with_capacity(vspec.fields.len());
                            for fspec in &vspec.fields {
                                let fmask = if fspec.bit_width >= 128 {
                                    u128::MAX
                                } else {
                                    (1u128 << fspec.bit_width) - 1
                                };
                                let fbits = if fspec.bit_start < 128 {
                                    (masked >> fspec.bit_start) & fmask
                                } else {
                                    0
                                };
                                let fty = if arg_vec.is_empty() {
                                    fspec.ty
                                } else {
                                    semantic_pool::subst_term(
                                        self.host.pool(),
                                        tid,
                                        fspec.ty,
                                        0,
                                        &arg_vec,
                                    )
                                };
                                let Some(fval) =
                                    self.unpack_bits_lsb_to_term(fbits, fspec.bit_width, fty)?
                                else {
                                    return Ok(None);
                                };
                                field_terms.push(fval);
                            }
                            return Ok(Some(self.host.pool().intern_term(
                                tid,
                                &TermKey::ValNominal {
                                    ty,
                                    variant: Some(vidx as u32),
                                    fields: &field_terms,
                                },
                            )));
                        }
                    }
                    return Ok(None);
                }
                let Ok(hdr) = self.host.ensure_nominal_header(decl) else {
                    return Ok(None);
                };
                if hdr.kind == DeclKind::Newtype {
                    let decl_fields = crate::decode_nominal_fields(self.host.pool(), hdr.fields);
                    if let Some(df) = decl_fields.first() {
                        let fty = if arg_vec.is_empty() {
                            df.ty
                        } else {
                            semantic_pool::subst_term(self.host.pool(), tid, df.ty, 0, &arg_vec)
                        };
                        if let Some(inner) =
                            self.unpack_bits_lsb_to_term(raw_bits, src_width, fty)?
                        {
                            return Ok(Some(self.host.pool().intern_term(
                                tid,
                                &TermKey::ValNominal {
                                    ty,
                                    variant: None,
                                    fields: &[inner],
                                },
                            )));
                        }
                    }
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn try_pack_val_to_bitvec(
        &mut self,
        val: ComptimeVal,
        target_width: u32,
    ) -> VmResult<Option<TermId>> {
        let term = self.freeze_to_term(val, FreezeMode::MaterializeClosed)?;
        if !matches!(self.host.pool().view(term), TermData::ValNominal { .. }) {
            return Ok(None);
        }
        let Some((_w, bits)) = self.pack_val_bits_lsb(ComptimeVal::term(term), TermId::ANY_TYPE)?
        else {
            return Ok(None);
        };
        let word_count = (target_width as usize).div_ceil(32).max(1);
        let mut words = SmallVec::<[u32; 4]>::new();
        let mut rem = bits;
        for _ in 0..word_count {
            words.push((rem & 0xFFFF_FFFF) as u32);
            rem >>= 32;
        }
        Ok(Some(self.host.pool().intern_term(
            self.host.tid(),
            &TermKey::ValBitVec {
                width: target_width,
                words: &words,
            },
        )))
    }

    pub(crate) fn match_pat_in_body(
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
            body_ir::PatView::Or(alts) => {
                let alt_list: SmallVec<[body_ir::PatId; 4]> = alts.iter().collect();
                for alt in alt_list {
                    let mark = bindings.len();
                    if self.match_pat_in_body(body, alt, scrutinee, bindings)? {
                        return Ok(true);
                    }
                    bindings.truncate(mark);
                }
                Ok(false)
            }
            body_ir::PatView::Binding { local, inner }
            | body_ir::PatView::Observe { local, inner } => {
                let mark = bindings.len();
                bindings.push((local, scrutinee));
                if !inner.is_none()
                    && !matches!(patterns.view(inner), body_ir::PatView::Wild)
                    && !self.match_pat_in_body(body, inner, scrutinee, bindings)?
                {
                    bindings.truncate(mark);
                    return Ok(false);
                }
                Ok(true)
            }
            body_ir::PatView::OptionalPresent(inner) => match self.host.pool().view(scrutinee) {
                TermData::ValOptional { value: Some(p), .. } => {
                    self.match_pat_in_body(body, inner, p, bindings)
                }
                TermData::ValOptional { value: None, .. } => Ok(false),
                _ => self.match_pat_in_body(body, inner, scrutinee, bindings),
            },
            body_ir::PatView::Tuple(field_pats) => {
                let f_pats: SmallVec<[body_ir::PatId; 8]> = field_pats.iter().collect();
                let items: Option<SmallVec<[TermId; 8]>> = match self.host.pool().view(scrutinee) {
                    TermData::ValTuple(it) if it.len() == f_pats.len() => {
                        Some(it.into_iter().collect())
                    }
                    TermData::ValNominal {
                        variant: None,
                        fields,
                        ..
                    } if fields.len() == f_pats.len() => Some(fields.into_iter().collect()),
                    _ => None,
                };
                let Some(items) = items else {
                    return Ok(false);
                };
                let mark = bindings.len();
                for (fp, fv) in f_pats.into_iter().zip(items.into_iter()) {
                    if !self.match_pat_in_body(body, fp, fv, bindings)? {
                        bindings.truncate(mark);
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            body_ir::PatView::TypeTuple(field_pats) => {
                let f_pats: SmallVec<[body_ir::PatId; 8]> = field_pats.iter().collect();
                let items: Option<SmallVec<[TermId; 8]>> = match self.host.pool().view(scrutinee) {
                    TermData::Tuple(it) if it.len() == f_pats.len() => {
                        Some(it.into_iter().collect())
                    }
                    TermData::ValListConcat { parts, .. } if parts.len() == f_pats.len() => {
                        Some(parts.into_iter().collect())
                    }
                    TermData::ValTuple(it) if it.len() == f_pats.len() => {
                        Some(it.into_iter().collect())
                    }
                    TermData::ValNominal {
                        variant: None,
                        fields,
                        ..
                    } if fields.len() == f_pats.len() => Some(fields.into_iter().collect()),
                    _ => None,
                };
                let Some(items) = items else {
                    return Ok(false);
                };
                let mark = bindings.len();
                for (fp, fv) in f_pats.into_iter().zip(items.into_iter()) {
                    if !self.match_pat_in_body(body, fp, fv, bindings)? {
                        bindings.truncate(mark);
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            body_ir::PatView::NominalType {
                declaration,
                fields: arg_pats,
            } => {
                let a_pats: SmallVec<[body_ir::PatId; 8]> = arg_pats.iter().collect();
                let args: Option<SmallVec<[TermId; 8]>> = match self.host.pool().view(scrutinee) {
                    TermData::Nominal { decl, args }
                        if decl == declaration && args.len() == a_pats.len() =>
                    {
                        Some(args.into_iter().collect())
                    }
                    _ => None,
                };
                let Some(args) = args else {
                    return Ok(false);
                };
                let mark = bindings.len();
                for (ap, av) in a_pats.into_iter().zip(args.into_iter()) {
                    if !self.match_pat_in_body(body, ap, av, bindings)? {
                        bindings.truncate(mark);
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            body_ir::PatView::NormalForm {
                head,
                arguments: arg_pats,
            } => {
                let a_pats: SmallVec<[body_ir::PatId; 8]> = arg_pats.iter().collect();
                let nf_role = self.effective_nf_role(head);
                let head_is_tuple = nf_role == Some(semantic_pool::NormalFormRole::Tuple)
                    || self
                        .host
                        .decl_path(head)
                        .is_some_and(|p| p == "builtin.Tuple");
                let tid = self.host.tid();
                let list_of_type = self.list_of_type_term(tid);
                let args: Option<SmallVec<[TermId; 8]>> = match nf_role {
                    Some(semantic_pool::NormalFormRole::Pointer) => {
                        match self.host.pool().view(scrutinee) {
                            TermData::Pointer(inner) if a_pats.len() == 1 => {
                                Some(smallvec::smallvec![inner])
                            }
                            _ => None,
                        }
                    }
                    Some(semantic_pool::NormalFormRole::Optional) => {
                        match self.host.pool().view(scrutinee) {
                            TermData::Optional(inner) if a_pats.len() == 1 => {
                                Some(smallvec::smallvec![inner])
                            }
                            _ => None,
                        }
                    }
                    Some(semantic_pool::NormalFormRole::ErrorQualified) => {
                        match self.host.pool().view(scrutinee) {
                            TermData::ErrorResult { errors, result }
                                if !errors.is_empty() && a_pats.len() == 2 =>
                            {
                                let err_list = self.host.pool().intern_term(
                                    tid,
                                    &TermKey::ValListConcat {
                                        ty: list_of_type,
                                        parts: &errors,
                                    },
                                );
                                Some(smallvec::smallvec![err_list, result])
                            }
                            _ => None,
                        }
                    }
                    _ => match self.host.pool().view(scrutinee) {
                        TermData::NormalForm {
                            head: s_head, args, ..
                        } if s_head == head && args.len() == a_pats.len() => {
                            Some(args.into_iter().collect())
                        }
                        TermData::Tuple(items) if head_is_tuple => {
                            if a_pats.len() == 1 {
                                let packed = self.host.pool().intern_term(
                                    tid,
                                    &TermKey::ValListConcat {
                                        ty: list_of_type,
                                        parts: &items,
                                    },
                                );
                                Some(smallvec::smallvec![packed])
                            } else if items.len() == a_pats.len() {
                                Some(items.into_iter().collect())
                            } else {
                                None
                            }
                        }
                        _ => None,
                    },
                };
                let Some(args) = args else {
                    return Ok(false);
                };
                let mark = bindings.len();
                for (ap, av) in a_pats.into_iter().zip(args.into_iter()) {
                    if !self.match_pat_in_body(body, ap, av, bindings)? {
                        bindings.truncate(mark);
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            body_ir::PatView::Record {
                declaration,
                fields: field_pats,
            } => {
                let f_pats: SmallVec<[body_ir::PatId; 8]> = field_pats.iter().collect();
                let fields: Option<SmallVec<[TermId; 8]>> = match self.host.pool().view(scrutinee) {
                    TermData::ValNominal {
                        ty,
                        variant: None,
                        fields,
                    } if fields.len() == f_pats.len()
                        && matches!(self.host.pool().view(ty), TermData::Nominal { decl, .. } if decl == declaration) =>
                    {
                        Some(fields.into_iter().collect())
                    }
                    _ => None,
                };
                let Some(fields) = fields else {
                    return Ok(false);
                };
                let mark = bindings.len();
                for (fp, fv) in f_pats.into_iter().zip(fields.into_iter()) {
                    if !self.match_pat_in_body(body, fp, fv, bindings)? {
                        bindings.truncate(mark);
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            body_ir::PatView::Variant {
                declaration,
                index,
                fields: field_pats,
            } => {
                let f_pats: SmallVec<[body_ir::PatId; 8]> = field_pats.iter().collect();
                let fields: Option<SmallVec<[TermId; 8]>> = match self.host.pool().view(scrutinee) {
                    TermData::ValNominal {
                        ty,
                        variant: Some(v),
                        fields,
                    } if v == index
                        && fields.len() == f_pats.len()
                        && matches!(self.host.pool().view(ty), TermData::Nominal { decl, .. } if decl == declaration) =>
                    {
                        Some(fields.into_iter().collect())
                    }
                    _ => None,
                };
                let Some(fields) = fields else {
                    return Ok(false);
                };
                let mark = bindings.len();
                for (fp, fv) in f_pats.into_iter().zip(fields.into_iter()) {
                    if !self.match_pat_in_body(body, fp, fv, bindings)? {
                        bindings.truncate(mark);
                        return Ok(false);
                    }
                }
                Ok(true)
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

    pub(crate) fn eval_nf_arg(
        &mut self,
        body: &Arc<BodyIr>,
        arg: NfArgView<'_>,
    ) -> VmResult<TermId> {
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

    pub(crate) fn read_named_field_val_resolved(
        &mut self,
        value: ComptimeVal,
        name: SymId,
    ) -> VmResult<ComptimeVal> {
        let nominal_ty = if let Some(obj) = self.arena.get(value) {
            match obj {
                ArenaObj::Struct { ty, .. } | ArenaObj::Enum { ty, .. } => Some(*ty),
                _ => None,
            }
        } else if let Some(t) = value.as_term() {
            if let TermData::ValNominal { ty, .. } = self.pool().view(t) {
                Some(ty)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(ty) = nominal_ty {
            if let Ok(fields) = nominal_or_record_fields(self.host, self.staged_synth, ty) {
                let names: SmallVec<[SymId; 8]> = fields.into_iter().map(|f| f.name).collect();
                return eval_named_field_read_val(
                    &self.arena,
                    self.pool(),
                    value,
                    name,
                    Some(&names),
                );
            }
        }
        // Static/associated member selection on a comptime `Type` value (e.g. `T.accepts(x)`
        // where `T: Type` is a positional comptime parameter constrained by `requires T :- Choice<X>`).
        if let Some(raw_ty) = value.as_term()
            && self.pool().sort(raw_ty) == semantic_pool::Sort::Type
        {
            let subj_ty = self.resolve_active_type_term(raw_ty);
            if let Some(resolved_val) = self.resolve_type_member_val(subj_ty, name)? {
                return Ok(resolved_val);
            }
        }
        eval_named_field_read_val(&self.arena, self.pool(), value, name, None)
    }

    /// Resolve a static/associated comptime member `name` selected on a `Type` value `subj_ty`
    /// via inherent comptime methods, lexical `requires T :- Trait<...>` bounds in active frames
    /// (including transitive super-traits), or enum unit variants.
    fn resolve_type_member_val(
        &mut self,
        subj_ty: TermId,
        name: SymId,
    ) -> VmResult<Option<ComptimeVal>> {
        let tid = self.host.tid();
        // 1. Inherent comptime methods on `subj_ty`.
        if let Some(fcu) = self.host.fcu() {
            let head = fcu
                .canonicalize_type_head(crate::world::type_head_key_for_term(self.pool(), subj_ty));
            let inherent_cands = fcu.inherent_index.lookup(head, name);
            for m_decl in inherent_cands {
                if self.host.ensure_comptime_body(m_decl).is_ok() {
                    let fn_term = self.pool().intern_term(
                        tid,
                        &TermKey::ValFunction {
                            decl: m_decl,
                            args: &[],
                        },
                    );
                    return Ok(Some(ComptimeVal::term(fn_term)));
                }
            }
        }

        // 2. Lexical trait capabilities (`requires T :- Trait<...>`) on active call frames.
        let mut candidate_traits: SmallVec<[(DeclId, SmallVec<[TermId; 4]>); 8]> = SmallVec::new();
        let frame_decls: SmallVec<[DeclId; 8]> = self.frames.iter().rev().map(|f| f.decl).collect();
        for fn_decl in frame_decls {
            let Ok(sig) = self.host.ensure_decl_sig(fn_decl) else {
                continue;
            };
            let words: Vec<u32> = self.pool().extra_slice(sig.capabilities).to_vec();
            let mut pos = 0usize;
            while pos < words.len() {
                let tag = words[pos];
                match tag {
                    1 => pos = pos.saturating_add(2),
                    2 | 6 => {
                        if pos + 4 > words.len() {
                            break;
                        }
                        let bound_subj = TermId(words[pos + 1]);
                        let trait_decl = DeclId(words[pos + 2]);
                        let arg_count = words[pos + 3] as usize;
                        pos = pos.saturating_add(4 + arg_count);
                        if tag == 2 {
                            let resolved_bound = self.resolve_active_type_term(bound_subj);
                            if resolved_bound == subj_ty && pos <= words.len() {
                                let args = words[pos - arg_count..pos]
                                    .iter()
                                    .map(|&w| self.resolve_active_type_term(TermId(w)))
                                    .collect();
                                let candidate = (trait_decl, args);
                                if !candidate_traits.contains(&candidate) {
                                    candidate_traits.push(candidate);
                                }
                            }
                        }
                    }
                    3 | 4 | 5 | 7 => pos = pos.saturating_add(3),
                    8 => pos = pos.saturating_add(4),
                    _ => break,
                }
            }
        }
        // Expand super-traits transitively (bounded).
        let mut ci = 0usize;
        while ci < candidate_traits.len() && candidate_traits.len() < 32 {
            let (trait_decl, trait_args) = candidate_traits[ci].clone();
            ci += 1;
            let Ok(tr_hdr) = self.host.ensure_trait_header(trait_decl) else {
                continue;
            };
            let members: Vec<u32> = self.pool().extra_slice(tr_hdr.members).to_vec();
            for m_raw in members {
                let m_decl = DeclId(m_raw);
                let matches_name = self
                    .host
                    .ensure_decl_meta(m_decl)
                    .is_ok_and(|meta| meta.name == name);
                if !matches_name {
                    continue;
                }
                if let Some((resolved_decl, bindings)) =
                    self.host
                        .resolve_trait_method(trait_decl, m_decl, subj_ty, &trait_args)?
                {
                    if resolved_decl == m_decl {
                        let term = self.pool().intern_term(
                            tid,
                            &TermKey::ValMethod {
                                interface: trait_decl,
                                member: m_decl,
                                subject: subj_ty,
                                interface_args: &trait_args,
                                method_args: &[],
                            },
                        );
                        return Ok(Some(ComptimeVal::term(term)));
                    }
                    let fn_term = self.pool().intern_term(
                        tid,
                        &TermKey::ValFunction {
                            decl: resolved_decl,
                            args: &bindings,
                        },
                    );
                    return Ok(Some(ComptimeVal::term(fn_term)));
                }
            }
            // Queue super-traits.
            let super_words: Vec<u32> = self.pool().extra_slice(tr_hdr.super_capabilities).to_vec();
            let mut spos = 0usize;
            while spos < super_words.len() {
                let stag = super_words[spos];
                match stag {
                    1 => spos = spos.saturating_add(2),
                    2 | 6 => {
                        if spos + 4 > super_words.len() {
                            break;
                        }
                        let st_decl = DeclId(super_words[spos + 2]);
                        let scount = super_words[spos + 3] as usize;
                        spos = spos.saturating_add(4 + scount);
                        if stag == 2 && spos <= super_words.len() {
                            let args = super_words[spos - scount..spos]
                                .iter()
                                .map(|&word| {
                                    semantic_pool::subst_term(
                                        self.pool(),
                                        tid,
                                        TermId(word),
                                        0,
                                        &trait_args,
                                    )
                                })
                                .collect();
                            let candidate = (st_decl, args);
                            if !candidate_traits.contains(&candidate) {
                                candidate_traits.push(candidate);
                            }
                        }
                    }
                    3 | 4 | 5 | 7 => spos = spos.saturating_add(3),
                    8 => spos = spos.saturating_add(4),
                    _ => break,
                }
            }
        }

        // 3. Unit enum variant on a nominal enum type.
        if let TermData::Nominal { decl, .. } = self.pool().view(subj_ty)
            && self
                .host
                .ensure_decl_meta(decl)
                .is_ok_and(|m| matches!(m.kind, fcu::DeclKind::Enum | fcu::DeclKind::SyntheticEnum))
            && let Ok(nhdr) = self.host.ensure_nominal_header(decl)
        {
            let variants = crate::synth::decode_nominal_variants(self.pool(), nhdr.variants);
            if let Some((vidx, v)) = variants
                .iter()
                .enumerate()
                .find(|(_, v)| v.name == name && v.fields.is_empty())
            {
                let _ = v;
                let term = self.pool().intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: subj_ty,
                        variant: Some(vidx as u32),
                        fields: &[],
                    },
                );
                return Ok(Some(ComptimeVal::term(term)));
            }
        }

        Ok(None)
    }

    /// Map a `Bound { depth: 0, index }` from `DeclSigData::capabilities` (where clause params
    /// occupy `0..tp_len`, followed by positional non-`Runtime` params, then positional `Runtime`
    /// params) to the concrete `TermId` currently bound in `frame.locals`.
    fn resolve_positional_bound_in_frame(&self, frame: &VmFrame, index: u32) -> Option<TermId> {
        let fcu = self.host.fcu()?;
        let sig = fcu.decls.sigs.get(frame.decl.0)?;
        let tp_len = (self.pool().extra_slice(sig.type_params).len() / 4) as u32;
        if index < tp_len {
            return None;
        }
        let target_pos = (index - tp_len) as usize;
        let mut cur_sig = sig.sig;
        let params: SmallVec<[semantic_pool::ParamSpec; 8]> = loop {
            match self.pool().view(cur_sig) {
                TermData::ComptimeFunction(i)
                | TermData::PureFunction(i)
                | TermData::UnsafeFunction(i)
                | TermData::AbiFunction { inner: i, .. }
                | TermData::NormalFormFunction { inner: i, .. } => cur_sig = i,
                TermData::Function { params, .. } => break params.into_iter().collect(),
                _ => return None,
            }
        };
        let mut ord = 0usize;
        for runtime in [false, true] {
            for (local_idx, ps) in params.iter().enumerate() {
                if (ps.sort == semantic_pool::Sort::Runtime) != runtime {
                    continue;
                }
                if ord == target_pos {
                    let binding = *frame.locals.get(local_idx)?;
                    let val = match binding {
                        LocalBinding::Val(v) => v,
                        LocalBinding::Cell(c) => self.slots.peek_cell_val(c)?,
                    };
                    if val.is_uninit() {
                        return None;
                    }
                    return val.as_term();
                }
                ord += 1;
            }
        }
        None
    }

    /// Resolve `(concrete_subject, (method, bindings))` for `(interface, member)` using active
    /// frame `requires T :- Trait<...>` capabilities when `T: Type` is a positional parameter.
    fn resolve_trait_method_from_active_capabilities(
        &mut self,
        interface: DeclId,
        member: DeclId,
        args: &[TermId],
    ) -> VmResult<Option<(TermId, (DeclId, SmallVec<[TermId; 4]>))>> {
        let frame_decls: SmallVec<[DeclId; 8]> = self.frames.iter().rev().map(|f| f.decl).collect();
        for fn_decl in frame_decls {
            let Ok(sig) = self.host.ensure_decl_sig(fn_decl) else {
                continue;
            };
            let words: Vec<u32> = self.pool().extra_slice(sig.capabilities).to_vec();
            let mut pos = 0usize;
            while pos < words.len() {
                let tag = words[pos];
                match tag {
                    1 => pos = pos.saturating_add(2),
                    2 | 6 => {
                        if pos + 4 > words.len() {
                            break;
                        }
                        let bound_subj = TermId(words[pos + 1]);
                        let trait_decl = DeclId(words[pos + 2]);
                        let arg_count = words[pos + 3] as usize;
                        pos = pos.saturating_add(4 + arg_count);
                        if tag == 2
                            && pos <= words.len()
                            && self.trait_matches_or_super(trait_decl, interface)
                        {
                            let bound_args: SmallVec<[TermId; 4]> = words[pos - arg_count..pos]
                                .iter()
                                .map(|&w| self.resolve_active_type_term(TermId(w)))
                                .collect();
                            if trait_decl == interface
                                && !args.is_empty()
                                && args != bound_args.as_slice()
                            {
                                continue;
                            }
                            let inputs = if trait_decl == interface {
                                bound_args.as_slice()
                            } else {
                                args
                            };
                            let resolved = self.resolve_active_type_term(bound_subj);
                            if resolved != TermId::TYPE
                                && resolved != TermId::ANY_TYPE
                                && !matches!(
                                    self.pool().view(resolved),
                                    TermData::Rigid { .. } | TermData::Bound { .. }
                                )
                            {
                                if let Some(method) = self
                                    .host
                                    .resolve_trait_method(interface, member, resolved, inputs)?
                                {
                                    return Ok(Some((resolved, method)));
                                }
                            }
                        }
                    }
                    3 | 4 | 5 | 7 => pos = pos.saturating_add(3),
                    8 => pos = pos.saturating_add(4),
                    _ => break,
                }
            }
        }
        Ok(None)
    }

    fn trait_matches_or_super(&mut self, trait_decl: DeclId, target: DeclId) -> bool {
        if trait_decl == target {
            return true;
        }
        let mut queue: SmallVec<[DeclId; 8]> = SmallVec::new();
        queue.push(trait_decl);
        let mut idx = 0usize;
        while idx < queue.len() && queue.len() < 32 {
            let cur = queue[idx];
            idx += 1;
            let Ok(hdr) = self.host.ensure_trait_header(cur) else {
                continue;
            };
            let words: Vec<u32> = self.pool().extra_slice(hdr.super_capabilities).to_vec();
            let mut pos = 0usize;
            while pos < words.len() {
                let tag = words[pos];
                match tag {
                    1 => pos = pos.saturating_add(2),
                    2 | 6 => {
                        if pos + 4 > words.len() {
                            break;
                        }
                        let super_decl = DeclId(words[pos + 2]);
                        let arg_count = words[pos + 3] as usize;
                        pos = pos.saturating_add(4 + arg_count);
                        if tag == 2 {
                            if super_decl == target {
                                return true;
                            }
                            if !queue.contains(&super_decl) {
                                queue.push(super_decl);
                            }
                        }
                    }
                    3 | 4 | 5 | 7 => pos = pos.saturating_add(3),
                    8 => pos = pos.saturating_add(4),
                    _ => break,
                }
            }
        }
        false
    }

    /// Record-to-Object conversion preserves the reflected field domain. A
    /// frozen scalar alone cannot distinguish i32, usize and Integer.
    pub(crate) fn comptime_field_entry(
        &mut self,
        record: TermId,
        field: TermId,
        domain: TermId,
    ) -> VmResult<TermId> {
        let key = crate::reflection::extract_sym(self.pool(), field)?;
        crate::reflection::check_object_write(self.pool().sym_str(key))?;
        let domain = self.resolve_active_type_term(domain);
        let value = self.read_named_field_resolved(record, key)?;
        let stored = if let Some(entries) = self.pool().view_typed_record(record) {
            entries
                .into_iter()
                .rev()
                .find(|&(k, _, _)| k == key)
                .map(|(_, ty, _)| ty)
        } else if let TermData::ValNominal { ty, .. } = self.pool().view(record) {
            Some(eval_field_type(self.host, self.staged_synth, ty, field)?)
        } else {
            None
        };
        if let Some(actual) = stored
            && actual != TermId::ANY_TYPE
            && actual != domain
        {
            return Err(VmError::TypeMismatch {
                expected: "reflected field type",
                detail: format!("field has type {actual:?}, requested {domain:?}"),
            });
        }
        Ok(self.pool().intern_term(
            self.host.tid(),
            &TermKey::ValTypedRecord(&[(key, domain, value)]),
        ))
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

/// Emit a frozen closed comptime [`TermId`] as a runtime [`BodyIr`] expression inside `builder`.
fn emit_term_into_builder(
    builder: &mut body_ir::BodyIrBuilder,
    pool: &SemanticPool,
    term: TermId,
    ty: TypeRef,
    span: body_ir::SourceRange,
) -> ExprId {
    match pool.view(term) {
        TermData::ValUnit => builder.emit_unit(ty, span),
        TermData::ValBool(b) => builder.emit_lit_bool(b, ty, span),
        TermData::ValChar(c) => builder.emit_lit_char(c, ty, span),
        TermData::ValString(s) => builder.emit_lit_str(s, ty, span),
        TermData::ValSymbol(s) => builder.emit_lit_sym(s, ty, span),
        TermData::ValFloat16(bits) => builder.emit_lit_f16(bits, ty, span),
        TermData::ValBFloat16(bits) => builder.emit_lit_bf16(bits, ty, span),
        TermData::ValFloat32(bits) => builder.emit_lit_f32(bits, ty, span),
        TermData::ValFloat64(bits) => match pool.view(ty.core) {
            TermData::Primitive(Primitive::F16) => builder.emit_lit_f16(
                crate::ops_kernel::f64_to_f16_bits(f64::from_bits(bits)),
                ty,
                span,
            ),
            TermData::Primitive(Primitive::Bf16) => builder.emit_lit_bf16(
                crate::ops_kernel::f64_to_bf16_bits(f64::from_bits(bits)),
                ty,
                span,
            ),
            TermData::Primitive(Primitive::F32) => {
                builder.emit_lit_f32((f64::from_bits(bits) as f32).to_bits(), ty, span)
            }
            _ => builder.emit_lit_f64(bits, ty, span),
        },
        TermData::ValInt(bi) => {
            let l0 = bi.limbs.first().copied().unwrap_or(0) as u64;
            let l1 = bi.limbs.get(1).copied().unwrap_or(0) as u64;
            let mag = l0 | (l1 << 32);
            if bi.negative {
                builder.emit_lit_i64(mag.wrapping_neg() as i64, ty, span)
            } else {
                let is_signed = matches!(
                    pool.view(ty.core),
                    TermData::Primitive(
                        Primitive::I8
                            | Primitive::I16
                            | Primitive::I32
                            | Primitive::I64
                            | Primitive::I128
                            | Primitive::SizedInt { signed: true, .. }
                            | Primitive::Isize
                    )
                );
                if is_signed {
                    builder.emit_lit_i64(mag as i64, ty, span)
                } else {
                    builder.emit_lit_u64(mag, ty, span)
                }
            }
        }
        TermData::ValOptional { ty: opt_ty, value } => {
            let eff_ty = if ty.core != TermId::ANY_TYPE {
                ty
            } else {
                TypeRef::from_closed(opt_ty)
            };
            let inner_ty = match pool.view(eff_ty.core) {
                TermData::Optional(inner) => TypeRef::new(inner, eff_ty.env),
                _ => TypeRef::from_closed(TermId::ANY_TYPE),
            };
            match value {
                Some(inner) => {
                    let inner_e = emit_term_into_builder(builder, pool, inner, inner_ty, span);
                    builder.emit_optional_present(inner_e, eff_ty, span)
                }
                None => builder.emit_optional_absent(eff_ty, span),
            }
        }
        TermData::ValTuple(items) => {
            let elem_tys: SmallVec<[TermId; 8]> = match pool.view(ty.core) {
                TermData::Tuple(ts) => ts.into_iter().collect(),
                _ => SmallVec::new(),
            };
            let exprs: SmallVec<[ExprId; 8]> = items
                .into_iter()
                .enumerate()
                .map(|(i, it)| {
                    let et = elem_tys
                        .get(i)
                        .copied()
                        .map(|c| TypeRef::new(c, ty.env))
                        .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
                    emit_term_into_builder(builder, pool, it, et, span)
                })
                .collect();
            builder.emit_tuple(&exprs, ty, span)
        }
        TermData::ValNominal {
            ty: nty,
            variant,
            fields,
        } => {
            let eff_ty = if ty.core != TermId::ANY_TYPE {
                ty
            } else {
                TypeRef::from_closed(nty)
            };
            if let TermData::Nominal { decl, .. } = pool.view(eff_ty.core) {
                let exprs: SmallVec<[ExprId; 8]> = fields
                    .into_iter()
                    .map(|ft| {
                        emit_term_into_builder(
                            builder,
                            pool,
                            ft,
                            TypeRef::from_closed(TermId::ANY_TYPE),
                            span,
                        )
                    })
                    .collect();
                match variant {
                    Some(v) => builder.emit_variant(decl, v, &exprs, eff_ty, span),
                    None => builder.emit_record(decl, &exprs, eff_ty, span),
                }
            } else {
                builder.emit_lit_term(term, eff_ty, span)
            }
        }
        _ => builder.emit_lit_term(term, ty, span),
    }
}

fn pat_contains_guard_or_then(body: &BodyIr, pat: body_ir::PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.patterns.view(pat) {
        body_ir::PatView::Guard { .. } | body_ir::PatView::Then { .. } => true,
        body_ir::PatView::Binding { inner, .. }
        | body_ir::PatView::Observe { inner, .. }
        | body_ir::PatView::OptionalPresent(inner)
        | body_ir::PatView::ErrorResult { inner, .. }
        | body_ir::PatView::Remap { pattern: inner, .. } => pat_contains_guard_or_then(body, inner),
        body_ir::PatView::Tuple(fs)
        | body_ir::PatView::TypeTuple(fs)
        | body_ir::PatView::Variant { fields: fs, .. }
        | body_ir::PatView::Record { fields: fs, .. }
        | body_ir::PatView::NominalType { fields: fs, .. }
        | body_ir::PatView::NormalForm { arguments: fs, .. }
        | body_ir::PatView::Or(fs) => fs.iter().any(|p| pat_contains_guard_or_then(body, p)),
        body_ir::PatView::AnonRecord(fs) => {
            fs.iter().any(|(_, p)| pat_contains_guard_or_then(body, p))
        }
        _ => false,
    }
}

fn collect_uninit_postcond_locals(
    body: &BodyIr,
    root: ExprId,
    param_count: usize,
    out: &mut SmallVec<[LocalIdx; 4]>,
) {
    let mut stack: SmallVec<[ExprId; 16]> = SmallVec::new();
    let mut seen: SmallVec<[ExprId; 32]> = SmallVec::new();
    stack.push(root);
    while let Some(eid) = stack.pop() {
        if eid.is_none() || seen.contains(&eid) {
            continue;
        }
        seen.push(eid);
        match body.expr_view(eid) {
            ExprView::Local(loc) => {
                if loc.index() >= param_count
                    && loc.index() < body.locals.len()
                    && !body.locals[loc.index()]
                        .flags
                        .contains(body_ir::LocalFlags::MUTABLE)
                    && !out.contains(&loc)
                {
                    out.push(loc);
                }
            }
            ExprView::IntBinary { left, right, .. } | ExprView::FloatBinary { left, right, .. } => {
                stack.push(left);
                stack.push(right);
            }
            ExprView::ScalarEq(lhs, rhs)
            | ExprView::TemplateEq(lhs, rhs)
            | ExprView::TypeEqual(lhs, rhs)
            | ExprView::ScalarLe(lhs, rhs)
            | ExprView::ScalarLt(lhs, rhs)
            | ExprView::ScalarGt(lhs, rhs)
            | ExprView::ScalarGe(lhs, rhs)
            | ExprView::BitEq(lhs, rhs)
            | ExprView::And(lhs, rhs)
            | ExprView::Or(lhs, rhs)
            | ExprView::BitConcat(lhs, rhs) => {
                stack.push(lhs);
                stack.push(rhs);
            }
            ExprView::IntNeg(operand)
            | ExprView::FloatNeg(operand)
            | ExprView::Not(operand)
            | ExprView::UnaryConv { operand, .. }
            | ExprView::Field { value: operand, .. }
            | ExprView::AnonField { value: operand, .. }
            | ExprView::NamedField { value: operand, .. }
            | ExprView::OptionalPresent(operand)
            | ExprView::ErrorConvert { value: operand, .. }
            | ExprView::TypeUnary { operand, .. } => {
                stack.push(operand);
            }
            ExprView::Call {
                callee, arguments, ..
            } => {
                stack.push(callee);
                for arg in arguments.iter() {
                    stack.push(arg.value);
                }
            }
            ExprView::CallSimple { callee, arguments } => {
                stack.push(callee);
                for arg in arguments.iter() {
                    stack.push(arg);
                }
            }
            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                stack.push(condition);
                stack.push(then_branch);
                if else_branch.is_some() {
                    stack.push(else_branch);
                }
            }
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                for s in statements.iter() {
                    stack.push(s);
                }
                if result.is_some() {
                    stack.push(result);
                }
            }
            _ => {}
        }
    }
}

/// Ensure [`TypeUnaryOp`] is linked and used cleanly across modules.
const _: fn(TypeUnaryOp) = |_| {};
