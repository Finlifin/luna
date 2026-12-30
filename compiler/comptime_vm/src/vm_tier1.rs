//! Tier-1 fixed-32-bit [`ComptimeBc`] register VM executor (`03-body-ir-and-comptime.md` §三.4–§三.5).
//!
//! Architecture properties:
//! - Fixed 32 GP registers (`[ComptimeVal; 32]`) + flat `local_slots: Vec<ComptimeVal>`.
//! - **ZERO `EVAL_EXPR_NODE` fallback** — every `BodyIr` construct executes as first-class `ComptimeBc`.
//! - **ZERO `SemanticPool` writes in loops** — arithmetic, floats, strings, lists, tuples, structs,
//!   records, enums, optionals, error results, bitvecs, and comparisons stay inside `ComptimeVal`
//!   and `ComptimeArena`.
//! - Explicit `JMP_BACK` hotness profiling (`+16` on entry, `+1` per loop back-edge) and exact
//!   `Safepoint` step charging, ready for Tier-2 `x86_64` W^X Baseline + Loop-OSR JIT!
//! - Shared instruction executor between synchronous `exec_bytecode_loop` and suspendable
//!   `step_bytecode_activations` (`SuspendedVmFrame` Normalization Continuation).

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering as AtomicOrdering};

use body_ir::{
    ArgumentPassing, BodyIr, BuildNominalKind, ErrorConversion, ExprId, ExprView, FloatOp,
    IntegerOp, LocalIdx, PatId, PredicateKind, RawOp, TypeUnaryOp, UnaryConvOp,
};
use semantic_pool::{DeclId, MetaId, OptDeclId, SymId, TermData, TermId, TermKey};
use smallvec::SmallVec;

use crate::bytecode::{
    ComptimeBc, bc_mode, bc_op, compile_body_ir, construct_agg_sub, decode_dst, decode_imm12,
    decode_mode, decode_offset17, decode_offset22, decode_op, decode_src1, decode_src2, decode_sub,
    effect_sub, nf_ctor_sub, reflect_sub, type_ctor_sub,
};
use crate::cont::{
    BytecodeActivation, HostObserve, HostReply, HostRequest, ResumeAction, SuspendedVmFrame,
    VmStepOutcome,
};
use crate::error::{VmError, VmResult};
use crate::jit::{
    BASELINE_HOTNESS_THRESHOLD, JitExit, JitExitKind, JitRuntimeCtx, MAX_DEOPTS,
    OSR_HOTNESS_THRESHOLD, helper_box_f64_arena,
};
use crate::ops_kernel::{
    eval_bit_replace, eval_function_type, eval_pending_num, eval_type_equal, eval_type_unary,
    extract_message_text, parse_build_enum_packet, parse_build_newtype_packet,
    parse_build_struct_packet, reject_pointer_op,
};
use crate::reflection::{
    eval_enum_structure, eval_field_type, eval_implicit_query, eval_object_edit, eval_object_query,
    eval_reflect_unary, eval_text_query, eval_type_has_field, eval_type_kind, eval_type_layout,
    eval_type_qualified, eval_variant_field_type, term_to_usize,
};
use crate::slots::{FieldPathSeg, FreezeMode};
use crate::synth::SynthDeclKind;
use crate::val_ops::{
    IntDomain, eval_bit_concat_val, eval_bit_eq_val, eval_bit_index_val, eval_bit_slice_val,
    eval_bit_window_val, eval_error_convert_val, eval_field_read_val, eval_float_binary_val,
    eval_float_neg_val, eval_int_binary_val, eval_int_neg_val, eval_list_concat_val,
    eval_optional_absent_val, eval_optional_present_val, eval_scalar_cmp_val, eval_scalar_eq_val,
    eval_type_list_index_val, eval_unary_conv_val, nominal_decl_of, try_read_bitvec_val,
};
use crate::value::{ComptimeVal, VmVal};
use crate::vm::{
    CLOSURE_STORE_TAG, ComptimeVm, ExecutionTier, LiveClosure, LocalBinding, comptime_intrinsic,
};
use crate::world::ComptimeHost;

impl<'a, H: ComptimeHost + ?Sized> ComptimeVm<'a, H> {
    pub(crate) fn exec_bytecode_val(&mut self, bc: &ComptimeBc, args: &[VmVal]) -> VmResult<VmVal> {
        self.exec_bytecode_val_with_captures(bc, args, &[])
    }

    pub(crate) fn exec_bytecode_val_with_captures(
        &mut self,
        bc: &ComptimeBc,
        args: &[VmVal],
        captures: &[(LocalIdx, TermId)],
    ) -> VmResult<VmVal> {
        let body = Arc::clone(&bc.source_body);
        self.push_frame(&body, args)?;
        for &(loc, term) in captures {
            self.init_local(&body, loc, VmVal::term(term))?;
        }
        if let Err(e) = self.check_body_preconditions(&body) {
            self.pop_frame();
            return Err(e);
        }
        let res = match self.exec_bytecode_loop(bc, &body) {
            Ok(ret_val) => match self.check_body_postconditions(&body, ret_val) {
                Ok(()) => Ok(ret_val),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        self.pop_frame();
        res
    }

    /// Attempt to enter Stage 2A Baseline or Stage 2B Natural-Loop OSR native `x86_64` code at
    /// bytecode instruction `pc`. Returns `None` if JIT is disabled, below threshold, or code cache
    /// is full; otherwise executes natively and synchronizes `VmBudget` and `VmFrame` before return.
    fn try_enter_jit(
        &mut self,
        bc: &ComptimeBc,
        regs: &mut [ComptimeVal; 32],
        local_slots: &mut [ComptimeVal],
        pc: usize,
    ) -> Option<JitExit> {
        // The native JIT loads `bc.consts` directly without calling `resolve_active_type_term`
        // or lazily dereferencing `Const` `ValFunction` handles. Stay in Tier 1 when any
        // constant in this frame needs active generic type-arg substitution.
        if !self.call_type_args.is_empty()
            && bc.consts.iter().any(|c| {
                c.as_term()
                    .is_some_and(|t| self.resolve_active_type_term(t) != t)
            })
        {
            return None;
        }
        let deopts = bc.deopt_count.load(AtomicOrdering::Relaxed);
        let hot = bc.hotness.load(AtomicOrdering::Relaxed);

        let (native, allow_tier_up, allow_osr_loops) = match self.tier {
            ExecutionTier::Tier0Only | ExecutionTier::Tier1Only => return None,
            ExecutionTier::JitBaseline => {
                let engine = self.active_jit_engine();
                let n = engine.get_or_compile_baseline(bc)?;
                (n, false, false)
            }
            ExecutionTier::JitOsr => {
                let engine = self.active_jit_engine();
                let can_osr = deopts < MAX_DEOPTS;
                if can_osr && let Some(n) = engine.get_or_compile_osr(bc) {
                    (n, false, true)
                } else {
                    let n = engine.get_or_compile_baseline(bc)?;
                    (n, false, false)
                }
            }
            ExecutionTier::Auto { .. } => {
                let engine = self.active_jit_engine();
                if !engine.is_enabled() || hot < BASELINE_HOTNESS_THRESHOLD {
                    return None;
                }
                let can_osr = engine.allows_osr() && deopts < MAX_DEOPTS;
                if hot >= OSR_HOTNESS_THRESHOLD && can_osr {
                    if let Some(n) = engine.get_or_compile_osr(bc) {
                        (n, false, true)
                    } else {
                        let n = engine.get_or_compile_baseline(bc)?;
                        (n, false, false)
                    }
                } else {
                    let n = engine.get_or_compile_baseline(bc)?;
                    let want_tier_up = can_osr && !bc.loop_headers.is_empty();
                    (n, want_tier_up, false)
                }
            }
        };

        let initial_steps = self.budget.remaining_steps.min(i64::MAX as u64) as i64;
        let hotness_ptr = (&bc.hotness as *const AtomicU64).cast_mut().cast::<u64>();
        let deopt_ptr = (&bc.deopt_count as *const AtomicU32)
            .cast_mut()
            .cast::<u32>();

        let mut ctx = JitRuntimeCtx {
            regs_ptr: regs.as_mut_ptr().cast::<u64>(),
            slots_ptr: local_slots.as_mut_ptr().cast::<u64>(),
            slots_len: local_slots.len() as u64,
            consts_ptr: bc.consts.as_ptr().cast::<u64>(),
            steps_remaining: initial_steps,
            hotness_ptr,
            deopt_ptr,
            arena_ptr: (&mut self.arena as *mut crate::arena::ComptimeArena).cast::<c_void>(),
            box_f64_fn: helper_box_f64_arena,
            allow_tier_up: u8::from(allow_tier_up),
            allow_osr_loops: u8::from(allow_osr_loops),
            pointer_bits: self.host.target_data().pointer_bits() as u8,
            _pad: 0,
            used_pointer_width: 0,
        };

        let exit = native.invoke(&mut ctx, regs, pc);
        self.target_sensitive |= ctx.used_pointer_width != 0;

        // Synchronize exact spent steps and local slot mutations back to VM state.
        let after_steps = ctx.steps_remaining.max(0) as u64;
        let spent = (initial_steps as u64).saturating_sub(after_steps);
        self.budget.remaining_steps = self.budget.remaining_steps.saturating_sub(spent);
        self.budget.steps_spent = self.budget.steps_spent.saturating_add(spent);
        self.sync_bc_slots_to_frame(bc, local_slots);

        Some(exit)
    }

    #[inline]
    fn should_try_jit_now(&self, bc: &ComptimeBc) -> bool {
        match self.tier {
            ExecutionTier::Tier0Only | ExecutionTier::Tier1Only => false,
            ExecutionTier::JitBaseline | ExecutionTier::JitOsr => true,
            ExecutionTier::Auto { .. } => {
                bc.hotness.load(AtomicOrdering::Relaxed) >= BASELINE_HOTNESS_THRESHOLD
            }
        }
    }

    /// Synchronous Tier-1 + Tier-2 JIT `ComptimeBc` register VM loop.
    pub(crate) fn exec_bytecode_loop(
        &mut self,
        bc: &ComptimeBc,
        body: &Arc<BodyIr>,
    ) -> VmResult<VmVal> {
        self.budget.charge(1)?;
        bc.hotness.fetch_add(16, AtomicOrdering::Relaxed);

        let mut regs = [ComptimeVal::UNINIT; 32];
        let mut local_slots = self.init_bc_local_slots(bc);
        let mut pc: usize = 0;
        let code = &bc.code;
        let mut try_jit = self.should_try_jit_now(bc);

        while pc < code.len() {
            if try_jit {
                try_jit = false;
                if let Some(exit) = self.try_enter_jit(bc, &mut regs, &mut local_slots, pc) {
                    match exit.exit_kind() {
                        JitExitKind::Return => return Ok(ComptimeVal::from_raw(exit.value)),
                        JitExitKind::ReturnUnit | JitExitKind::Finished => {
                            return Ok(ComptimeVal::UNIT);
                        }
                        JitExitKind::BudgetExhausted => return Err(VmError::BudgetExhausted),
                        JitExitKind::TierUp => {
                            pc = exit.pc as usize;
                            try_jit = true;
                            continue;
                        }
                        JitExitKind::InterpretAt | JitExitKind::HostObserve | JitExitKind::Trap => {
                            pc = exit.pc as usize;
                        }
                    }
                }
            }
            if pc >= code.len() {
                break;
            }

            let inst_pc = pc;
            let word = code[inst_pc];
            pc = inst_pc + 1;

            let op = decode_op(word);
            match op {
                bc_op::JMP => {
                    let rel = decode_offset17(word);
                    pc = (inst_pc as isize + rel as isize) as usize;
                }
                bc_op::JMP_FAR => {
                    let rel = decode_offset22(word);
                    pc = (inst_pc as isize + rel as isize) as usize;
                }
                bc_op::JMP_BACK => {
                    self.budget.charge(1)?;
                    bc.hotness.fetch_add(1, AtomicOrdering::Relaxed);
                    let rel = decode_offset17(word);
                    pc = (inst_pc as isize + rel as isize) as usize;
                    if self.arena.should_gc() {
                        self.collect_exec_garbage(&regs, &local_slots);
                    }
                    if self.should_try_jit_now(bc) {
                        try_jit = true;
                    }
                }
                bc_op::JMP_IF => {
                    let cond_reg = decode_dst(word) as usize;
                    let v = self.materialize_val(regs[cond_reg])?;
                    match self.arena.read_bool(self.pool(), v) {
                        Some(true) => {
                            let rel = decode_offset17(word);
                            pc = (inst_pc as isize + rel as isize) as usize;
                        }
                        Some(false) => {}
                        None => {
                            return Err(VmError::TypeMismatch {
                                expected: "bool",
                                detail: format!("branch condition was {v}"),
                            });
                        }
                    }
                }
                bc_op::JMP_IF_NOT => {
                    let cond_reg = decode_dst(word) as usize;
                    let v = self.materialize_val(regs[cond_reg])?;
                    match self.arena.read_bool(self.pool(), v) {
                        Some(false) => {
                            let rel = decode_offset17(word);
                            pc = (inst_pc as isize + rel as isize) as usize;
                        }
                        Some(true) => {}
                        None => {
                            return Err(VmError::TypeMismatch {
                                expected: "bool",
                                detail: format!("branch condition was {v}"),
                            });
                        }
                    }
                }
                bc_op::JMP_IF_NULL => {
                    let cond_reg = decode_dst(word) as usize;
                    if regs[cond_reg].is_null() {
                        let rel = decode_offset17(word);
                        pc = (inst_pc as isize + rel as isize) as usize;
                    }
                }
                bc_op::JMP_IF_NOT_NULL => {
                    let cond_reg = decode_dst(word) as usize;
                    if !regs[cond_reg].is_null() {
                        let rel = decode_offset17(word);
                        pc = (inst_pc as isize + rel as isize) as usize;
                    }
                }
                bc_op::RETURN => {
                    let src = decode_dst(word) as usize;
                    return Ok(regs[src]);
                }
                bc_op::RETURN_UNIT => {
                    return Ok(ComptimeVal::UNIT);
                }
                bc_op::CALL_DIRECT => {
                    let dst = decode_dst(word) as usize;
                    let d = bc.desc_index(word);
                    let callee_slot = bc.wide_descs[d] as usize;
                    let arg_base = bc.wide_descs[d + 1] as usize;
                    let arg_len = bc.wide_descs[d + 2] as usize;
                    let callee_val = local_slots[callee_slot];
                    let mut call_args: SmallVec<[ComptimeVal; 8]> =
                        SmallVec::with_capacity(arg_len);
                    call_args.extend_from_slice(&local_slots[arg_base..arg_base + arg_len]);
                    let root_mark = self.push_exec_gc_roots(&regs, &local_slots, &[callee_val]);
                    for &a in &call_args {
                        if a.is_arena_handle() {
                            self.gc_root_stack.push(a);
                        }
                    }
                    let mut call_res = self.call_vm_value(callee_val, &call_args);
                    self.gc_root_stack.truncate(root_mark);
                    if matches!(call_res, Err(VmError::ArenaBudgetExhausted { .. })) {
                        let reclaimed = self.collect_exec_garbage(&regs, &local_slots);
                        if reclaimed > 0 {
                            let retry_mark =
                                self.push_exec_gc_roots(&regs, &local_slots, &[callee_val]);
                            for &a in &call_args {
                                if a.is_arena_handle() {
                                    self.gc_root_stack.push(a);
                                }
                            }
                            call_res = self.call_vm_value(callee_val, &call_args);
                            self.gc_root_stack.truncate(retry_mark);
                        }
                    }
                    regs[dst] = call_res?;
                    self.sync_frame_to_bc_slots(bc, &mut local_slots);
                    if self.arena.should_gc() {
                        self.collect_exec_garbage(&regs, &local_slots);
                    }
                }
                bc_op::HOST_OBSERVE => {
                    let dst = decode_dst(word) as usize;
                    let d = bc.desc_index(word);
                    let op_id = bc.wide_descs[d];
                    let arg_base = bc.wide_descs[d + 1] as usize;
                    let arg_len = bc.wide_descs[d + 2] as usize;
                    let mut arg_terms: SmallVec<[TermId; 4]> = SmallVec::with_capacity(arg_len);
                    for i in 0..arg_len {
                        let rv = local_slots[arg_base + i];
                        arg_terms.push(self.freeze_to_term(rv, FreezeMode::MaterializeClosed)?);
                    }
                    let req = self.decode_host_request(op_id, &arg_terms)?;
                    match self.host.observe_host_request(&req) {
                        HostObserve::Ready(reply) => {
                            regs[dst] = self.apply_host_reply_to_val(reply)?;
                        }
                        HostObserve::Suspend(sreq) => {
                            return Err(VmError::Suspended(Box::new(sreq)));
                        }
                    }
                }
                _ => {
                    let may_recurse = matches!(
                        op,
                        bc_op::CALL_FULL
                            | bc_op::CALL_INTRINSIC
                            | bc_op::DYN_OP
                            | bc_op::EFFECT_OP
                            | bc_op::QUOTE_CODE
                            | bc_op::SPLICE_CODE
                    );
                    let root_mark = if may_recurse {
                        self.push_exec_gc_roots(&regs, &local_slots, &[])
                    } else {
                        self.gc_root_stack.len()
                    };
                    let mut res = self.exec_bc_non_ctrl_inst(
                        bc,
                        body,
                        word,
                        inst_pc,
                        &mut regs,
                        &mut local_slots,
                    );
                    self.gc_root_stack.truncate(root_mark);
                    if matches!(res, Err(VmError::ArenaBudgetExhausted { .. })) {
                        let reclaimed = self.collect_exec_garbage(&regs, &local_slots);
                        if reclaimed > 0 {
                            let retry_mark = if may_recurse {
                                self.push_exec_gc_roots(&regs, &local_slots, &[])
                            } else {
                                self.gc_root_stack.len()
                            };
                            res = self.exec_bc_non_ctrl_inst(
                                bc,
                                body,
                                word,
                                inst_pc,
                                &mut regs,
                                &mut local_slots,
                            );
                            self.gc_root_stack.truncate(retry_mark);
                        }
                    }
                    res?;
                    if matches!(
                        op,
                        bc_op::CALL_FULL | bc_op::CALL_INTRINSIC | bc_op::LIST_CONCAT
                    ) && self.arena.should_gc()
                    {
                        self.collect_exec_garbage(&regs, &local_slots);
                    }
                    if matches!(op, bc_op::STORE_SLOT) && self.should_try_jit_now(bc) {
                        try_jit = true;
                    }
                }
            }
        }

        Ok(ComptimeVal::UNIT)
    }

    fn push_exec_gc_roots(
        &mut self,
        regs: &[ComptimeVal; 32],
        local_slots: &[ComptimeVal],
        extra: &[ComptimeVal],
    ) -> usize {
        let mark = self.gc_root_stack.len();
        for &r in regs {
            if r.is_arena_handle() {
                self.gc_root_stack.push(r);
            }
        }
        for &s in local_slots {
            if s.is_arena_handle() {
                self.gc_root_stack.push(s);
            }
        }
        for &v in extra {
            if v.is_arena_handle() {
                self.gc_root_stack.push(v);
            }
        }
        mark
    }

    fn collect_exec_garbage(
        &mut self,
        regs: &[ComptimeVal; 32],
        local_slots: &[ComptimeVal],
    ) -> usize {
        let mark = self.push_exec_gc_roots(regs, local_slots, &[]);
        let reclaimed = self.collect_garbage_with_roots(&[]);
        self.gc_root_stack.truncate(mark);
        reclaimed
    }

    /// Capture the full active VM state into an owned `'static` [`SuspendedVmFrame`]
    /// (zero-copy moves of `frames`, `arena`, `slots`, `code_store`, `closures`, `effect_handlers`).
    pub(crate) fn capture_suspended_frame(
        &mut self,
        activations: Vec<BytecodeActivation>,
        resume_action: ResumeAction,
        suspend_count: u32,
    ) -> SuspendedVmFrame {
        let max_arena = self.arena.max_bytes();
        SuspendedVmFrame {
            activations,
            frames: std::mem::take(&mut self.frames),
            arena: std::mem::replace(&mut self.arena, crate::arena::ComptimeArena::new(max_arena)),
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
    pub(crate) fn decode_host_request(
        &self,
        op_id: u32,
        arg_terms: &[TermId],
    ) -> VmResult<HostRequest> {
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

    pub(crate) fn apply_host_reply_to_val(&self, reply: HostReply) -> VmResult<VmVal> {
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

    /// Suspendable Tier-1 + Tier-2 JIT execution loop over an explicit `Vec<BytecodeActivation>`
    /// call stack (`SuspendedVmFrame` Normalization Continuation).
    pub(crate) fn step_bytecode_activations(
        &mut self,
        mut activations: Vec<BytecodeActivation>,
        suspend_count: u32,
    ) -> VmResult<VmStepOutcome<VmVal>> {
        self.budget.charge(1)?;
        let mut try_jit = activations
            .last()
            .is_some_and(|a| self.should_try_jit_now(&a.bytecode));
        loop {
            let Some(top_idx) = activations.len().checked_sub(1) else {
                return Ok(VmStepOutcome::Completed(ComptimeVal::UNIT));
            };

            let bc = Arc::clone(&activations[top_idx].bytecode);
            let body = Arc::clone(&bc.source_body);
            let mut pc = activations[top_idx].pc;

            if try_jit && pc < bc.code.len() {
                try_jit = false;
                let mut regs = activations[top_idx].regs;
                let mut local_slots = std::mem::take(&mut activations[top_idx].local_slots);
                let jit_res = self.try_enter_jit(&bc, &mut regs, &mut local_slots, pc);
                activations[top_idx].regs = regs;
                activations[top_idx].local_slots = local_slots;
                if let Some(exit) = jit_res {
                    match exit.exit_kind() {
                        JitExitKind::Return => {
                            let ret_val = ComptimeVal::from_raw(exit.value);
                            if let Err(err) = self.check_body_postconditions(&body, ret_val) {
                                while activations.pop().is_some() {
                                    self.pop_frame();
                                }
                                return Err(err);
                            }
                            let finished = activations.pop().expect("top activation");
                            self.pop_frame();
                            if let Some(caller) = activations.last_mut() {
                                caller.regs[finished.return_dst] = ret_val;
                                try_jit = self.should_try_jit_now(&caller.bytecode);
                                continue;
                            } else {
                                return Ok(VmStepOutcome::Completed(ret_val));
                            }
                        }
                        JitExitKind::ReturnUnit | JitExitKind::Finished => {
                            if let Err(err) =
                                self.check_body_postconditions(&body, ComptimeVal::UNIT)
                            {
                                while activations.pop().is_some() {
                                    self.pop_frame();
                                }
                                return Err(err);
                            }
                            let finished = activations.pop().expect("top activation");
                            self.pop_frame();
                            if let Some(caller) = activations.last_mut() {
                                caller.regs[finished.return_dst] = ComptimeVal::UNIT;
                                try_jit = self.should_try_jit_now(&caller.bytecode);
                                continue;
                            } else {
                                return Ok(VmStepOutcome::Completed(ComptimeVal::UNIT));
                            }
                        }
                        JitExitKind::BudgetExhausted => {
                            while activations.pop().is_some() {
                                self.pop_frame();
                            }
                            return Err(VmError::BudgetExhausted);
                        }
                        JitExitKind::TierUp => {
                            activations[top_idx].pc = exit.pc as usize;
                            try_jit = true;
                            continue;
                        }
                        JitExitKind::InterpretAt | JitExitKind::HostObserve | JitExitKind::Trap => {
                            pc = exit.pc as usize;
                            activations[top_idx].pc = pc;
                        }
                    }
                }
            }

            if pc >= bc.code.len() {
                if let Err(err) = self.check_body_postconditions(&body, ComptimeVal::UNIT) {
                    while activations.pop().is_some() {
                        self.pop_frame();
                    }
                    return Err(err);
                }
                let finished = activations.pop().expect("top activation");
                self.pop_frame();
                if let Some(caller) = activations.last_mut() {
                    caller.regs[finished.return_dst] = ComptimeVal::UNIT;
                    try_jit = self.should_try_jit_now(&caller.bytecode);
                    continue;
                } else {
                    return Ok(VmStepOutcome::Completed(ComptimeVal::UNIT));
                }
            }

            let inst_pc = pc;
            let word = bc.code[inst_pc];
            activations[top_idx].pc = inst_pc + 1;
            let op = decode_op(word);

            match op {
                bc_op::JMP => {
                    let rel = decode_offset17(word);
                    activations[top_idx].pc = (inst_pc as isize + rel as isize) as usize;
                }
                bc_op::JMP_FAR => {
                    let rel = decode_offset22(word);
                    activations[top_idx].pc = (inst_pc as isize + rel as isize) as usize;
                }
                bc_op::JMP_BACK => {
                    if let Err(err) = self.budget.charge(1) {
                        while activations.pop().is_some() {
                            self.pop_frame();
                        }
                        return Err(err);
                    }
                    bc.hotness.fetch_add(1, AtomicOrdering::Relaxed);
                    let rel = decode_offset17(word);
                    activations[top_idx].pc = (inst_pc as isize + rel as isize) as usize;
                    if self.arena.should_gc() {
                        self.collect_tier1_garbage(&activations, &[]);
                    }
                    if self.should_try_jit_now(&bc) {
                        try_jit = true;
                    }
                }
                bc_op::JMP_IF => {
                    let cond_reg = decode_dst(word) as usize;
                    let v = self.materialize_val(activations[top_idx].regs[cond_reg])?;
                    match self.arena.read_bool(self.pool(), v) {
                        Some(true) => {
                            let rel = decode_offset17(word);
                            activations[top_idx].pc = (inst_pc as isize + rel as isize) as usize;
                        }
                        Some(false) => {}
                        None => {
                            return Err(VmError::TypeMismatch {
                                expected: "bool",
                                detail: format!("branch condition was {v}"),
                            });
                        }
                    }
                }
                bc_op::JMP_IF_NOT => {
                    let cond_reg = decode_dst(word) as usize;
                    let v = self.materialize_val(activations[top_idx].regs[cond_reg])?;
                    match self.arena.read_bool(self.pool(), v) {
                        Some(false) => {
                            let rel = decode_offset17(word);
                            activations[top_idx].pc = (inst_pc as isize + rel as isize) as usize;
                        }
                        Some(true) => {}
                        None => {
                            return Err(VmError::TypeMismatch {
                                expected: "bool",
                                detail: format!("branch condition was {v}"),
                            });
                        }
                    }
                }
                bc_op::JMP_IF_NULL => {
                    let cond_reg = decode_dst(word) as usize;
                    if activations[top_idx].regs[cond_reg].is_null() {
                        let rel = decode_offset17(word);
                        activations[top_idx].pc = (inst_pc as isize + rel as isize) as usize;
                    }
                }
                bc_op::JMP_IF_NOT_NULL => {
                    let cond_reg = decode_dst(word) as usize;
                    if !activations[top_idx].regs[cond_reg].is_null() {
                        let rel = decode_offset17(word);
                        activations[top_idx].pc = (inst_pc as isize + rel as isize) as usize;
                    }
                }
                bc_op::RETURN => {
                    let src = decode_dst(word) as usize;
                    let ret_val = activations[top_idx].regs[src];
                    if let Err(err) = self.check_body_postconditions(&body, ret_val) {
                        while activations.pop().is_some() {
                            self.pop_frame();
                        }
                        return Err(err);
                    }
                    let finished = activations.pop().expect("top activation");
                    self.pop_frame();
                    if let Some(caller) = activations.last_mut() {
                        caller.regs[finished.return_dst] = ret_val;
                        if self.arena.should_gc() {
                            self.collect_tier1_garbage(&activations, &[]);
                        }
                    } else {
                        return Ok(VmStepOutcome::Completed(ret_val));
                    }
                }
                bc_op::RETURN_UNIT => {
                    if let Err(err) = self.check_body_postconditions(&body, ComptimeVal::UNIT) {
                        while activations.pop().is_some() {
                            self.pop_frame();
                        }
                        return Err(err);
                    }
                    let finished = activations.pop().expect("top activation");
                    self.pop_frame();
                    if let Some(caller) = activations.last_mut() {
                        caller.regs[finished.return_dst] = ComptimeVal::UNIT;
                        if self.arena.should_gc() {
                            self.collect_tier1_garbage(&activations, &[]);
                        }
                    } else {
                        return Ok(VmStepOutcome::Completed(ComptimeVal::UNIT));
                    }
                }
                bc_op::HOST_OBSERVE => {
                    let dst = decode_dst(word) as usize;
                    let d = bc.desc_index(word);
                    let op_id = bc.wide_descs[d];
                    let arg_base = bc.wide_descs[d + 1] as usize;
                    let arg_len = bc.wide_descs[d + 2] as usize;
                    let mut arg_terms: SmallVec<[TermId; 4]> = SmallVec::with_capacity(arg_len);
                    for i in 0..arg_len {
                        let rv = activations[top_idx].local_slots[arg_base + i];
                        arg_terms.push(self.freeze_to_term(rv, FreezeMode::MaterializeClosed)?);
                    }
                    let req = self.decode_host_request(op_id, &arg_terms)?;
                    match self.host.observe_host_request(&req) {
                        HostObserve::Ready(reply) => {
                            let val = self.apply_host_reply_to_val(reply)?;
                            activations[top_idx].regs[dst] = val;
                        }
                        HostObserve::Suspend(sreq) => {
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
                bc_op::CALL_DIRECT => {
                    let dst = decode_dst(word) as usize;
                    let d = bc.desc_index(word);
                    let callee_slot = bc.wide_descs[d] as usize;
                    let arg_base = bc.wide_descs[d + 1] as usize;
                    let arg_len = bc.wide_descs[d + 2] as usize;
                    let callee_val = activations[top_idx].local_slots[callee_slot];
                    let mut call_args: SmallVec<[ComptimeVal; 8]> =
                        SmallVec::with_capacity(arg_len);
                    call_args.extend_from_slice(
                        &activations[top_idx].local_slots[arg_base..arg_base + arg_len],
                    );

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
                                    let needs_specialization = !call_args.is_empty()
                                        && self.host.ensure_comptime_body(decl).is_ok_and(|b| {
                                            b.header.flags.intersects(
                                                body_ir::BodyFlags::HAS_QUOTES
                                                    | body_ir::BodyFlags::DEFERRED_TRAIT_GOAL,
                                            )
                                        });
                                    (is_fn && !needs_specialization).then_some(decl)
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
                                if let Err(err) = self.check_body_preconditions(&callee_body) {
                                    self.pop_frame();
                                    while activations.pop().is_some() {
                                        self.pop_frame();
                                    }
                                    return Err(err);
                                }
                                let local_slots = self.init_bc_local_slots(&callee_bc);
                                activations.push(BytecodeActivation {
                                    regs: [ComptimeVal::UNINIT; 32],
                                    local_slots,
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
                        let root_mark = self.push_tier1_gc_roots(&activations, &[callee_val]);
                        for &a in &call_args {
                            if a.is_arena_handle() {
                                self.gc_root_stack.push(a);
                            }
                        }
                        let call_res = self.call_vm_value(callee_val, &call_args);
                        self.gc_root_stack.truncate(root_mark);
                        match call_res {
                            Ok(val) => {
                                activations[top_idx].regs[dst] = val;
                                self.sync_frame_to_bc_slots(
                                    &bc,
                                    &mut activations[top_idx].local_slots,
                                );
                                if self.arena.should_gc() {
                                    self.collect_tier1_garbage(&activations, &[]);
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
                }
                _ => {
                    let dst = decode_dst(word) as usize;
                    let may_recurse = matches!(
                        op,
                        bc_op::CALL_FULL
                            | bc_op::CALL_INTRINSIC
                            | bc_op::DYN_OP
                            | bc_op::EFFECT_OP
                            | bc_op::QUOTE_CODE
                            | bc_op::SPLICE_CODE
                    );
                    let root_mark = if may_recurse {
                        self.push_tier1_gc_roots(&activations, &[])
                    } else {
                        self.gc_root_stack.len()
                    };
                    let mut res = {
                        let top = &mut activations[top_idx];
                        self.exec_bc_non_ctrl_inst(
                            &bc,
                            &body,
                            word,
                            inst_pc,
                            &mut top.regs,
                            &mut top.local_slots,
                        )
                    };
                    self.gc_root_stack.truncate(root_mark);
                    if matches!(res, Err(VmError::ArenaBudgetExhausted { .. })) {
                        let reclaimed = self.collect_tier1_garbage(&activations, &[]);
                        if reclaimed > 0 {
                            let retry_mark = if may_recurse {
                                self.push_tier1_gc_roots(&activations, &[])
                            } else {
                                self.gc_root_stack.len()
                            };
                            res = {
                                let top = &mut activations[top_idx];
                                self.exec_bc_non_ctrl_inst(
                                    &bc,
                                    &body,
                                    word,
                                    inst_pc,
                                    &mut top.regs,
                                    &mut top.local_slots,
                                )
                            };
                            self.gc_root_stack.truncate(retry_mark);
                        }
                    }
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

    fn push_tier1_gc_roots(
        &mut self,
        activations: &[BytecodeActivation],
        extra: &[ComptimeVal],
    ) -> usize {
        let mark = self.gc_root_stack.len();
        for act in activations {
            for &r in &act.regs {
                if r.is_arena_handle() {
                    self.gc_root_stack.push(r);
                }
            }
            for &s in &act.local_slots {
                if s.is_arena_handle() {
                    self.gc_root_stack.push(s);
                }
            }
        }
        for &v in extra {
            if v.is_arena_handle() {
                self.gc_root_stack.push(v);
            }
        }
        mark
    }

    fn collect_tier1_garbage(
        &mut self,
        activations: &[BytecodeActivation],
        extra: &[ComptimeVal],
    ) -> usize {
        let mark = self.push_tier1_gc_roots(activations, extra);
        let reclaimed = self.collect_garbage_with_roots(&[]);
        self.gc_root_stack.truncate(mark);
        reclaimed
    }

    /// Execute any non-control-flow 32-bit `ComptimeBc` instruction (`Format R`, `A`, `C`, `E`).
    ///
    /// **ZERO `EVAL_EXPR_NODE`!**
    fn exec_bc_non_ctrl_inst(
        &mut self,
        bc: &ComptimeBc,
        body: &Arc<BodyIr>,
        word: u32,
        inst_pc: usize,
        regs: &mut [ComptimeVal; 32],
        local_slots: &mut [ComptimeVal],
    ) -> VmResult<()> {
        let op = decode_op(word);
        let dst = decode_dst(word) as usize;
        let src1 = decode_src1(word) as usize;
        let src2 = decode_src2(word) as usize;
        let sub = decode_sub(word);
        let mode = decode_mode(word);
        let imm12 = decode_imm12(word);
        let tid = self.host.tid();

        match op {
            // ── Format R: Arithmetic, Comparisons, Logic, BitVec & Moves ────
            bc_op::INT_ADD
            | bc_op::INT_SUB
            | bc_op::INT_MUL
            | bc_op::INT_DIV
            | bc_op::INT_REM
            | bc_op::INT_WRAPPING_ADD
            | bc_op::INT_WRAPPING_SUB
            | bc_op::INT_WRAPPING_MUL
            | bc_op::INT_WRAPPING_DIV => {
                let l = self.materialize_val(regs[src1])?;
                let r = self.materialize_val(regs[src2])?;
                let int_op = match op {
                    bc_op::INT_ADD => IntegerOp::Add,
                    bc_op::INT_SUB => IntegerOp::Subtract,
                    bc_op::INT_MUL => IntegerOp::Multiply,
                    bc_op::INT_DIV => IntegerOp::DivideTrunc,
                    bc_op::INT_REM => IntegerOp::RemainderTrunc,
                    bc_op::INT_WRAPPING_ADD => IntegerOp::WrappingAdd,
                    bc_op::INT_WRAPPING_SUB => IntegerOp::WrappingSubtract,
                    bc_op::INT_WRAPPING_MUL => IntegerOp::WrappingMultiply,
                    _ => IntegerOp::WrappingDivideTrunc,
                };
                let target = self.host.target_data();
                let mut dom = IntDomain::inline_domain(sub).unwrap_or_else(|| {
                    IntDomain::from_type_term(
                        self.host.pool(),
                        body.ty(bc.source_map[inst_pc]).core,
                    )
                });
                if dom == IntDomain::BigInt && int_op.is_wrapping() {
                    if let Some(d) = self.resolve_active_int_domain() {
                        dom = d;
                    }
                }
                regs[dst] = eval_int_binary_val(
                    &mut self.arena,
                    self.host.pool(),
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    int_op,
                    l,
                    r,
                    dom,
                )?;
            }
            bc_op::INT_NEG => {
                let v = self.materialize_val(regs[src1])?;
                let target = self.host.target_data();
                let dom = IntDomain::inline_domain(sub).unwrap_or_else(|| {
                    IntDomain::from_type_term(
                        self.host.pool(),
                        body.ty(bc.source_map[inst_pc]).core,
                    )
                });
                regs[dst] = eval_int_neg_val(
                    &mut self.arena,
                    self.host.pool(),
                    target,
                    &mut self.budget,
                    &mut self.target_sensitive,
                    v,
                    dom,
                )?;
            }
            bc_op::FLOAT_ADD
            | bc_op::FLOAT_SUB
            | bc_op::FLOAT_MUL
            | bc_op::FLOAT_DIV
            | bc_op::FLOAT_REM => {
                let l = self.materialize_val(regs[src1])?;
                let r = self.materialize_val(regs[src2])?;
                let flt_op = match op {
                    bc_op::FLOAT_ADD => FloatOp::Add,
                    bc_op::FLOAT_SUB => FloatOp::Subtract,
                    bc_op::FLOAT_MUL => FloatOp::Multiply,
                    bc_op::FLOAT_DIV => FloatOp::Divide,
                    _ => FloatOp::Remainder,
                };
                regs[dst] = eval_float_binary_val(
                    &mut self.arena,
                    self.host.pool(),
                    &mut self.budget,
                    flt_op,
                    l,
                    r,
                )?;
            }
            bc_op::FLOAT_NEG => {
                let v = self.materialize_val(regs[src1])?;
                regs[dst] =
                    eval_float_neg_val(&mut self.arena, self.host.pool(), &mut self.budget, v)?;
            }
            bc_op::CMP_EQ => {
                let l = self.materialize_val(regs[src1])?;
                let r = self.materialize_val(regs[src2])?;
                regs[dst] =
                    eval_scalar_eq_val(&self.arena, self.host.pool(), &mut self.budget, l, r)?;
            }
            bc_op::CMP_NE => {
                let l = self.materialize_val(regs[src1])?;
                let r = self.materialize_val(regs[src2])?;
                let eq = eval_scalar_eq_val(&self.arena, self.host.pool(), &mut self.budget, l, r)?;
                regs[dst] = ComptimeVal::bool(eq != ComptimeVal::TRUE);
            }
            bc_op::CMP_LT | bc_op::CMP_LE | bc_op::CMP_GT | bc_op::CMP_GE => {
                let l = self.materialize_val(regs[src1])?;
                let r = self.materialize_val(regs[src2])?;
                let cmp_op = match op {
                    bc_op::CMP_LT => IntegerOp::Less,
                    bc_op::CMP_LE => IntegerOp::LessEqual,
                    bc_op::CMP_GT => IntegerOp::Greater,
                    _ => IntegerOp::GreaterEqual,
                };
                regs[dst] = eval_scalar_cmp_val(
                    &self.arena,
                    self.host.pool(),
                    &mut self.budget,
                    cmp_op,
                    l,
                    r,
                )?;
            }
            bc_op::TEMPLATE_EQ | bc_op::TYPE_EQUAL => {
                let l = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                let r = self.freeze_to_term(regs[src2], FreezeMode::MaterializeClosed)?;
                regs[dst] = ComptimeVal::bool(eval_type_equal(l, r) == TermId::VAL_TRUE);
            }
            bc_op::BIT_EQ => {
                let l = self.materialize_val(regs[src1])?;
                let r = self.materialize_val(regs[src2])?;
                regs[dst] = eval_bit_eq_val(&self.arena, self.pool(), l, r)?;
            }
            bc_op::NOT => {
                let v = self.materialize_val(regs[src1])?;
                if let Some(b) = self.arena.read_bool(self.pool(), v) {
                    regs[dst] = ComptimeVal::bool(!b);
                } else {
                    let bv = try_read_bitvec_val(&self.arena, self.pool(), v).ok_or_else(|| {
                        VmError::TypeMismatch {
                            expected: "bool or BitVec",
                            detail: format!("got {v}"),
                        }
                    })?;
                    let inv = self.budget.with_runtime_budget(|b| bv.not(b))?;
                    regs[dst] = self.arena.alloc_bitvec(&inv)?;
                }
            }
            bc_op::MOV => {
                regs[dst] = regs[src1];
            }
            bc_op::SWAP => {
                regs.swap(dst, src1);
            }
            bc_op::BIT_INDEX => {
                let v = self.materialize_val(regs[src1])?;
                let i = self.materialize_val(regs[src2])?;
                regs[dst] = eval_bit_index_val(
                    &mut self.arena,
                    self.host.pool(),
                    &mut self.budget,
                    v,
                    i,
                    sub != 0,
                )?;
            }
            bc_op::BIT_CONCAT => {
                let l = self.materialize_val(regs[src1])?;
                let r = self.materialize_val(regs[src2])?;
                regs[dst] =
                    eval_bit_concat_val(&mut self.arena, self.host.pool(), &mut self.budget, l, r)?;
            }
            bc_op::BIT_AND => {
                let l = self.materialize_val(regs[src1])?;
                let r = self.materialize_val(regs[src2])?;
                let lbv = try_read_bitvec_val(&self.arena, self.pool(), l).ok_or_else(|| {
                    VmError::TypeMismatch {
                        expected: "BitVec",
                        detail: format!("got {l}"),
                    }
                })?;
                let rbv = try_read_bitvec_val(&self.arena, self.pool(), r).ok_or_else(|| {
                    VmError::TypeMismatch {
                        expected: "BitVec",
                        detail: format!("got {r}"),
                    }
                })?;
                let out = self.budget.with_runtime_budget(|b| lbv.and(&rbv, b))?;
                regs[dst] = self.arena.alloc_bitvec(&out)?;
            }
            bc_op::BIT_OR => {
                let l = self.materialize_val(regs[src1])?;
                let r = self.materialize_val(regs[src2])?;
                let lbv = try_read_bitvec_val(&self.arena, self.pool(), l).ok_or_else(|| {
                    VmError::TypeMismatch {
                        expected: "BitVec",
                        detail: format!("got {l}"),
                    }
                })?;
                let rbv = try_read_bitvec_val(&self.arena, self.pool(), r).ok_or_else(|| {
                    VmError::TypeMismatch {
                        expected: "BitVec",
                        detail: format!("got {r}"),
                    }
                })?;
                let out = self.budget.with_runtime_budget(|b| lbv.or(&rbv, b))?;
                regs[dst] = self.arena.alloc_bitvec(&out)?;
            }
            bc_op::LIST_INDEX => {
                let l = self.materialize_val(regs[src1])?;
                let i = self.materialize_val(regs[src2])?;
                regs[dst] = eval_type_list_index_val(&self.arena, self.pool(), l, i)?;
            }

            // ── Format A: Constants, Slots, Place Assignment, Conversions ───
            bc_op::LOAD => {
                let val = if mode == bc_mode::CONST {
                    bc.consts[imm12 as usize]
                } else {
                    let d = bc.desc_index(word);
                    bc.consts[bc.wide_descs[d] as usize]
                };
                // Resolve `const` declarations lazily if constant is a `ValFunction` pointing to a Const
                // or a contextual `build.*` sentinel (`build_mode`, `build_target`, `build_features`,
                // `build_package_metadata`).
                if let Some(t) = val.as_term() {
                    let rt = self.resolve_active_type_term(t);
                    if let Some(ctx_val) =
                        self.try_resolve_contextual_build_val(rt, TermId::ANY_TYPE)?
                    {
                        regs[dst] = ctx_val;
                        return Ok(());
                    }
                    if rt != t {
                        regs[dst] = ComptimeVal::term(rt);
                        return Ok(());
                    }
                    if let TermData::ValFunction { decl, args } = self.pool().view(t) {
                        if args.is_empty() {
                            if let Ok(meta) = self.host.ensure_decl_meta(decl) {
                                if meta.kind == fcu::DeclKind::Const {
                                    let cval = self.host.ensure_const_val(decl)?;
                                    if let Some(ctx_val) =
                                        self.try_resolve_contextual_build_val(cval.val, cval.ty)?
                                    {
                                        regs[dst] = ctx_val;
                                        return Ok(());
                                    }
                                    regs[dst] = ComptimeVal::term(cval.val);
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
                regs[dst] = val;
            }
            bc_op::LOAD_UNIT => regs[dst] = ComptimeVal::UNIT,
            bc_op::LOAD_TRUE => regs[dst] = ComptimeVal::TRUE,
            bc_op::LOAD_FALSE => regs[dst] = ComptimeVal::FALSE,
            bc_op::LOAD_NULL => regs[dst] = ComptimeVal::NULL,
            bc_op::LOAD_SLOT => {
                let slot = if mode == bc_mode::SLOT {
                    imm12 as usize
                } else {
                    let d = bc.desc_index(word);
                    bc.wide_descs[d] as usize
                };
                if slot >= bc.body_local_count as usize {
                    regs[dst] = local_slots[slot];
                } else {
                    let v = local_slots[slot];
                    if !v.is_uninit() && !v.is_slot_ref() {
                        if v.is_arena_handle() {
                            self.arena.mark_shared(v);
                        }
                        regs[dst] = v;
                    } else {
                        regs[dst] = self.read_local_val(LocalIdx(slot as u32))?;
                    }
                }
            }
            bc_op::STORE_SLOT => {
                let slot = if mode == bc_mode::SLOT {
                    imm12 as usize
                } else {
                    let d = bc.desc_index(word);
                    bc.wide_descs[d] as usize
                };
                let val = regs[dst];
                if slot >= bc.body_local_count as usize {
                    local_slots[slot] = val;
                } else {
                    self.init_local(body, LocalIdx(slot as u32), val)?;
                    local_slots[slot] = val;
                }
            }
            bc_op::ASSIGN_SLOT => {
                let slot = if mode == bc_mode::SLOT {
                    imm12 as usize
                } else {
                    let d = bc.desc_index(word);
                    bc.wide_descs[d] as usize
                };
                let val = regs[dst];
                if slot >= bc.body_local_count as usize {
                    local_slots[slot] = val;
                } else {
                    let materialized = self.materialize_val(val)?;
                    self.ensure_local_capacity(LocalIdx(slot as u32));
                    let binding = self.frames.last().expect("active frame").locals[slot];
                    match binding {
                        LocalBinding::Val(old) if !old.is_slot_ref() => {
                            self.frames.last_mut().expect("active frame").locals[slot] =
                                LocalBinding::Val(materialized);
                            local_slots[slot] = materialized;
                        }
                        _ => {
                            self.assign_local(body, LocalIdx(slot as u32), materialized)?;
                            local_slots[slot] = ComptimeVal::UNINIT;
                        }
                    }
                }
            }
            bc_op::ASSIGN_PLACE => {
                self.sync_bc_slots_to_frame(bc, local_slots);
                let d = bc.desc_index(word);
                let root = LocalIdx(bc.wide_descs[d]);
                let flen = bc.wide_descs[d + 1] as usize;
                let mut segs: SmallVec<[FieldPathSeg; 8]> = SmallVec::with_capacity(flen);
                for i in 0..flen {
                    let owner_raw = bc.wide_descs[d + 2 + i * 2];
                    let fidx = bc.wide_descs[d + 2 + i * 2 + 1];
                    segs.push(FieldPathSeg {
                        owner: DeclId(owner_raw),
                        field_index: fidx,
                    });
                }
                self.assign_place(body, root, &segs, regs[src1])?;
                self.sync_frame_to_bc_slots(bc, local_slots);
            }
            bc_op::UNARY_CONV => {
                let d = bc.desc_index(word);
                let conv = UnaryConvOp::from_u8(bc.wide_descs[d] as u8)
                    .ok_or(VmError::UnsupportedOp(RawOp::UNARY_CONV))?;
                let ty = TermId(bc.wide_descs[d + 1]);
                let v = self.materialize_val(regs[src1])?;
                if let Some(conv_val) = self.try_eval_nominal_unary_conv(conv, v, ty)? {
                    regs[dst] = conv_val;
                } else {
                    let target = self.host.target_data();
                    regs[dst] = eval_unary_conv_val(
                        &mut self.arena,
                        self.host.pool(),
                        tid,
                        target,
                        &mut self.budget,
                        &mut self.target_sensitive,
                        conv,
                        v,
                        ty,
                    )?;
                }
            }

            // ── Fields, Lists, BitVec Slices, Pattern Testing ───────────────
            bc_op::LOAD_FIELD => {
                let d = bc.desc_index(word);
                let field_idx = bc.wide_descs[d];
                let opt_decl = OptDeclId(bc.wide_descs[d + 1]);
                let v = self.materialize_val(regs[src1])?;
                self.record_field_read_provenance(v, field_idx);
                regs[dst] =
                    eval_field_read_val(&self.arena, self.pool(), v, field_idx, opt_decl.get())?;
            }
            bc_op::LOAD_NAMED_FIELD => {
                let d = bc.desc_index(word);
                let sym = SymId(bc.wide_descs[d]);
                let v = self.materialize_val(regs[src1])?;
                regs[dst] = self.read_named_field_val_resolved(v, sym)?;
            }
            bc_op::LIST_CONCAT => {
                let d = bc.desc_index(word);
                let rr = bc.wide_descs[d] as usize;
                let ty = TermId(bc.wide_descs[d + 1]);
                let l = self.materialize_val(regs[src1])?;
                let r = self.materialize_val(regs[rr])?;
                let pool = self.host.pool();
                regs[dst] = eval_list_concat_val(&mut self.arena, pool, l, r, ty)?;
            }
            bc_op::BIT_SLICE => {
                let d = bc.desc_index(word);
                let start = bc.wide_descs[d];
                let end = bc.wide_descs[d + 1];
                let v = self.materialize_val(regs[src1])?;
                regs[dst] = eval_bit_slice_val(
                    &mut self.arena,
                    self.host.pool(),
                    &mut self.budget,
                    v,
                    start,
                    end,
                )?;
            }
            bc_op::BIT_WINDOW => {
                let d = bc.desc_index(word);
                let base = bc.wide_descs[d] as usize;
                let v = self.materialize_val(local_slots[base])?;
                let s = self.materialize_val(local_slots[base + 1])?;
                let e = self.materialize_val(local_slots[base + 2])?;
                regs[dst] = eval_bit_window_val(
                    &mut self.arena,
                    self.host.pool(),
                    &mut self.budget,
                    v,
                    s,
                    e,
                    TermId(bc.wide_descs[d + 1]),
                )?;
            }
            bc_op::BIT_ASSIGN => {
                self.sync_bc_slots_to_frame(bc, local_slots);
                let d = bc.desc_index(word);
                let root = LocalIdx(bc.wide_descs[d]);
                let start = bc.wide_descs[d + 1];
                let flen = bc.wide_descs[d + 3] as usize;
                let mut segs: SmallVec<[FieldPathSeg; 8]> = SmallVec::with_capacity(flen);
                for i in 0..flen {
                    segs.push(FieldPathSeg {
                        owner: DeclId(bc.wide_descs[d + 4 + i * 2]),
                        field_index: bc.wide_descs[d + 4 + i * 2 + 1],
                    });
                }
                let rhs = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                let cur = self.read_place_term(root, &segs)?;
                let updated = eval_bit_replace(
                    self.host.pool(),
                    tid,
                    &mut self.budget,
                    cur,
                    start as usize,
                    rhs,
                )?;
                self.assign_place(body, root, &segs, ComptimeVal::term(updated))?;
                self.sync_frame_to_bc_slots(bc, local_slots);
            }
            bc_op::BIT_UPDATE => {
                self.sync_bc_slots_to_frame(bc, local_slots);
                let d = bc.desc_index(word);
                let expr = ExprId(bc.wide_descs[d]);
                let base = bc.wide_descs[d + 1] as usize;
                let count = bc.wide_descs[d + 2] as usize;
                let rhs = self.freeze_to_term(local_slots[base], FreezeMode::MaterializeClosed)?;
                let mut offsets = SmallVec::<[usize; 2]>::new();
                for &input in &local_slots[base + 1..base + count] {
                    let val = self.materialize_val(input)?;
                    offsets.push(crate::val_ops::read_usize_val(
                        &self.arena,
                        self.pool(),
                        val,
                    )?);
                }
                if let ExprView::BitUpdate {
                    place, selections, ..
                } = body.expr_view(expr)
                {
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
                    self.assign_place(body, place.root, &segs, ComptimeVal::term(updated))?;
                    self.sync_frame_to_bc_slots(bc, local_slots);
                }
            }
            bc_op::MATCH_TEST_PAT => {
                let d = bc.desc_index(word);
                let pat = PatId(bc.wide_descs[d]);
                let scrut_slot = bc.wide_descs[d + 1] as usize;
                let scrut_val = local_slots[scrut_slot];
                let scrut_term = self.freeze_to_term(scrut_val, FreezeMode::MaterializeClosed)?;
                let mut bindings: SmallVec<[(LocalIdx, TermId); 8]> = SmallVec::new();
                let matched = self.match_pat_in_body(body, pat, scrut_term, &mut bindings)?;
                if matched {
                    for (local, bterm) in bindings {
                        let bval = ComptimeVal::term(bterm);
                        self.init_local(body, local, bval)?;
                        if local.index() < local_slots.len() {
                            local_slots[local.index()] = bval;
                        }
                    }
                    regs[dst] = ComptimeVal::TRUE;
                } else {
                    regs[dst] = ComptimeVal::FALSE;
                }
            }

            // ── Aggregates, Optionals, ErrorResults, Closures (Arena!) ──────
            bc_op::NEW_TUPLE => {
                let d = bc.desc_index(word);
                let base = bc.wide_descs[d] as usize;
                let len = bc.wide_descs[d + 1] as usize;
                let mut elems = Vec::with_capacity(len);
                for i in 0..len {
                    elems.push(self.materialize_val(local_slots[base + i])?);
                }
                regs[dst] = self.arena.alloc_tuple(elems)?;
            }
            bc_op::NEW_LIST => {
                let d = bc.desc_index(word);
                let ty = TermId(bc.wide_descs[d]);
                let base = bc.wide_descs[d + 1] as usize;
                let len = bc.wide_descs[d + 2] as usize;
                let mut elems = Vec::with_capacity(len);
                for i in 0..len {
                    elems.push(self.materialize_val(local_slots[base + i])?);
                }
                regs[dst] = self.arena.alloc_list(ty, elems)?;
            }
            bc_op::NEW_RECORD => {
                let d = bc.desc_index(word);
                let ty = TermId(bc.wide_descs[d]);
                let base = bc.wide_descs[d + 1] as usize;
                let len = bc.wide_descs[d + 2] as usize;
                let mut fields = Vec::with_capacity(len);
                for i in 0..len {
                    fields.push(self.materialize_val(local_slots[base + i])?);
                }
                let decl = nominal_decl_of(self.pool(), ty);
                regs[dst] = self.arena.alloc_struct(ty, decl, fields)?;
            }
            bc_op::NEW_ANON_RECORD => {
                let d = bc.desc_index(word);
                let ty = TermId(bc.wide_descs[d]);
                let base = bc.wide_descs[d + 1] as usize;
                let len = bc.wide_descs[d + 2] as usize;
                let names_from_ty: SmallVec<[SymId; 4]> = match self.pool().view(ty) {
                    TermData::Record(entries) => entries.into_iter().map(|(n, _)| n).collect(),
                    _ => SmallVec::new(),
                };
                let mut names: SmallVec<[SymId; 4]> = SmallVec::with_capacity(len);
                let mut fields = Vec::with_capacity(len);
                for i in 0..len {
                    names.push(names_from_ty.get(i).copied().unwrap_or(SymId::EMPTY));
                    fields.push(self.materialize_val(local_slots[base + i])?);
                }
                regs[dst] = self.arena.alloc_anon_record(names, fields)?;
            }
            bc_op::NEW_OBJECT => {
                let d = bc.desc_index(word);
                let base = bc.wide_descs[d] as usize;
                let len = bc.wide_descs[d + 1] as usize;
                let mut names = Vec::with_capacity(len);
                let mut types = Vec::with_capacity(len);
                let mut fields = Vec::with_capacity(len);
                for i in 0..len {
                    let opt_sym = semantic_pool::OptSymId(bc.wide_descs[d + 2 + i * 2]);
                    let raw_ty = TermId(bc.wide_descs[d + 2 + i * 2 + 1]);
                    let resolved_ty = self.resolve_active_type_term(raw_ty);
                    let v = self.materialize_val(local_slots[base + i])?;
                    let is_obj_val = matches!(
                        self.arena.get(v),
                        Some(crate::arena::ArenaObj::Object { .. })
                    ) || v
                        .as_term()
                        .is_some_and(|t| matches!(self.pool().view(t), TermData::ValRecord(_)));
                    let ety = if is_obj_val
                        && matches!(self.pool().view(resolved_ty), TermData::Record(_))
                    {
                        TermId::OBJECT
                    } else if resolved_ty != TermId::ANY_TYPE {
                        resolved_ty
                    } else {
                        self.arena.infer_val_type(self.pool(), tid, v)
                    };
                    names.push(opt_sym.get());
                    types.push(ety);
                    fields.push(v);
                }
                regs[dst] = self.arena.alloc_typed_object(names, types, fields)?;
            }
            bc_op::NEW_VARIANT => {
                let d = bc.desc_index(word);
                let ty = TermId(bc.wide_descs[d]);
                let vidx = bc.wide_descs[d + 1];
                let base = bc.wide_descs[d + 2] as usize;
                let len = bc.wide_descs[d + 3] as usize;
                let mut fields = Vec::with_capacity(len);
                for i in 0..len {
                    fields.push(self.materialize_val(local_slots[base + i])?);
                }
                let decl = nominal_decl_of(self.pool(), ty);
                if !fields.is_empty() {
                    self.validate_pattern_enum_variant_fields(decl, vidx, &fields)?;
                }
                regs[dst] = self.arena.alloc_enum(ty, decl, vidx, fields)?;
            }
            bc_op::NEW_CLOSURE => {
                let d = bc.desc_index(word);
                let expr = ExprId(bc.wide_descs[d]);
                let base = bc.wide_descs[d + 1] as usize;
                let cap_len = bc.wide_descs[d + 2] as usize;
                if let ExprView::Closure {
                    body: cl_body,
                    parameters,
                    captures,
                } = body.expr_view(expr)
                {
                    let mut cap_vals: SmallVec<[(LocalIdx, Arc<parking_lot::Mutex<TermId>>); 4]> =
                        SmallVec::with_capacity(cap_len);
                    for (i, cap) in captures.iter().enumerate() {
                        self.check_capture_not_active_value_ref(body, cap)?;
                        let frozen =
                            self.freeze_to_term(local_slots[base + i], FreezeMode::StrictClosed)?;
                        // Fresh by-value capture cell per closure literal (`docs/comptime/index.md` L188).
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
                    regs[dst] = ComptimeVal::term(handle);
                }
            }
            bc_op::OPT_PRESENT => {
                let d = bc.desc_index(word);
                let ty = TermId(bc.wide_descs[d]);
                let v = self.materialize_val(regs[src1])?;
                regs[dst] = eval_optional_present_val(&mut self.arena, v, ty)?;
            }
            bc_op::OPT_ABSENT => {
                let d = bc.desc_index(word);
                let ty = TermId(bc.wide_descs[d]);
                regs[dst] = eval_optional_absent_val(&mut self.arena, ty)?;
            }
            bc_op::ERR_CONVERT => {
                let d = bc.desc_index(word);
                let conv = ErrorConversion::from_u8(bc.wide_descs[d] as u8)
                    .ok_or(VmError::UnsupportedOp(RawOp::ERROR_CONVERT))?;
                let ty = TermId(bc.wide_descs[d + 1]);
                let v = self.materialize_val(regs[src1])?;
                let pool = self.host.pool();
                regs[dst] = eval_error_convert_val(&mut self.arena, pool, tid, conv, v, ty)?;
            }

            // ── Calls (Full with ComptimeReference*), Intrinsics, Dyn ───────
            bc_op::CALL_FULL => {
                self.sync_bc_slots_to_frame(bc, local_slots);
                let d = bc.desc_index(word);
                let callee_slot = bc.wide_descs[d] as usize;
                let arg_slots_base = bc.wide_descs[d + 1] as usize;
                let arg_len = bc.wide_descs[d + 2] as usize;
                let callee_val = local_slots[callee_slot];
                let mut call_args: SmallVec<[ComptimeVal; 8]> = SmallVec::with_capacity(arg_len);
                for i in 0..arg_len {
                    let meta = bc.wide_descs[d + 4 + i * 2];
                    let arg_expr = ExprId(bc.wide_descs[d + 4 + i * 2 + 1]);
                    let passing = match meta & 0x3 {
                        1 => ArgumentPassing::ComptimeReference,
                        2 => ArgumentPassing::ComptimeReferenceNoRebind,
                        _ => ArgumentPassing::Value,
                    };
                    let v = match passing {
                        ArgumentPassing::Value => local_slots[arg_slots_base + i],
                        ArgumentPassing::ComptimeReference => {
                            let ref_id = self.eval_expr_as_slot_ref(body, arg_expr, true)?;
                            ComptimeVal::slot_ref(ref_id)
                        }
                        ArgumentPassing::ComptimeReferenceNoRebind => {
                            let ref_id = self.eval_expr_as_slot_ref(body, arg_expr, false)?;
                            ComptimeVal::slot_ref(ref_id)
                        }
                    };
                    call_args.push(v);
                }
                regs[dst] = self.call_vm_value(callee_val, &call_args)?;
                self.sync_frame_to_bc_slots(bc, local_slots);
            }
            bc_op::CALL_INTRINSIC => {
                let d = bc.desc_index(word);
                let expr = ExprId(bc.wide_descs[d]);
                let slots_base = bc.wide_descs[d + 1] as usize;
                let argc = bc.wide_descs[d + 2] as usize;
                let is_slot_mut = bc.wide_descs[d + 3] != 0;
                let ty = body.ty(expr).core;

                if let ExprView::Intrinsic {
                    family,
                    variant,
                    binding,
                    inputs,
                    ..
                } = body.expr_view(expr)
                {
                    if matches!(family.0, 0x4249_4C54 | 0xFFFF_FFFE) {
                        let bname = self.pool().sym_str(SymId(variant)).to_string();
                        let mut arg_vals: SmallVec<[ComptimeVal; 4]> =
                            SmallVec::with_capacity(argc);
                        for i in 0..argc {
                            arg_vals.push(self.materialize_val(local_slots[slots_base + i])?);
                        }
                        regs[dst] = self.eval_named_builtin_intrinsic_val(&bname, &arg_vals, ty)?;
                    } else if family == DeclId(0x494E_5452)
                        || binding
                            .is_some_and(|b| b.sig_kind == body_ir::IntrinsicSigKind::TargetTag)
                    {
                        let iname = self.pool().sym_str(SymId(variant)).to_string();
                        if binding
                            .is_some_and(|b| b.sig_kind == body_ir::IntrinsicSigKind::TargetTag)
                        {
                            let anchor = self
                                .host
                                .fcu()
                                .and_then(|fcu| fcu.decls.builtin_anchor(family))
                                .or_else(|| {
                                    binding
                                        .and_then(|b| fcu::BuiltinAttrId::from_code(b.operation_id))
                                });
                            if !anchor.is_some_and(|a| a.is_comptime_intrinsic_family()) {
                                return Err(VmError::PhaseMismatch {
                                    op: "intrinsic",
                                    detail: "intrinsic has no comptime builtin identity",
                                });
                            }
                        }
                        let mut arg_vals: SmallVec<[ComptimeVal; 4]> =
                            SmallVec::with_capacity(argc);
                        for i in 0..argc {
                            arg_vals.push(self.materialize_val(local_slots[slots_base + i])?);
                        }
                        let arg0_ty = inputs.get(0).map(|e| body.ty(e).core).unwrap_or(ty);
                        regs[dst] =
                            self.eval_target_intrinsic_val(&iname, &arg_vals, arg0_ty, ty)?;
                    } else {
                        let op_id = binding.map_or(variant, |b| b.operation_id);
                        if is_slot_mut {
                            self.sync_bc_slots_to_frame(bc, local_slots);
                            regs[dst] = self.exec_slot_mut_intrinsic_bc(
                                body,
                                op_id,
                                inputs,
                                &local_slots[slots_base..slots_base + argc],
                                ty,
                            )?;
                            self.sync_frame_to_bc_slots(bc, local_slots);
                        } else {
                            let arg_vals: SmallVec<[ComptimeVal; 4]> =
                                (0..argc).map(|i| local_slots[slots_base + i]).collect();
                            regs[dst] =
                                self.exec_pure_intrinsic_bc(body, op_id, inputs, &arg_vals, ty)?;
                        }
                    }
                }
            }
            bc_op::DYN_OP => {
                let expr = bc.source_map.get(inst_pc).copied().unwrap_or(ExprId::NONE);
                let raw = if expr.is_some() {
                    body.op(expr)
                } else {
                    RawOp::DYN_CALL
                };
                return Err(VmError::PhaseMismatch {
                    op: raw.mnemonic(),
                    detail: "dynamic trait objects are runtime-only",
                });
            }

            // ── Types, Normal Forms, Reflection, Synthesis, Predicates, CMTT ─
            bc_op::TYPE_CTOR => {
                let d = bc.desc_index(word);
                let sub_op = bc.wide_descs[d];
                match sub_op {
                    type_ctor_sub::TYPE_UNARY => {
                        let op_u = TypeUnaryOp::from_u8(bc.wide_descs[d + 1] as u8)
                            .ok_or(VmError::UnsupportedOp(RawOp::TYPE_UNARY))?;
                        let operand =
                            self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let res = eval_type_unary(self.pool(), tid, op_u, operand)?;
                        regs[dst] = ComptimeVal::term(res);
                    }
                    type_ctor_sub::TRAIT_OBJECT_TYPE => {
                        let iface = DeclId(bc.wide_descs[d + 1]);
                        let base = bc.wide_descs[d + 2] as usize;
                        let len = bc.wide_descs[d + 3] as usize;
                        let mut arg_terms: SmallVec<[TermId; 4]> = SmallVec::with_capacity(len);
                        for i in 0..len {
                            arg_terms.push(self.freeze_to_term(
                                local_slots[base + i],
                                FreezeMode::MaterializeClosed,
                            )?);
                        }
                        regs[dst] = ComptimeVal::term(self.pool().intern_term(
                            tid,
                            &TermKey::TraitObject {
                                interface: iface,
                                args: &arg_terms,
                            },
                        ));
                    }
                    type_ctor_sub::CLOSURE_TYPE => {
                        let base = bc.wide_descs[d + 1] as usize;
                        let len = bc.wide_descs[d + 2] as usize;
                        let sig = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let mut env: SmallVec<[TermId; 4]> = SmallVec::with_capacity(len);
                        for i in 0..len {
                            env.push(self.freeze_to_term(
                                local_slots[base + i],
                                FreezeMode::MaterializeClosed,
                            )?);
                        }
                        regs[dst] = ComptimeVal::term(self.pool().intern_term(
                            tid,
                            &TermKey::Closure {
                                environment: &env,
                                signature: sig,
                            },
                        ));
                    }
                    type_ctor_sub::FUNCTION_TYPE => {
                        let expr = ExprId(bc.wide_descs[d + 1]);
                        let base = bc.wide_descs[d + 2] as usize;
                        let len = bc.wide_descs[d + 3] as usize;
                        let mut param_tys: SmallVec<[TermId; 8]> = SmallVec::with_capacity(len);
                        for i in 0..len {
                            param_tys.push(self.freeze_to_term(
                                local_slots[base + i],
                                FreezeMode::MaterializeClosed,
                            )?);
                        }
                        if let ExprView::FunctionType {
                            comptime,
                            comptime_parameters,
                            ..
                        } = body.expr_view(expr)
                        {
                            let ct_flags: SmallVec<[bool; 8]> =
                                (0..len).map(|i| comptime_parameters.get(i)).collect();
                            regs[dst] = ComptimeVal::term(eval_function_type(
                                self.pool(),
                                tid,
                                comptime,
                                &ct_flags,
                                &param_tys,
                                TermId::UNIT,
                            ));
                        }
                    }
                    type_ctor_sub::FUNCTION_RESULT_TYPE => {
                        let rr = bc.wide_descs[d + 1] as usize;
                        let sig = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let res = self.freeze_to_term(regs[rr], FreezeMode::MaterializeClosed)?;
                        let updated = match self.pool().view(sig) {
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
                            _ => sig,
                        };
                        regs[dst] = ComptimeVal::term(updated);
                    }
                    type_ctor_sub::NOMINAL_TYPE
                    | type_ctor_sub::WITH_TYPE_INPUTS
                    | type_ctor_sub::CHECK_TYPE_ALIAS => {
                        self.sync_bc_slots_to_frame(bc, local_slots);
                        let expr = ExprId(bc.wide_descs[d + 1]);
                        regs[dst] = match self.eval_tier0_types(body, expr)? {
                            crate::vm::EvalFlow::Value(v) => v,
                            _ => {
                                return Err(VmError::InvalidControlFlow(
                                    "unexpected control flow in type constructor",
                                ));
                            }
                        };
                        self.sync_frame_to_bc_slots(bc, local_slots);
                    }
                    _ => return Err(VmError::UnsupportedOp(RawOp::TYPE_UNARY)),
                }
            }
            bc_op::NORMAL_FORM_CTOR => {
                let d = bc.desc_index(word);
                let sub_op = bc.wide_descs[d];
                let expr = ExprId(bc.wide_descs[d + 1]);
                match sub_op {
                    nf_ctor_sub::NORMAL_FORM_TYPE => {
                        if let ExprView::NormalFormType {
                            head, arguments, ..
                        } = body.expr_view(expr)
                        {
                            let mut raw_args: SmallVec<[TermId; 8]> =
                                SmallVec::with_capacity(arguments.len());
                            for a in arguments.iter() {
                                raw_args.push(self.eval_nf_arg(body, a)?);
                            }
                            let final_args = self.canonicalize_variadic_nf_args(head, &raw_args);
                            regs[dst] = ComptimeVal::term(
                                self.eval_normal_form_with_role(head, &final_args),
                            );
                        }
                    }
                    nf_ctor_sub::APPLY_NORMAL_FORM => {
                        let callee_val = regs[src1];
                        let callee_term =
                            self.freeze_to_term(callee_val, FreezeMode::MaterializeClosed)?;
                        if let ExprView::ApplyNormalForm { arguments, .. } = body.expr_view(expr) {
                            let mut raw_args: SmallVec<[TermId; 8]> =
                                SmallVec::with_capacity(arguments.len());
                            for a in arguments.iter() {
                                raw_args.push(self.eval_nf_arg(body, a)?);
                            }
                            if let TermData::ValFunction { decl, .. } =
                                self.pool().view(callee_term)
                            {
                                regs[dst] = self.eval_apply_normal_form_fn(decl, &raw_args)?;
                            } else {
                                let vm_args: SmallVec<[ComptimeVal; 8]> =
                                    raw_args.into_iter().map(ComptimeVal::term).collect();
                                regs[dst] = self.call_vm_value(callee_val, &vm_args)?;
                            }
                        }
                    }
                    nf_ctor_sub::FUNCTION_INSTANCE
                    | nf_ctor_sub::TRAIT_METHOD
                    | nf_ctor_sub::ASSOCIATED_VALUE
                    | nf_ctor_sub::COMPTIME_FN_INSTANCE
                    | nf_ctor_sub::PLANNED_FN_INSTANCE => {
                        regs[dst] = match self.eval_tier0_aggregates(body, expr)? {
                            crate::vm::EvalFlow::Value(v) => v,
                            _ => {
                                return Err(VmError::InvalidControlFlow(
                                    "unexpected control flow in normal-form instance",
                                ));
                            }
                        };
                        self.sync_frame_to_bc_slots(bc, local_slots);
                    }
                    _ => return Err(VmError::UnsupportedOp(RawOp::NORMAL_FORM_TYPE)),
                }
            }
            bc_op::REFLECT => {
                let d = bc.desc_index(word);
                let sub_op = bc.wide_descs[d];
                let arg1 = bc.wide_descs[d + 1];
                let res_ty = bc
                    .source_map
                    .get(inst_pc)
                    .filter(|e| e.is_some())
                    .map_or(TermId::ANY_TYPE, |&e| body.ty(e).core);
                match sub_op {
                    reflect_sub::REFLECT_UNARY => {
                        let rop = body_ir::ReflectUnaryOp::from_u8(arg1 as u8)
                            .ok_or(VmError::UnsupportedOp(RawOp::REFLECT_UNARY))?;
                        let v = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let r = eval_reflect_unary(
                            self.host,
                            self.staged_synth,
                            &mut self.budget,
                            &mut self.target_sensitive,
                            rop,
                            v,
                            res_ty,
                        )?;
                        regs[dst] = ComptimeVal::term(r);
                    }
                    reflect_sub::IMPLICIT_QUERY => {
                        self.allow_memoize = false;
                        let kind = body_ir::ImplicitQueryKind::from_u8(arg1 as u8)
                            .ok_or(VmError::UnsupportedOp(RawOp::IMPLICIT_QUERY))?;
                        let r = eval_implicit_query(self.host, self.implicit_call_site, kind)?;
                        regs[dst] = ComptimeVal::term(r);
                    }
                    reflect_sub::ENUM_STRUCTURE => {
                        let q = body_ir::EnumStructureQuery::from_u8(arg1 as u8)
                            .ok_or(VmError::UnsupportedOp(RawOp::ENUM_STRUCTURE))?;
                        let v = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let r = eval_enum_structure(self.host, self.staged_synth, v, q, res_ty)?;
                        regs[dst] = ComptimeVal::term(r);
                    }
                    reflect_sub::TYPE_KIND => {
                        let k = body_ir::TypeKindQuery::from_u8(arg1 as u8)
                            .ok_or(VmError::UnsupportedOp(RawOp::TYPE_KIND))?;
                        let v = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let r = eval_type_kind(self.host, self.staged_synth, k, v)?;
                        regs[dst] = ComptimeVal::term(r);
                    }
                    reflect_sub::TYPE_QUALIFIED => {
                        let q = body_ir::TypeQualifier::from_u8(arg1 as u8)
                            .ok_or(VmError::UnsupportedOp(RawOp::TYPE_QUALIFIED))?;
                        let v = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        regs[dst] = ComptimeVal::term(eval_type_qualified(self.pool(), q, v));
                    }
                    reflect_sub::TYPE_LAYOUT => {
                        let q = body_ir::TypeLayoutQuery::from_u8(arg1 as u8)
                            .ok_or(VmError::UnsupportedOp(RawOp::TYPE_LAYOUT))?;
                        let v = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let r = eval_type_layout(
                            self.host,
                            self.staged_synth,
                            &mut self.budget,
                            &mut self.target_sensitive,
                            q,
                            v,
                        )?;
                        regs[dst] = ComptimeVal::term(r);
                    }
                    reflect_sub::OBJECT_EDIT => {
                        let op_e = body_ir::ObjectEditKind::from_u8(arg1 as u8)
                            .ok_or(VmError::UnsupportedOp(RawOp::OBJECT_EDIT))?;
                        let v = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        regs[dst] = ComptimeVal::term(eval_object_edit(self.pool(), tid, v, op_e)?);
                    }
                    reflect_sub::OBJECT_QUERY => {
                        let q = body_ir::ObjectQueryKind::from_u8(arg1 as u8)
                            .ok_or(VmError::UnsupportedOp(RawOp::OBJECT_QUERY))?;
                        let v = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        regs[dst] = ComptimeVal::term(eval_object_query(self.pool(), tid, v, q)?);
                    }
                    reflect_sub::TEXT_QUERY => {
                        let q = body_ir::TextQueryKind::from_u8(arg1 as u8)
                            .ok_or(VmError::UnsupportedOp(RawOp::TEXT_QUERY))?;
                        let v = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        regs[dst] = ComptimeVal::term(eval_text_query(self.pool(), tid, v, q)?);
                    }
                    reflect_sub::TYPE_HAS_FIELD => {
                        let s = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let f = self
                            .freeze_to_term(regs[arg1 as usize], FreezeMode::MaterializeClosed)?;
                        regs[dst] = ComptimeVal::term(eval_type_has_field(
                            self.host,
                            self.staged_synth,
                            s,
                            f,
                        )?);
                    }
                    reflect_sub::TYPE_FIELD_TYPE | reflect_sub::STRUCT_FIELD_TYPE => {
                        let s = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let f = self
                            .freeze_to_term(regs[arg1 as usize], FreezeMode::MaterializeClosed)?;
                        regs[dst] =
                            ComptimeVal::term(eval_field_type(self.host, self.staged_synth, s, f)?);
                    }
                    reflect_sub::VARIANT_FIELD_TYPE => {
                        let base = arg1 as usize;
                        let s =
                            self.freeze_to_term(local_slots[base], FreezeMode::MaterializeClosed)?;
                        let v = self
                            .freeze_to_term(local_slots[base + 1], FreezeMode::MaterializeClosed)?;
                        let f = self
                            .freeze_to_term(local_slots[base + 2], FreezeMode::MaterializeClosed)?;
                        regs[dst] = ComptimeVal::term(eval_variant_field_type(
                            self.host,
                            self.staged_synth,
                            s,
                            v,
                            f,
                        )?);
                    }
                    reflect_sub::BUILD_METADATA => {
                        let expr = ExprId(arg1);
                        let sel = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let key = crate::reflection::extract_sym(self.pool(), sel)?;
                        if let ExprView::BuildMetadata { entries, .. } = body.expr_view(expr) {
                            let mut found = None;
                            for entry in entries.iter() {
                                if entry.key == key {
                                    if let Some(t) = entry.term.get() {
                                        found = Some(ComptimeVal::term(t));
                                        break;
                                    }
                                }
                            }
                            regs[dst] = found.ok_or(VmError::UnknownField(key))?;
                        }
                    }
                    _ => return Err(VmError::UnsupportedOp(RawOp::REFLECT_UNARY)),
                }
            }
            bc_op::BUILD_NOMINAL => {
                self.allow_memoize = false;
                let kind = BuildNominalKind::from_u8(imm12 as u8)
                    .ok_or(VmError::UnsupportedOp(RawOp::BUILD_NOMINAL))?;
                let pkt = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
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
                let res_term = self.pool().intern_term(
                    tid,
                    &TermKey::Nominal {
                        decl: staged_decl,
                        args: &[],
                    },
                );
                regs[dst] = ComptimeVal::term(res_term);
            }
            bc_op::PUBLISH_LOCAL_DEF => {
                self.allow_memoize = false;
                let d = bc.desc_index(word);
                let template = DeclId(bc.wide_descs[d]);
                let base = bc.wide_descs[d + 1] as usize;
                let len = bc.wide_descs[d + 2] as usize;
                let mut cap_pairs: Vec<(LocalIdx, TermId)> = Vec::with_capacity(len);
                for i in 0..len {
                    let loc = LocalIdx(bc.wide_descs[d + 3 + i]);
                    let tv =
                        self.freeze_to_term(local_slots[base + i], FreezeMode::MaterializeClosed)?;
                    cap_pairs.push((loc, tv));
                }
                let pool = self.host.pool();
                let decl_id = self.staged_synth.stage_local_def(
                    pool,
                    SynthDeclKind::LocalFn,
                    template,
                    cap_pairs,
                    None,
                    self.budget.max_synth_defs,
                )?;
                let fn_term = pool.intern_term(
                    tid,
                    &TermKey::ValFunction {
                        decl: decl_id,
                        args: &[],
                    },
                );
                regs[dst] = ComptimeVal::term(fn_term);
            }
            bc_op::PENDING_NUM => {
                let d = bc.desc_index(word);
                let flags = bc.wide_descs[d];
                let spelling = SymId(bc.wide_descs[d + 1]);
                let ty = TermId(bc.wide_descs[d + 2]);
                let is_float = (flags & 2) != 0;
                let negative = (flags & 1) != 0;
                let term = eval_pending_num(
                    self.host.pool(),
                    tid,
                    &mut self.budget,
                    is_float,
                    negative,
                    spelling,
                    ty,
                )?;
                regs[dst] = ComptimeVal::term(term);
            }
            bc_op::CONSTRUCT_AGG => {
                let d = bc.desc_index(word);
                let sub_op = bc.wide_descs[d];
                match sub_op {
                    construct_agg_sub::CONSTRUCT_STRUCT => {
                        let ty = TermId(bc.wide_descs[d + 1]);
                        let fields_v = self.materialize_val(regs[src1])?;
                        let mut flat = Vec::new();
                        crate::val_ops::flatten_list_val(
                            &self.arena,
                            self.pool(),
                            fields_v,
                            &mut flat,
                        )?;
                        let decl = nominal_decl_of(self.pool(), ty);
                        regs[dst] = self.arena.alloc_struct(ty, decl, flat)?;
                    }
                    construct_agg_sub::CONSTRUCT_ENUM => {
                        let fr = bc.wide_descs[d + 1] as usize;
                        let ty = TermId(bc.wide_descs[d + 2]);
                        let v_term =
                            self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                        let vidx = term_to_usize(self.pool(), v_term)? as u32;
                        let fields_v = self.materialize_val(regs[fr])?;
                        let mut flat = Vec::new();
                        crate::val_ops::flatten_list_val(
                            &self.arena,
                            self.pool(),
                            fields_v,
                            &mut flat,
                        )?;
                        let decl = nominal_decl_of(self.pool(), ty);
                        regs[dst] = self.arena.alloc_enum(ty, decl, vidx, flat)?;
                    }
                    construct_agg_sub::COMPTIME_FIELD_ENTRY => {
                        let base = bc.wide_descs[d + 1] as usize;
                        let v =
                            self.freeze_to_term(local_slots[base], FreezeMode::MaterializeClosed)?;
                        let f = self
                            .freeze_to_term(local_slots[base + 1], FreezeMode::MaterializeClosed)?;
                        let t = self
                            .freeze_to_term(local_slots[base + 2], FreezeMode::MaterializeClosed)?;
                        regs[dst] = ComptimeVal::term(self.comptime_field_entry(v, f, t)?);
                    }
                    _ => return Err(VmError::UnsupportedOp(RawOp::CONSTRUCT_STRUCT)),
                }
            }
            bc_op::FIELD_VALUE => {
                let d = bc.desc_index(word);
                let fr = bc.wide_descs[d] as usize;
                let v = self.materialize_val(regs[src1])?;
                let f = self.freeze_to_term(regs[fr], FreezeMode::MaterializeClosed)?;
                let sym = crate::reflection::extract_sym(self.pool(), f)?;
                regs[dst] = self.read_named_field_val_resolved(v, sym)?;
            }
            bc_op::PREDICATE => {
                let kind = PredicateKind::from_u8(imm12 as u8).unwrap_or(PredicateKind::Check);
                let v = self.materialize_val(regs[src1])?;
                match self.arena.read_bool(self.pool(), v) {
                    Some(true) => regs[dst] = ComptimeVal::UNIT,
                    Some(false) => {
                        let label = match kind {
                            PredicateKind::Require => "require",
                            PredicateKind::Ensure => "ensure",
                            PredicateKind::Check => "check",
                        };
                        return Err(VmError::CompileError(format!(
                            "comptime {label} predicate evaluated to false"
                        )));
                    }
                    None => {
                        return Err(VmError::TypeMismatch {
                            expected: "bool",
                            detail: format!("predicate evaluated to {v}"),
                        });
                    }
                }
            }
            bc_op::MEM_SPEC => {
                regs[dst] = ComptimeVal::UNIT;
            }
            bc_op::EFFECT_OP => {
                let d = bc.desc_index(word);
                let sub_op = bc.wide_descs[d];
                match sub_op {
                    effect_sub::RESUME => {
                        regs[dst] = regs[src1];
                    }
                    effect_sub::REQUEST => {
                        let op_decl = DeclId(bc.wide_descs[d + 1]);
                        let arg_base = bc.wide_descs[d + 2] as usize;
                        let arg_len = bc.wide_descs[d + 3] as usize;
                        let mut arg_terms: SmallVec<[TermId; 4]> = SmallVec::with_capacity(arg_len);
                        for i in 0..arg_len {
                            arg_terms.push(self.freeze_to_term(
                                local_slots[arg_base + i],
                                FreezeMode::MaterializeClosed,
                            )?);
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
                            .find(|h| h.op_decl == op_decl)
                            .cloned()
                            .ok_or(VmError::UnhandledEffect(op_decl))?;
                        regs[dst] = self.invoke_effect_handler(&handler, scrutinee)?;
                    }
                    effect_sub::HANDLE => {
                        let expr = ExprId(bc.wide_descs[d + 1]);
                        regs[dst] = match self.eval_tier0_opt_err_eff(body, expr)? {
                            crate::vm::EvalFlow::Value(v) => v,
                            _ => {
                                return Err(VmError::InvalidControlFlow(
                                    "unexpected control flow in effect handle",
                                ));
                            }
                        };
                        self.sync_frame_to_bc_slots(bc, local_slots);
                    }
                    _ => return Err(VmError::UnsupportedOp(RawOp::EFFECT_REQUEST)),
                }
            }
            bc_op::SAFEPOINT => {
                self.budget.charge(1)?;
            }
            bc_op::MATCH_FAIL => {
                return Err(VmError::NonExhaustiveMatch);
            }
            bc_op::REJECT_PTR => {
                return Err(reject_pointer_op(RawOp(imm12 as u8)));
            }
            bc_op::COMPILE_ERROR => {
                let v = self.materialize_val(regs[src1])?;
                let msg = if let Some(s) = self.arena.read_str(self.pool(), v) {
                    s.to_string()
                } else {
                    let t = self.freeze_to_term(v, FreezeMode::MaterializeClosed)?;
                    extract_message_text(self.pool(), t)
                };
                return Err(VmError::CompileError(msg));
            }
            bc_op::EMIT_DIAGNOSTIC => {
                self.allow_memoize = false;
                let expr = bc.source_map.get(inst_pc).copied().unwrap_or(ExprId::NONE);
                let span = if expr.is_some() {
                    body.span(expr)
                } else {
                    body_ir::SourceRange::DUMMY
                };
                let t = self.freeze_to_term(regs[src1], FreezeMode::MaterializeClosed)?;
                let (sev, msg) = self.extract_diagnostic_packet(t);
                self.diagnostics.push(crate::error::EmittedDiagnostic {
                    severity: sev,
                    message: msg,
                    span,
                });
                regs[dst] = ComptimeVal::UNIT;
            }
            bc_op::QUOTE_CODE => {
                self.sync_bc_slots_to_frame(bc, local_slots);
                let d = bc.desc_index(word);
                let expr = ExprId(bc.wide_descs[d + 1]);
                regs[dst] = match self.eval_tier0_spec_cmtt(body, expr)? {
                    crate::vm::EvalFlow::Value(v) => v,
                    _ => {
                        return Err(VmError::InvalidControlFlow(
                            "unexpected control flow in quote",
                        ));
                    }
                };
            }
            bc_op::SPLICE_CODE => {
                let code_val = regs[src1];
                let handle = code_val.as_code().ok_or_else(|| {
                    VmError::CmttError("splice operand is not a CMTT code handle".into())
                })?;
                let frag = Arc::clone(self.code_store.get_expr(handle)?);
                regs[dst] = self.eval_body_val(&Arc::new(frag.ir.clone()), &[])?;
            }
            bc_op::NOP => {}
            bc_op::UNREACHABLE => {
                return Err(VmError::InvalidControlFlow("unreachable bytecode reached"));
            }
            other => {
                return Err(VmError::UnsupportedOp(RawOp(other)));
            }
        }
        Ok(())
    }

    fn exec_slot_mut_intrinsic_bc(
        &mut self,
        body: &Arc<BodyIr>,
        op_id: u32,
        inputs: body_ir::ExprSlice<'_>,
        arg_vals: &[ComptimeVal],
        result_ty: TermId,
    ) -> VmResult<ComptimeVal> {
        let list_ref = self.eval_expr_as_slot_ref(body, inputs.get(0).unwrap(), false)?;
        match op_id {
            comptime_intrinsic::LIST_PUSH => {
                let elem = self.materialize_val(arg_vals[1])?;
                let pool = self.host.pool();
                self.slots
                    .list_push_ref_val(&mut self.arena, pool, list_ref, elem)?;
                Ok(ComptimeVal::UNIT)
            }
            comptime_intrinsic::LIST_POP => {
                let pool = self.host.pool();
                let popped = self
                    .slots
                    .list_pop_ref_val(&mut self.arena, pool, list_ref)?;
                self.arena.alloc_optional(result_ty, popped)
            }
            comptime_intrinsic::LIST_LEN => {
                let len = self
                    .slots
                    .list_len_ref_val(&self.arena, self.host.pool(), list_ref)?;
                self.arena.from_usize(len)
            }
            comptime_intrinsic::LIST_SET => {
                let idx_v = self.materialize_val(arg_vals[1])?;
                let idx = crate::val_ops::read_usize_val(&self.arena, self.pool(), idx_v)? as u32;
                let val = self.materialize_val(arg_vals[2])?;
                let pool = self.host.pool();
                self.slots.write_ref_val(
                    &mut self.arena,
                    pool,
                    list_ref,
                    &[FieldPathSeg::anonymous(idx)],
                    val,
                    LocalIdx::NONE,
                )?;
                Ok(ComptimeVal::UNIT)
            }
            _ => Err(VmError::InvalidOperation(format!(
                "unknown slot-mut intrinsic {op_id}"
            ))),
        }
    }

    fn exec_pure_intrinsic_bc(
        &mut self,
        body: &Arc<BodyIr>,
        op_id: u32,
        inputs: body_ir::ExprSlice<'_>,
        arg_vals: &[ComptimeVal],
        _result_ty: TermId,
    ) -> VmResult<ComptimeVal> {
        match op_id {
            comptime_intrinsic::TYPE_SIZE_OF
            | comptime_intrinsic::TYPE_ALIGN_OF
            | comptime_intrinsic::TYPE_STRIDE_OF
            | comptime_intrinsic::TYPE_BIT_WIDTH_OF
            | comptime_intrinsic::TYPE_FIELD_OFFSET_OF
            | comptime_intrinsic::TYPE_HAS_NICHE
            | comptime_intrinsic::TYPE_NEEDS_DROP => {
                let mut args = SmallVec::<[TermId; 2]>::new();
                for &value in arg_vals {
                    args.push(self.freeze_to_term(value, FreezeMode::MaterializeClosed)?);
                }
                self.eval_layout_intrinsic(op_id, &args)
            }
            comptime_intrinsic::TYPE_VARIANT_TAG_OFFSET_OF => {
                Ok(ComptimeVal::from_usize_small_unchecked(0))
            }
            comptime_intrinsic::TYPE_OF => {
                let arg_ty = inputs
                    .get(0)
                    .map(|e| body.ty(e).core)
                    .unwrap_or(TermId::ANY_TYPE);
                Ok(ComptimeVal::term(arg_ty))
            }
            _ => Err(VmError::InvalidOperation(format!(
                "unknown comptime intrinsic op_id {op_id}"
            ))),
        }
    }

    pub(crate) fn extract_diagnostic_packet(
        &self,
        t: TermId,
    ) -> (crate::error::DiagnosticSeverity, String) {
        use crate::error::DiagnosticSeverity;
        let msg = extract_message_text(self.pool(), t);
        let sev = match self.pool().view(t) {
            TermData::ValRecord(entries) => {
                let mut s = DiagnosticSeverity::Warning;
                for (k, v) in entries {
                    let kstr = self.pool().sym_str(k);
                    if kstr == "severity" || kstr == "level" {
                        let txt = extract_message_text(self.pool(), v);
                        s = match txt.as_str() {
                            "error" | "Error" => DiagnosticSeverity::Error,
                            "note" | "Note" => DiagnosticSeverity::Note,
                            _ => DiagnosticSeverity::Warning,
                        };
                    }
                }
                s
            }
            _ => DiagnosticSeverity::Warning,
        };
        (sev, msg)
    }
}
