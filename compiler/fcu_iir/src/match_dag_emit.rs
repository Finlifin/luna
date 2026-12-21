//! Decision DAG (`CompactMatchPlan`) LLVM codegen for `IirInstView::Match` / `ErrorElim`.
//!
//! Consumes compiled Maranget decision DAGs produced by `fcu_elab` (`pattern_automata`) and
//! lowered into `IirUnit.match_plans`:
//! - Emits genuine LLVM `switch` instructions (`LlvmBuilderSink::build_switch`) for `Enum`,
//!   `Error` (compact tag), `Int` point cases, `Char` point cases, and `BitSlice` point cases.
//! - Emits compact range checks for `Int` / `Char` / `BitSlice` interval cases.
//! - Emits direct `cond_br` for `Bool` and `Optional` (both `OptionCase` niche and tagged).
//! - Emits each reachable arm body **once** in a shared `arm_body_bb[arm_index]` (preventing
//!   code-size blowup across `or` patterns and DAG merges), marking OSDC local liveness only
//!   when the winning arm body is entered (after any guard passes).
//! - Validates 100% structural & type exactness before committing to DAG codegen; unsupported
//!   forms (pointer auto-deref, `.dst` cross-element `pattern_enums`, `Then` / `Not` /
//!   inner `or`-guard / float / str / multi-error sub-union coercion / partial-move wild drops)
//!   return `Ok(None)` so `llvm_emit` seamlessly falls back to sequential `emit_pattern_match`.

use super::*;
use crate::unit::IirMatchArm;
use body_ir::{
    CompactDagNodeView, CompactMatchPlan, CompactPlaceStep, CompactSwitchView, CompactVariantTag,
    ExtraIdx, FiniteInt, LowerPoint, MatchPlanFlags, MatchPlanIdx, UpperPoint, decode_bindings,
    view_call_kind,
};
use rustc_hash::{FxHashMap, FxHashSet};

/// Canonical key for a lazy-cached custom pattern-view call inside a single match execution.
type ViewCallKey = (Vec<CompactPlaceStep>, u8, u32);

/// Validated pre-elaborated custom-view invocation metadata.
#[derive(Clone, Copy, Debug)]
struct ValidatedViewCall {
    observe_local: LocalIdx,
    call_iir: IirId,
    ret_ty: TermId,
    returns_optional: bool,
}

/// Allocated per-match lazy cache slot (`flag_slot` reset to 0 on every match entry).
#[derive(Clone, Copy, Debug)]
struct DagViewCacheSlot {
    flag_slot: LlvmValId,
    val_slot: LlvmValId,
    val_ll_ty: LlvmTypeId,
    info: ValidatedViewCall,
}

/// Validated metadata for emitting a `CompactMatchPlan` decision DAG.
struct ValidatedDagPlan {
    /// Per-arm mapping from bound variable `SymId` -> `LocalIdx` (and deterministic local list).
    arm_bindings: Vec<FxHashMap<fcu::SymId, LocalIdx>>,
    /// Per-arm ordered unique `LocalIdx` list (for OSDC liveness marking on winning arm entry).
    arm_locals: Vec<Vec<LocalIdx>>,
    /// Reachable DAG node indices in deterministic DFS order.
    reachable_nodes: Vec<u32>,
    /// Reachable arm indices (each gets a single shared body basic block).
    reachable_arms: Vec<usize>,
    /// Narrowed concrete error type for `ErrorErrInner` at each DAG node (keyed by `(node_idx, error_place_steps)`).
    node_err_tys: FxHashMap<(u32, Vec<CompactPlaceStep>), TermId>,
    /// Validated custom-view calls keyed by `(receiver_place_steps, view_call_kind, key)`.
    view_calls: FxHashMap<ViewCallKey, ValidatedViewCall>,
    /// Deterministic ordered list of custom-view call keys to allocate lazy cache slots for.
    view_call_order: Vec<ViewCallKey>,
    /// Whether any reachable DAG node or switch default can trap at runtime.
    needs_trap_bb: bool,
    /// Whether any switch uses an `unreachable` default block (exhaustive switch with no default).
    needs_unreach_bb: bool,
}

impl<'a, S: LlvmBuilderSink> IirToLlvmEmitter<'a, S> {
    /// Attempt to emit `IirInstView::Match` / `ErrorElim` via its compiled `CompactMatchPlan`
    /// decision DAG. Returns `Ok(Some(result_val))` if emitted via DAG, or `Ok(None)` to fall
    /// back to sequential `emit_pattern_match`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_emit_match_dag(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        arms: &[IirMatchArm],
        match_plan: MatchPlanIdx,
        scrut_val: LlvmValId,
        scrut_ty_term: TermId,
        scrut_reload_local: Option<LocalIdx>,
        inst_ty_term: TermId,
        inst_ty: LlvmTypeId,
    ) -> Result<Option<LlvmValId>, EmitError> {
        if !match_plan.is_some() || match_plan.index() >= ctx.unit.match_plans.len() {
            return Ok(None);
        }
        if arms.is_empty() {
            return Ok(None);
        }

        let plan = ctx.unit.match_plans[match_plan.index()].clone();
        let Some(spec) = self.validate_match_plan_for_dag(ctx, &plan, arms, scrut_ty_term) else {
            return Ok(None);
        };

        let merge_lbl = self.fresh_label("dag_merge");
        let merge_bb = self.sink.append_block(ctx.func, &merge_lbl);

        // Allocate one basic block per reachable DAG node.
        let mut node_bbs: FxHashMap<u32, LlvmBlockId> = FxHashMap::default();
        for &nidx in &spec.reachable_nodes {
            let lbl = self.fresh_label(&format!("dag_n{nidx}"));
            node_bbs.insert(nidx, self.sink.append_block(ctx.func, &lbl));
        }

        // Allocate one shared basic block per reachable arm body.
        let mut arm_bbs: FxHashMap<usize, LlvmBlockId> = FxHashMap::default();
        for &ai in &spec.reachable_arms {
            let lbl = self.fresh_label(&format!("dag_arm{ai}"));
            arm_bbs.insert(ai, self.sink.append_block(ctx.func, &lbl));
        }

        let trap_bb = if spec.needs_trap_bb {
            let lbl = self.fresh_label("dag_trap");
            Some(self.sink.append_block(ctx.func, &lbl))
        } else {
            None
        };
        let unreach_bb = if spec.needs_unreach_bb {
            let lbl = self.fresh_label("dag_unreach");
            Some(self.sink.append_block(ctx.func, &lbl))
        } else {
            None
        };

        // Allocate lazy per-match cache slots for all custom-view calls, resetting every
        // `flag_slot` to `0` at match entry so enclosing loops always re-observe fresh values.
        let mut view_caches: FxHashMap<ViewCallKey, DagViewCacheSlot> = FxHashMap::default();
        if !spec.view_call_order.is_empty() {
            let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
            let zero_i8 = self.sink.const_int(i8_ty, 0, false);
            for (ci, key) in spec.view_call_order.iter().enumerate() {
                let info = spec.view_calls[key];
                let val_ll_ty = self.lower_type(info.ret_ty);
                let flag_slot = self.sink.build_alloca(i8_ty, &format!("dag_vc_flg{ci}"));
                let val_slot = self
                    .sink
                    .build_alloca(val_ll_ty, &format!("dag_vc_val{ci}"));
                self.sink.build_store(zero_i8, flag_slot);
                view_caches.insert(
                    key.clone(),
                    DagViewCacheSlot {
                        flag_slot,
                        val_slot,
                        val_ll_ty,
                        info,
                    },
                );
            }
        }

        // Branch from current block into the DAG root block.
        let root_bb = node_bbs[&plan.dag_root];
        self.sink.build_br(root_bb);

        // Emit every reachable DAG node.
        let plan_ref = plan.as_ref();
        for &nidx in &spec.reachable_nodes {
            let cur_bb = node_bbs[&nidx];
            self.sink.position_at_end(cur_bb);
            ctx.current_bb = cur_bb;
            ctx.terminated = false;

            match plan_ref.node_view(nidx) {
                CompactDagNodeView::Fail => {
                    if let Some(tbb) = trap_bb {
                        self.sink.build_br(tbb);
                    } else {
                        self.sink.build_trap();
                        self.sink.build_unreachable();
                    }
                    ctx.terminated = true;
                }
                CompactDagNodeView::Leaf {
                    arm_index,
                    bindings_raw,
                } => {
                    let ai = arm_index as usize;
                    self.emit_dag_bindings(
                        ctx,
                        &plan,
                        &spec,
                        &view_caches,
                        nidx,
                        ai,
                        bindings_raw,
                        scrut_val,
                        scrut_ty_term,
                    )?;
                    if !ctx.terminated {
                        self.sink.build_br(arm_bbs[&ai]);
                        ctx.terminated = true;
                    }
                }
                CompactDagNodeView::Bind {
                    arm_index,
                    next,
                    bindings_raw,
                } => {
                    let ai = arm_index as usize;
                    self.emit_dag_bindings(
                        ctx,
                        &plan,
                        &spec,
                        &view_caches,
                        nidx,
                        ai,
                        bindings_raw,
                        scrut_val,
                        scrut_ty_term,
                    )?;
                    if !ctx.terminated {
                        self.sink.build_br(node_bbs[&next]);
                        ctx.terminated = true;
                    }
                }
                CompactDagNodeView::GuardCheck {
                    guard_id,
                    on_pass,
                    on_fail,
                    bindings_raw,
                } => {
                    let ai = guard_id as usize;
                    self.emit_dag_bindings(
                        ctx,
                        &plan,
                        &spec,
                        &view_caches,
                        nidx,
                        ai,
                        bindings_raw,
                        scrut_val,
                        scrut_ty_term,
                    )?;
                    if !ctx.terminated {
                        let gv = self.emit_match_guard(ctx, &arms[ai], scrut_reload_local, &[])?;
                        if !ctx.terminated {
                            self.sink
                                .build_cond_br(gv, node_bbs[&on_pass], node_bbs[&on_fail]);
                            ctx.terminated = true;
                        }
                    }
                }
                CompactDagNodeView::Switch { place_extra, kind } => {
                    let place_steps: Vec<CompactPlaceStep> =
                        plan_ref.place_steps(place_extra).collect();
                    let (place_val, place_ty) = self.emit_dag_place(
                        ctx,
                        &plan,
                        &spec,
                        &view_caches,
                        nidx,
                        place_extra,
                        scrut_val,
                        scrut_ty_term,
                    )?;
                    if !ctx.terminated {
                        self.emit_dag_switch(
                            ctx,
                            &plan,
                            &view_caches,
                            &place_steps,
                            place_val,
                            place_ty,
                            kind,
                            &node_bbs,
                            trap_bb,
                            unreach_bb,
                        )?;
                        ctx.terminated = true;
                    }
                }
                CompactDagNodeView::Unknown(_) => {
                    self.sink.build_trap();
                    self.sink.build_unreachable();
                    ctx.terminated = true;
                }
            }
        }

        // Emit trap / unreachable shared terminators if allocated.
        if let Some(tbb) = trap_bb {
            self.sink.position_at_end(tbb);
            ctx.current_bb = tbb;
            self.sink.build_trap();
            self.sink.build_unreachable();
        }
        if let Some(ubb) = unreach_bb {
            self.sink.position_at_end(ubb);
            ctx.current_bb = ubb;
            self.sink.build_unreachable();
        }

        // Emit each reachable arm body once and wire into `merge_bb`.
        let mut incoming: Vec<(LlvmValId, LlvmBlockId)> = Vec::new();
        for &ai in &spec.reachable_arms {
            let abb = arm_bbs[&ai];
            self.sink.position_at_end(abb);
            ctx.current_bb = abb;
            ctx.terminated = false;
            // Issue 0173: When a winning arm moves a non-Copy payload out of a local/temporary
            // scrutinee, clear the scrutinee's whole-local OSDCU live bit BEFORE emitting the arm
            // body so a subsequent continuation abort never double-drops both scrutinee and binding!
            if let Some(src_loc) = scrut_reload_local
                && self.pat_moves_non_copy_emit(ctx.unit, arms[ai].pattern)
            {
                self.emit_osdc_clear_drop_live(ctx, src_loc, None);
            }
            for &local in &spec.arm_locals[ai] {
                if local.index() < ctx.local_slots.len() {
                    self.emit_osdc_set_local_live(ctx, local);
                }
            }
            let arm_has_never_local = spec.arm_locals[ai].iter().any(|&local| {
                local.index() < ctx.unit.locals.len()
                    && unwrap_value_term(self.fcu, ctx.unit.locals[local.index()].ty.core)
                        == TermId::NEVER
            });
            let arm_body_is_never = arms[ai].body.is_some()
                && arms[ai].body.index() < ctx.unit.tys.len()
                && unwrap_value_term(self.fcu, ctx.unit.tys[arms[ai].body.index()].core)
                    == TermId::NEVER;
            let arm_val = self.emit_inst(ctx, arms[ai].body)?;
            if !ctx.terminated {
                if arm_body_is_never || arm_has_never_local {
                    self.sink.build_unreachable();
                    ctx.terminated = true;
                } else {
                    let end_bb = ctx.current_bb;
                    self.sink.build_br(merge_bb);
                    incoming.push((arm_val, end_bb));
                }
            }
        }

        self.sink.position_at_end(merge_bb);
        ctx.current_bb = merge_bb;
        if incoming.is_empty() {
            ctx.terminated = true;
            self.sink.build_unreachable();
            Ok(Some(self.sink.const_undef(inst_ty)))
        } else {
            ctx.terminated = false;
            if self.is_void_term(inst_ty_term) {
                Ok(Some(self.sink.const_undef(inst_ty)))
            } else {
                Ok(Some(self.sink.build_phi(inst_ty, &incoming, "match_res")))
            }
        }
    }

    // ── Strict Structural & Type Validator ────────────────────────────────────

    /// Returns `true` if `root` (a match guard IIR expression) may mutate memory, invoke
    /// arbitrary code/effects, or otherwise invalidate cached pattern-view observations.
    fn guard_may_have_side_effects(&self, unit: &IirUnit, root: IirId) -> bool {
        let mut stack = vec![root];
        let mut visited = FxHashSet::default();
        while let Some(id) = stack.pop() {
            if !id.is_some() || !visited.insert(id) {
                continue;
            }
            let Some(v) = unit.inst_view(id) else {
                return true;
            };
            match v {
                IirInstView::Unit
                | IirInstView::LitBool(_)
                | IirInstView::LitI64(_)
                | IirInstView::LitU64(_)
                | IirInstView::LitF16(_)
                | IirInstView::LitBf16(_)
                | IirInstView::LitF32(_)
                | IirInstView::LitF64(_)
                | IirInstView::LitChar(_)
                | IirInstView::LitStr(_)
                | IirInstView::Local(_)
                | IirInstView::OptionalAbsent => {}
                IirInstView::Discard(e)
                | IirInstView::Not(e)
                | IirInstView::IntNeg(e)
                | IirInstView::FloatNeg(e)
                | IirInstView::OptionalPresent(e)
                | IirInstView::ReadPtr(e)
                | IirInstView::AddressOf(e)
                | IirInstView::Let { value: e, .. }
                | IirInstView::UnaryConv { operand: e, .. }
                | IirInstView::BitSlice { value: e, .. }
                | IirInstView::Field { value: e, .. }
                | IirInstView::AnonField { value: e, .. }
                | IirInstView::ErrorWrap { value: e, .. }
                | IirInstView::UnsafeScope(e) => stack.push(e),
                IirInstView::And(l, r)
                | IirInstView::Or(l, r)
                | IirInstView::BitEq(l, r)
                | IirInstView::BitConcat(l, r)
                | IirInstView::BitIndex(l, r)
                | IirInstView::ScalarCmp {
                    left: l, right: r, ..
                }
                | IirInstView::IntBinary {
                    left: l, right: r, ..
                }
                | IirInstView::FloatBinary {
                    left: l, right: r, ..
                } => {
                    stack.push(l);
                    stack.push(r);
                }
                IirInstView::If {
                    cond,
                    then_br,
                    else_br,
                } => {
                    stack.push(cond);
                    stack.push(then_br);
                    stack.push(else_br);
                }
                IirInstView::Block { stmts, result } => {
                    stack.extend(stmts);
                    stack.push(result);
                }
                IirInstView::Tuple(xs)
                | IirInstView::Array(xs)
                | IirInstView::Record { fields: xs, .. }
                | IirInstView::AnonRecord(xs)
                | IirInstView::Variant { fields: xs, .. } => stack.extend(xs),
                // Any call, write, assignment, effect, intrinsic, loop, cleanup, or unknown op
                // conservatively counts as potentially mutating observed view state.
                _ => return true,
            }
        }
        false
    }

    fn validate_match_plan_for_dag(
        &self,
        ctx: &FnEmitCtx<'_>,
        plan: &CompactMatchPlan,
        arms: &[IirMatchArm],
        scrut_ty_term: TermId,
    ) -> Option<ValidatedDagPlan> {
        if plan.dag_nodes.is_empty() || (plan.dag_root as usize) >= plan.dag_nodes.len() {
            return None;
        }
        // Only consume plans whose `fcu_elab` pattern translation is proven structurally exact
        // (no opaque placeholders, `not`, `and ... is`, inner guards, pointer auto-deref, or
        // custom pattern-view calls omitted from the DAG).
        if !plan.flags.contains(MatchPlanFlags::STRUCTURAL_EXACT) {
            return None;
        }
        // Reject pointer-scrutinee auto-deref at the root (handled by `emit_pattern_match`).
        let root_eff = self.strip_computation_wrapper(scrut_ty_term);
        if matches!(self.fcu.pool.view(root_eff), TermData::Pointer(_)) {
            return None;
        }

        // 0. Build validated custom-view call table from `plan.view_calls`.
        // Reject any cached custom view whose return type has a `Drop` destructor so cached
        // values can never leak across guard failures or alternate branches.
        let plan_ref = plan.as_ref();
        let mut view_calls: FxHashMap<ViewCallKey, ValidatedViewCall> = FxHashMap::default();
        let mut view_call_order: Vec<ViewCallKey> = Vec::new();
        for vc in &plan.view_calls {
            let call_iir = IirId(vc.call_expr_raw);
            if vc.observe_local.index() >= ctx.unit.locals.len()
                || !call_iir.is_some()
                || call_iir.index() >= ctx.unit.ops.len()
            {
                return None;
            }
            let ret_ty = self.strip_computation_wrapper(ctx.unit.tys[call_iir.index()].core);
            if ctx.unit.drop_glues.iter().any(|g| g.ty == ret_ty) {
                return None;
            }
            if vc.returns_optional() {
                if let TermData::Optional(inner) = self.fcu.pool.view(ret_ty)
                    && ctx.unit.drop_glues.iter().any(|g| g.ty == inner)
                {
                    return None;
                }
            }
            let steps: Vec<CompactPlaceStep> = plan_ref.place_steps(vc.place_extra).collect();
            let key: ViewCallKey = (steps, vc.kind, vc.key);
            if !view_calls.contains_key(&key) {
                view_call_order.push(key.clone());
                view_calls.insert(
                    key,
                    ValidatedViewCall {
                        observe_local: vc.observe_local,
                        call_iir,
                        ret_ty,
                        returns_optional: vc.returns_optional(),
                    },
                );
            }
        }

        // Issue 0094: if the match uses custom pattern views AND any arm guard may have
        // side effects (writes, calls, effects, intrinsics, loops), fall back to sequential
        // `emit_pattern_match` so `GuardCheck::on_fail` can NEVER serve stale `view_caches`
        // or stay inside a pre-guard `Switch` subtree after the guard mutates observed state!
        if !view_calls.is_empty()
            && arms.iter().any(|arm| {
                arm.guard.is_some() && self.guard_may_have_side_effects(ctx.unit, arm.guard)
            })
        {
            return None;
        }

        // 1. Validate every arm's `PatId` tree and collect `SymId -> LocalIdx` maps.
        let mut arm_bindings: Vec<FxHashMap<fcu::SymId, LocalIdx>> = Vec::with_capacity(arms.len());
        let mut arm_locals: Vec<Vec<LocalIdx>> = Vec::with_capacity(arms.len());
        for arm in arms {
            // Fall back if partial-move wild drop cleanup is required on this arm.
            if self.pat_moves_non_copy_emit(ctx.unit, arm.pattern) {
                let mut targets = Vec::new();
                self.collect_wild_drop_targets(
                    ctx.unit,
                    arm.pattern,
                    root_eff,
                    &[],
                    false,
                    &mut targets,
                );
                if !targets.is_empty() {
                    return None;
                }
            }
            let mut bmap = FxHashMap::default();
            let mut blist = Vec::new();
            if !self.validate_arm_pattern_for_dag(
                ctx.unit,
                arm.pattern,
                root_eff,
                &mut bmap,
                &mut blist,
            ) {
                return None;
            }
            arm_bindings.push(bmap);
            arm_locals.push(blist);
        }

        // 2. Traverse reachable DAG nodes, validating every switch, place, error tag, and binding.
        let exhaustive = plan.flags.contains(MatchPlanFlags::EXHAUSTIVE);
        let mut visited: FxHashSet<u32> = FxHashSet::default();
        let mut reachable_nodes: Vec<u32> = Vec::new();
        let mut reachable_arm_set: FxHashSet<usize> = FxHashSet::default();
        let mut reachable_arms: Vec<usize> = Vec::new();
        let mut node_err_tys: FxHashMap<(u32, Vec<CompactPlaceStep>), TermId> =
            FxHashMap::default();
        let mut needs_trap_bb = false;
        let mut needs_unreach_bb = false;

        // Track must-be-bound symbols per arm at every DAG node so we can prove that every
        // user binding in `arm_bindings[ai]` is initialized on EVERY path reaching `Leaf(ai)`.
        let mut node_bound_syms: FxHashMap<u32, FxHashMap<usize, FxHashSet<fcu::SymId>>> =
            FxHashMap::default();
        // Worklist carries `(node_idx, active_error_narrowings, bound_syms_by_arm)`.
        let mut stack: Vec<(
            u32,
            Vec<(Vec<CompactPlaceStep>, TermId)>,
            FxHashMap<usize, FxHashSet<fcu::SymId>>,
        )> = vec![(plan.dag_root, Vec::new(), FxHashMap::default())];

        while let Some((nidx, err_env, bound_env)) = stack.pop() {
            if (nidx as usize) >= plan.dag_nodes.len() {
                return None;
            }
            // Merge narrowed error types and must-be-bound symbol sets across DAG merge edges.
            if !visited.insert(nidx) {
                for (p, ety) in &err_env {
                    if let Some(&prev) = node_err_tys.get(&(nidx, p.clone()))
                        && prev != *ety
                    {
                        return None;
                    }
                }
                let mut shrunk = false;
                if let Some(prev_bound) = node_bound_syms.get_mut(&nidx) {
                    prev_bound.retain(|ai, prev_set| {
                        if let Some(cur_set) = bound_env.get(ai) {
                            let before = prev_set.len();
                            prev_set.retain(|s| cur_set.contains(s));
                            if prev_set.len() < before {
                                shrunk = true;
                            }
                            !prev_set.is_empty()
                        } else {
                            shrunk = true;
                            false
                        }
                    });
                }
                if !shrunk {
                    continue;
                }
            } else {
                for (p, ety) in &err_env {
                    node_err_tys.insert((nidx, p.clone()), *ety);
                }
                node_bound_syms.insert(nidx, bound_env.clone());
                reachable_nodes.push(nidx);
            }
            let effective_bound = node_bound_syms
                .get(&nidx)
                .cloned()
                .unwrap_or_else(|| bound_env.clone());

            match plan_ref.node_view(nidx) {
                CompactDagNodeView::Fail => {
                    needs_trap_bb = true;
                }
                CompactDagNodeView::Leaf {
                    arm_index,
                    bindings_raw,
                } => {
                    let ai = arm_index as usize;
                    if ai >= arms.len() {
                        return None;
                    }
                    if !self.validate_dag_bindings(
                        ctx.unit,
                        plan,
                        &arm_bindings[ai],
                        bindings_raw,
                        root_eff,
                        &err_env,
                        &view_calls,
                    ) {
                        return None;
                    }
                    // Prove every user binding in `arm_bindings[ai]` is bound along this path.
                    if !arm_bindings[ai].is_empty() {
                        let mut covered = effective_bound.get(&ai).cloned().unwrap_or_default();
                        for b in decode_bindings(bindings_raw) {
                            covered.insert(b.name);
                        }
                        if !arm_bindings[ai].keys().all(|sym| covered.contains(sym)) {
                            return None;
                        }
                    }
                    if reachable_arm_set.insert(ai) {
                        reachable_arms.push(ai);
                    }
                }
                CompactDagNodeView::Bind {
                    arm_index,
                    next,
                    bindings_raw,
                } => {
                    let ai = arm_index as usize;
                    if ai >= arms.len() {
                        return None;
                    }
                    if !self.validate_dag_bindings(
                        ctx.unit,
                        plan,
                        &arm_bindings[ai],
                        bindings_raw,
                        root_eff,
                        &err_env,
                        &view_calls,
                    ) {
                        return None;
                    }
                    let mut next_bound = effective_bound;
                    let entry = next_bound.entry(ai).or_default();
                    for b in decode_bindings(bindings_raw) {
                        entry.insert(b.name);
                    }
                    stack.push((next, err_env, next_bound));
                }
                CompactDagNodeView::GuardCheck {
                    guard_id,
                    on_pass,
                    on_fail,
                    bindings_raw,
                } => {
                    let ai = guard_id as usize;
                    if ai >= arms.len() || !arms[ai].guard.is_some() {
                        return None;
                    }
                    if !self.validate_dag_bindings(
                        ctx.unit,
                        plan,
                        &arm_bindings[ai],
                        bindings_raw,
                        root_eff,
                        &err_env,
                        &view_calls,
                    ) {
                        return None;
                    }
                    let mut pass_bound = effective_bound.clone();
                    let entry = pass_bound.entry(ai).or_default();
                    for b in decode_bindings(bindings_raw) {
                        entry.insert(b.name);
                    }
                    // Verify all bindings referenced by this arm are initialized before running the guard.
                    if !arm_bindings[ai].keys().all(|sym| entry.contains(sym)) {
                        return None;
                    }
                    stack.push((on_fail, err_env.clone(), effective_bound));
                    stack.push((on_pass, err_env, pass_bound));
                }
                CompactDagNodeView::Switch { place_extra, kind } => {
                    let place_steps: Vec<CompactPlaceStep> =
                        plan_ref.place_steps(place_extra).collect();
                    let place_ty =
                        self.resolve_dag_place_type(root_eff, &place_steps, &err_env, &view_calls)?;
                    match kind {
                        CompactSwitchView::Bool { on_false, on_true } => {
                            if !matches!(
                                self.fcu.pool.view(place_ty),
                                TermData::Primitive(Primitive::Bool)
                            ) {
                                return None;
                            }
                            stack.push((on_false, err_env.clone(), effective_bound.clone()));
                            stack.push((on_true, err_env, effective_bound));
                        }
                        CompactSwitchView::Optional {
                            on_null,
                            on_present,
                        } => {
                            match self.fcu.pool.view(place_ty) {
                                TermData::Optional(inner) if inner != TermId::NEVER => {}
                                _ => return None,
                            }
                            stack.push((on_null, err_env.clone(), effective_bound.clone()));
                            stack.push((on_present, err_env, effective_bound));
                        }
                        CompactSwitchView::Error {
                            on_ok, default_err, ..
                        } => {
                            let TermData::ErrorResult { errors, .. } = self.fcu.pool.view(place_ty)
                            else {
                                return None;
                            };
                            if errors.is_empty() {
                                return None;
                            }
                            let Ok(_tag_repr) = self.error_tag_repr(&errors) else {
                                return None;
                            };
                            let Ok(canon_errs) = self.canonical_error_order(errors) else {
                                return None;
                            };
                            let cases = kind.error_cases()?;
                            let mut seen_errs = FxHashSet::default();
                            let mut next_cases = Vec::with_capacity(cases.len());
                            for (err_sym, target) in cases {
                                let err_t = self.resolve_error_tag_sym(err_sym, &canon_errs)?;
                                if !seen_errs.insert(err_t) {
                                    return None;
                                }
                                next_cases.push((err_t, target));
                            }
                            if let Some(def) = default_err {
                                let mut def_env = err_env.clone();
                                if canon_errs.len() == 1 {
                                    def_env.push((place_steps.clone(), canon_errs[0]));
                                }
                                stack.push((def, def_env, effective_bound.clone()));
                            } else if exhaustive || seen_errs.len() == canon_errs.len() {
                                needs_unreach_bb = true;
                            } else {
                                needs_trap_bb = true;
                            }
                            for (err_t, target) in next_cases {
                                let mut case_env = err_env.clone();
                                case_env.push((place_steps.clone(), err_t));
                                stack.push((target, case_env, effective_bound.clone()));
                            }
                            stack.push((on_ok, err_env, effective_bound));
                        }
                        CompactSwitchView::Enum { default, .. } => {
                            let eff_enum_ty = if let Some(vc) = view_calls.get(&(
                                place_steps.clone(),
                                view_call_kind::VARIANT_TAG,
                                0,
                            )) {
                                vc.ret_ty
                            } else {
                                place_ty
                            };
                            if eff_enum_ty == TermId::SYMBOL {
                                let cases = kind.enum_cases()?;
                                let mut seen_names = FxHashSet::default();
                                for (tag, target) in cases {
                                    let body_ir::CompactVariantTag::Named(sym) = tag else {
                                        return None;
                                    };
                                    if !seen_names.insert(sym) {
                                        return None;
                                    }
                                    stack.push((target, err_env.clone(), effective_bound.clone()));
                                }
                                if let Some(def) = default {
                                    stack.push((def, err_env, effective_bound));
                                } else if exhaustive {
                                    needs_unreach_bb = true;
                                } else {
                                    needs_trap_bb = true;
                                }
                            } else {
                                let TermData::Nominal { decl, .. } =
                                    self.fcu.pool.view(eff_enum_ty)
                                else {
                                    return None;
                                };
                                let hdr = self.fcu.decls.nominals.get(decl.0)?;
                                if !matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                                    return None;
                                }
                                if self.is_unsupported_pattern_enum(decl) {
                                    return None;
                                }
                                let pe_opt = self.dag_fixed_pattern_enum(decl);
                                let cases = kind.enum_cases()?;
                                let mut seen_vidx = FxHashSet::default();
                                for (tag, target) in cases {
                                    let vidx = self.resolve_enum_variant_tag(decl, tag)?;
                                    if let Some(ref pe) = pe_opt
                                        && (vidx as usize) >= pe.variants.len()
                                    {
                                        return None;
                                    }
                                    if !seen_vidx.insert(vidx) {
                                        return None;
                                    }
                                    stack.push((target, err_env.clone(), effective_bound.clone()));
                                }
                                if let Some(def) = default {
                                    stack.push((def, err_env, effective_bound));
                                } else if exhaustive {
                                    needs_unreach_bb = true;
                                } else {
                                    needs_trap_bb = true;
                                }
                            }
                        }
                        CompactSwitchView::Int { default, .. } => {
                            let (signed, width) = self.dag_int_layout(place_ty)?;
                            let cases = kind.int_cases()?;
                            for c in cases {
                                if !Self::int_bounds_fit(signed, width, c.lo, c.hi) {
                                    return None;
                                }
                                stack.push((c.target, err_env.clone(), effective_bound.clone()));
                            }
                            if let Some(def) = default {
                                stack.push((def, err_env, effective_bound));
                            } else if exhaustive {
                                needs_unreach_bb = true;
                            } else {
                                needs_trap_bb = true;
                            }
                        }
                        CompactSwitchView::Char { default, .. } => {
                            if !matches!(
                                self.fcu.pool.view(place_ty),
                                TermData::Primitive(Primitive::Char)
                            ) {
                                return None;
                            }
                            let cases = kind.char_cases()?;
                            for c in cases {
                                stack.push((c.target, err_env.clone(), effective_bound.clone()));
                            }
                            if let Some(def) = default {
                                stack.push((def, err_env, effective_bound));
                            } else if exhaustive {
                                needs_unreach_bb = true;
                            } else {
                                needs_trap_bb = true;
                            }
                        }
                        CompactSwitchView::BitSlice {
                            lo,
                            hi,
                            width,
                            default,
                            ..
                        } => {
                            let TermData::Primitive(Primitive::BitVec(bv_w)) =
                                self.fcu.pool.view(place_ty)
                            else {
                                return None;
                            };
                            if width == 0
                                || width > 128
                                || lo >= hi
                                || hi > bv_w
                                || hi - lo != width
                            {
                                return None;
                            }
                            let cases = kind.bit_slice_cases()?;
                            for c in cases {
                                stack.push((c.target, err_env.clone(), effective_bound.clone()));
                            }
                            if let Some(def) = default {
                                stack.push((def, err_env, effective_bound));
                            } else if exhaustive {
                                needs_unreach_bb = true;
                            } else {
                                needs_trap_bb = true;
                            }
                        }
                        CompactSwitchView::ListLen { default, .. } => {
                            let vc = view_calls.get(&(
                                place_steps.clone(),
                                view_call_kind::LIST_LEN,
                                0,
                            ))?;
                            let (signed, _width) = self.dag_int_layout(vc.ret_ty)?;
                            if signed {
                                return None;
                            }
                            let cases = kind.list_len_cases()?;
                            for c in cases {
                                stack.push((c.target, err_env.clone(), effective_bound.clone()));
                            }
                            if let Some(def) = default {
                                stack.push((def, err_env, effective_bound));
                            } else if exhaustive {
                                needs_unreach_bb = true;
                            } else {
                                needs_trap_bb = true;
                            }
                        }
                        CompactSwitchView::Case {
                            id,
                            is_predicate,
                            on_miss,
                            on_hit,
                        } => {
                            let vc =
                                view_calls.get(&(place_steps.clone(), view_call_kind::CASE, id))?;
                            if is_predicate {
                                if vc.returns_optional
                                    || !matches!(
                                        self.fcu.pool.view(vc.ret_ty),
                                        TermData::Primitive(Primitive::Bool)
                                    )
                                {
                                    return None;
                                }
                            } else {
                                if !vc.returns_optional {
                                    return None;
                                }
                                match self.fcu.pool.view(vc.ret_ty) {
                                    TermData::Optional(inner) if inner != TermId::NEVER => {}
                                    _ => return None,
                                }
                            }
                            stack.push((on_miss, err_env.clone(), effective_bound.clone()));
                            stack.push((on_hit, err_env, effective_bound));
                        }
                        CompactSwitchView::Unknown(_) => return None,
                    }
                }
                CompactDagNodeView::Unknown(_) => return None,
            }
        }

        // Preserve arm source order for deterministic LLVM IR output.
        reachable_arms.sort_unstable();

        Some(ValidatedDagPlan {
            arm_bindings,
            arm_locals,
            reachable_nodes,
            reachable_arms,
            node_err_tys,
            view_calls,
            view_call_order,
            needs_trap_bb,
            needs_unreach_bb,
        })
    }

    fn strip_computation_wrapper(&self, mut ty: TermId) -> TermId {
        while let TermData::Computation { result, .. } = self.fcu.pool.view(ty) {
            ty = result;
        }
        ty
    }

    fn validate_arm_pattern_for_dag(
        &self,
        unit: &IirUnit,
        pat: PatId,
        raw_ty: TermId,
        bindings: &mut FxHashMap<fcu::SymId, LocalIdx>,
        locals: &mut Vec<LocalIdx>,
    ) -> bool {
        if pat.is_none() || pat.index() >= unit.patterns.len() {
            return true;
        }
        let ty = self.strip_computation_wrapper(raw_ty);
        match unit.patterns.view(pat) {
            PatView::Wild | PatView::Unit => true,
            PatView::Binding { local, inner } => {
                if local.index() >= unit.locals.len() {
                    return false;
                }
                let lmeta = &unit.locals[local.index()];
                let local_ty = self.strip_computation_wrapper(lmeta.ty.core);
                // Reject `by_ref` bindings (where `local_ty` is `*T` for non-pointer `ty`).
                if matches!(self.fcu.pool.view(local_ty), TermData::Pointer(_))
                    && !matches!(self.fcu.pool.view(ty), TermData::Pointer(_))
                {
                    return false;
                }
                let Some(sym) = lmeta.name.get() else {
                    // Synthetic unnamed local (from range or by-value custom view desugaring):
                    // not a user binding, recurse into `inner`.
                    return if inner.is_some() {
                        self.validate_arm_pattern_for_dag(unit, inner, ty, bindings, locals)
                    } else {
                        true
                    };
                };
                if let Some(&prev) = bindings.get(&sym) {
                    if prev != local {
                        return false;
                    }
                } else {
                    bindings.insert(sym, local);
                    locals.push(local);
                }
                if inner.is_some() {
                    self.validate_arm_pattern_for_dag(unit, inner, ty, bindings, locals)
                } else {
                    true
                }
            }
            PatView::LitInline(lit) => matches!(
                lit,
                PatInlineLit::Bool(_)
                    | PatInlineLit::Char(_)
                    | PatInlineLit::I32(_)
                    | PatInlineLit::U32(_)
            ),
            PatView::LitTerm(term) => match self.fcu.pool.view(term) {
                TermData::ValBool(_) | TermData::ValChar(_) | TermData::ValInt(_) => {
                    !is_float_term(self.fcu, ty)
                }
                TermData::ValBitVec { .. } => {
                    matches!(
                        self.fcu.pool.view(ty),
                        TermData::Primitive(Primitive::BitVec(_))
                    )
                }
                TermData::ValSymbol(_) => match self.fcu.pool.view(ty) {
                    TermData::Nominal { decl, .. } => {
                        self.fcu.decls.nominals.get(decl.0).is_some_and(|h| {
                            matches!(h.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
                        }) && !self.is_unsupported_pattern_enum(decl)
                    }
                    TermData::Primitive(Primitive::Symbol) => true,
                    _ => false,
                },
                _ => false,
            },
            PatView::LitPending { .. } => {
                self.dag_int_layout(ty).is_some()
                    || matches!(
                        self.fcu.pool.view(ty),
                        TermData::Primitive(Primitive::BitVec(w)) if w <= 128
                    )
            }
            PatView::OptionalAbsent => matches!(self.fcu.pool.view(ty), TermData::Optional(_)),
            PatView::OptionalPresent(inner) => match self.fcu.pool.view(ty) {
                TermData::Optional(it) if it != TermId::NEVER => {
                    self.validate_arm_pattern_for_dag(unit, inner, it, bindings, locals)
                }
                _ => false,
            },
            PatView::ErrorResult { label, inner } => {
                let TermData::ErrorResult { errors, result } = self.fcu.pool.view(ty) else {
                    return false;
                };
                if errors.is_empty() {
                    return false;
                }
                let Ok(canon_errs) = self.canonical_error_order(errors) else {
                    return false;
                };
                match label.get() {
                    None => {
                        self.validate_arm_pattern_for_dag(unit, inner, result, bindings, locals)
                    }
                    Some(err_t) if err_t == TermId::ANY_TYPE => {
                        if !inner.is_some() || matches!(unit.patterns.view(inner), PatView::Wild) {
                            true
                        } else if canon_errs.len() == 1 {
                            self.validate_arm_pattern_for_dag(
                                unit,
                                inner,
                                canon_errs[0],
                                bindings,
                                locals,
                            )
                        } else {
                            // Multi-error catch-all binding requires `emit_error_coerce`.
                            false
                        }
                    }
                    Some(err_t) => {
                        if !canon_errs.contains(&err_t) {
                            return false;
                        }
                        self.validate_arm_pattern_for_dag(unit, inner, err_t, bindings, locals)
                    }
                }
            }
            PatView::VariantUnit { declaration, .. } => {
                matches!(self.fcu.pool.view(ty), TermData::Nominal { decl, .. } if decl == declaration)
                    && !self.is_unsupported_pattern_enum(declaration)
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                let TermData::Nominal { decl, args } = self.fcu.pool.view(ty) else {
                    return false;
                };
                if decl != declaration || self.is_unsupported_pattern_enum(declaration) {
                    return false;
                }
                let arg_vec: Vec<TermId> = args.into_iter().collect();
                let field_terms = enum_variant_field_terms(self.fcu, decl, index, &arg_vec);
                for (fi, sp) in fields.iter().enumerate() {
                    let Some(&ft) = field_terms.get(fi) else {
                        return false;
                    };
                    if !self.validate_arm_pattern_for_dag(unit, sp, ft, bindings, locals) {
                        return false;
                    }
                }
                true
            }
            PatView::Tuple(fields) => {
                if let TermData::Nominal { decl, .. } = self.fcu.pool.view(ty) {
                    let Some(hdr) = self.fcu.decls.nominals.get(decl.0) else {
                        return false;
                    };
                    if hdr.kind != DeclKind::Struct || hdr.packed_mode == 2 {
                        return false;
                    }
                }
                for (fi, sp) in fields.iter().enumerate() {
                    let Some(ft) = self.project_field_term(ty, fi as u32) else {
                        return false;
                    };
                    if !self.validate_arm_pattern_for_dag(unit, sp, ft, bindings, locals) {
                        return false;
                    }
                }
                true
            }
            PatView::Record { fields, .. } => {
                match self.fcu.pool.view(ty) {
                    TermData::Nominal { decl, .. } => {
                        let Some(hdr) = self.fcu.decls.nominals.get(decl.0) else {
                            return false;
                        };
                        if hdr.kind != DeclKind::Struct || hdr.packed_mode == 2 {
                            return false;
                        }
                    }
                    TermData::Record(_) => {}
                    _ => return false,
                }
                for (fi, sp) in fields.iter().enumerate() {
                    let Some(ft) = self.project_field_term(ty, fi as u32) else {
                        return false;
                    };
                    if !self.validate_arm_pattern_for_dag(unit, sp, ft, bindings, locals) {
                        return false;
                    }
                }
                true
            }
            PatView::AnonRecord(fields) => {
                if !matches!(self.fcu.pool.view(ty), TermData::Record(_)) {
                    return false;
                }
                for (fsym, sp) in fields.iter() {
                    let Some((_, ft)) = self.resolve_record_field(ty, fsym) else {
                        return false;
                    };
                    if !self.validate_arm_pattern_for_dag(unit, sp, ft, bindings, locals) {
                        return false;
                    }
                }
                true
            }
            PatView::Or(alts) => {
                for alt in alts.iter() {
                    if !self.validate_arm_pattern_for_dag(unit, alt, ty, bindings, locals) {
                        return false;
                    }
                }
                true
            }
            // When `MatchPlanFlags::STRUCTURAL_EXACT` is set, `Observe` / `Guard` / `Then` inside
            // an arm pattern come solely from lossless range desugarings and qualified pure/stable
            // custom pattern views whose checks are compiled into `CompactMatchPlan`.
            PatView::Observe { local, inner } => {
                if local.index() >= unit.locals.len()
                    || unit.locals[local.index()].name.get().is_some()
                {
                    return false;
                }
                if inner.is_some() {
                    self.validate_arm_pattern_for_dag(unit, inner, ty, bindings, locals)
                } else {
                    true
                }
            }
            PatView::Guard { pattern, .. } => {
                self.validate_arm_pattern_for_dag(unit, pattern, ty, bindings, locals)
            }
            PatView::Then { first, next, .. } => {
                if !self.validate_arm_pattern_for_dag(unit, first, ty, bindings, locals) {
                    return false;
                }
                if next.is_some() {
                    let Some(&(_, val_iir)) = unit.pat_exprs.iter().find(|&&(p, _)| p == pat)
                    else {
                        return false;
                    };
                    if !val_iir.is_some() || val_iir.index() >= unit.tys.len() {
                        return false;
                    }
                    let next_ty = unit.tys[val_iir.index()].core;
                    self.validate_arm_pattern_for_dag(unit, next, next_ty, bindings, locals)
                } else {
                    true
                }
            }
            PatView::Remap { .. }
            | PatView::TypeTuple(_)
            | PatView::NominalType { .. }
            | PatView::NormalForm { .. }
            | PatView::CodeEvidence(_)
            | PatView::Unknown(_, _) => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_dag_bindings(
        &self,
        unit: &IirUnit,
        plan: &CompactMatchPlan,
        arm_bindings: &FxHashMap<fcu::SymId, LocalIdx>,
        bindings_raw: &[u32],
        root_ty: TermId,
        err_env: &[(Vec<CompactPlaceStep>, TermId)],
        view_calls: &FxHashMap<ViewCallKey, ValidatedViewCall>,
    ) -> bool {
        let plan_ref = plan.as_ref();
        for b in decode_bindings(bindings_raw) {
            let Some(&local) = arm_bindings.get(&b.name) else {
                return false;
            };
            if local.index() >= unit.locals.len() {
                return false;
            }
            let steps: Vec<CompactPlaceStep> = plan_ref.place_steps(b.place_extra).collect();
            let Some(place_ty) = self.resolve_dag_place_type(root_ty, &steps, err_env, view_calls)
            else {
                return false;
            };
            let local_ty = self.strip_computation_wrapper(unit.locals[local.index()].ty.core);
            if place_ty != local_ty && !self.bitvec_slice_binding_compatible(place_ty, local_ty) {
                return false;
            }
        }
        true
    }

    fn resolve_dag_place_type(
        &self,
        root_ty: TermId,
        steps: &[CompactPlaceStep],
        err_env: &[(Vec<CompactPlaceStep>, TermId)],
        view_calls: &FxHashMap<ViewCallKey, ValidatedViewCall>,
    ) -> Option<TermId> {
        let mut cur = self.strip_computation_wrapper(root_ty);
        for (si, &step) in steps.iter().enumerate() {
            cur = self.strip_computation_wrapper(cur);
            if matches!(self.fcu.pool.view(cur), TermData::Pointer(_)) {
                return None;
            }
            let prefix = steps[..si].to_vec();
            cur = match step {
                CompactPlaceStep::TupleField(idx) => self.project_field_term(cur, idx)?,
                CompactPlaceStep::RecordField(sym) => {
                    if let Some(vc) = view_calls
                        .get(&(prefix.clone(), view_call_kind::STRUCT_FIELD, sym.0))
                        .or_else(|| view_calls.get(&(prefix, view_call_kind::MAP_FIELD, sym.0)))
                    {
                        vc.ret_ty
                    } else {
                        let (_, fty) = self.resolve_record_field(cur, sym)?;
                        fty
                    }
                }
                CompactPlaceStep::OptionalInner => match self.fcu.pool.view(cur) {
                    TermData::Optional(inner) if inner != TermId::NEVER => inner,
                    _ => return None,
                },
                CompactPlaceStep::ErrorOkInner => match self.fcu.pool.view(cur) {
                    TermData::ErrorResult { result, .. } => result,
                    _ => return None,
                },
                CompactPlaceStep::ErrorErrInner => {
                    let TermData::ErrorResult { errors, .. } = self.fcu.pool.view(cur) else {
                        return None;
                    };
                    if errors.len() == 1 {
                        errors[0]
                    } else {
                        err_env
                            .iter()
                            .rev()
                            .find(|(p, _)| *p == prefix)
                            .map(|(_, t)| *t)?
                    }
                }
                CompactPlaceStep::VariantTupleField { tag, index } => {
                    if index == 0
                        && let body_ir::CompactVariantTag::Named(sym) = tag
                        && let Some(vc) = view_calls.get(&(
                            prefix.clone(),
                            view_call_kind::VARIANT_PAYLOAD,
                            sym.0,
                        ))
                    {
                        vc.ret_ty
                    } else {
                        let TermData::Nominal { decl, args } = self.fcu.pool.view(cur) else {
                            return None;
                        };
                        if self.is_unsupported_pattern_enum(decl) {
                            return None;
                        }
                        let vidx = self.resolve_enum_variant_tag(decl, tag)?;
                        if let Some(pe) = self.dag_fixed_pattern_enum(decl) {
                            let vspec = pe.variants.get(vidx as usize)?;
                            let fspec = vspec.fields.get(index as usize)?;
                            if fspec.bit_width == 0
                                || fspec.bit_start + fspec.bit_width > pe.bit_width
                            {
                                return None;
                            }
                            fspec.ty
                        } else {
                            let arg_vec: Vec<TermId> = args.into_iter().collect();
                            let fterms = enum_variant_field_terms(self.fcu, decl, vidx, &arg_vec);
                            *fterms.get(index as usize)?
                        }
                    }
                }
                CompactPlaceStep::VariantRecordField { tag, field } => {
                    let TermData::Nominal { decl, args } = self.fcu.pool.view(cur) else {
                        return None;
                    };
                    if self.is_unsupported_pattern_enum(decl) {
                        return None;
                    }
                    let vidx = self.resolve_enum_variant_tag(decl, tag)?;
                    if let Some(pe) = self.dag_fixed_pattern_enum(decl) {
                        let vspec = pe.variants.get(vidx as usize)?;
                        let fspec = vspec.fields.iter().find(|f| f.name == field)?;
                        if fspec.bit_width == 0 || fspec.bit_start + fspec.bit_width > pe.bit_width
                        {
                            return None;
                        }
                        fspec.ty
                    } else {
                        let arg_vec: Vec<TermId> = args.into_iter().collect();
                        let (_, fty) =
                            self.resolve_enum_variant_record_field(decl, vidx, &arg_vec, field)?;
                        fty
                    }
                }
                CompactPlaceStep::BitSlice { lo, hi } => {
                    let TermData::Primitive(Primitive::BitVec(w)) = self.fcu.pool.view(cur) else {
                        return None;
                    };
                    if lo >= hi || hi > w {
                        return None;
                    }
                    self.fcu.pool.intern_term(
                        semantic_pool::ThreadId::MAIN,
                        &semantic_pool::TermKey::Primitive(Primitive::BitVec(hi - lo)),
                    )
                }
                CompactPlaceStep::ListElem(idx) => {
                    view_calls
                        .get(&(prefix, view_call_kind::LIST_ELEM, idx))?
                        .ret_ty
                }
                CompactPlaceStep::ListRest(start) => {
                    view_calls
                        .get(&(prefix, view_call_kind::LIST_REST, start))?
                        .ret_ty
                }
                CompactPlaceStep::CasePayload(case_id) => {
                    let vc = view_calls.get(&(prefix, view_call_kind::CASE, case_id))?;
                    if vc.returns_optional {
                        match self.fcu.pool.view(vc.ret_ty) {
                            TermData::Optional(inner) if inner != TermId::NEVER => inner,
                            _ => return None,
                        }
                    } else {
                        vc.ret_ty
                    }
                }
            };
        }
        Some(self.strip_computation_wrapper(cur))
    }

    // ── Place, Lazy-Cached View Calls & Binding Emission ─────────────────────

    #[allow(clippy::too_many_arguments)]
    fn emit_dag_view_call(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        view_caches: &FxHashMap<ViewCallKey, DagViewCacheSlot>,
        key: &ViewCallKey,
        place_val: LlvmValId,
    ) -> Result<(LlvmValId, TermId), EmitError> {
        let Some(&slot) = view_caches.get(key) else {
            return Err(EmitError::MalformedUnit(
                "missing validated DAG custom-view cache slot".into(),
            ));
        };
        let i8_ty = self.sink.define_type(LlvmTypeDesc::Int(8));
        let zero_i8 = self.sink.const_int(i8_ty, 0, false);
        let one_i8 = self.sink.const_int(i8_ty, 1, false);
        let flg = self.sink.build_load(i8_ty, slot.flag_slot, "dag_vc_f");
        let is_cached = self
            .sink
            .build_icmp(LlvmCmpPred::Ne, flg, zero_i8, "dag_vc_hit");

        let eval_lbl = self.fresh_label("dag_vc_eval");
        let cont_lbl = self.fresh_label("dag_vc_cont");
        let eval_bb = self.sink.append_block(ctx.func, &eval_lbl);
        let cont_bb = self.sink.append_block(ctx.func, &cont_lbl);
        self.sink.build_cond_br(is_cached, cont_bb, eval_bb);

        self.sink.position_at_end(eval_bb);
        ctx.current_bb = eval_bb;
        ctx.terminated = false;
        let obs = slot.info.observe_local;
        if obs.index() < ctx.local_slots.len() {
            self.sink
                .build_store(place_val, ctx.local_slots[obs.index()]);
        }
        let computed = self.emit_inst(ctx, slot.info.call_iir)?;
        if !ctx.terminated {
            if !self.is_void_term(slot.info.ret_ty) {
                self.sink.build_store(computed, slot.val_slot);
            }
            self.sink.build_store(one_i8, slot.flag_slot);
            self.sink.build_br(cont_bb);
        }

        self.sink.position_at_end(cont_bb);
        ctx.current_bb = cont_bb;
        ctx.terminated = false;
        let out_val = if self.is_void_term(slot.info.ret_ty) {
            self.sink.const_null(slot.val_ll_ty)
        } else {
            self.sink
                .build_load(slot.val_ll_ty, slot.val_slot, "dag_vc_v")
        };
        Ok((out_val, slot.info.ret_ty))
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_dag_bindings(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        plan: &CompactMatchPlan,
        spec: &ValidatedDagPlan,
        view_caches: &FxHashMap<ViewCallKey, DagViewCacheSlot>,
        node_idx: u32,
        arm_index: usize,
        bindings_raw: &[u32],
        scrut_val: LlvmValId,
        scrut_ty_term: TermId,
    ) -> Result<(), EmitError> {
        for b in decode_bindings(bindings_raw) {
            let local = spec.arm_bindings[arm_index][&b.name];
            let (val, val_ty) = self.emit_dag_place(
                ctx,
                plan,
                spec,
                view_caches,
                node_idx,
                b.place_extra,
                scrut_val,
                scrut_ty_term,
            )?;
            if ctx.terminated {
                return Ok(());
            }
            if local.index() < ctx.local_slots.len() {
                let local_ty =
                    self.strip_computation_wrapper(ctx.unit.locals[local.index()].ty.core);
                let store_val = if val_ty != local_ty
                    && !matches!(
                        lower_term_to_physical_type(self.fcu, local_ty),
                        PhysicalLlvmType::Int(_)
                    ) {
                    let dst_ll = self.lower_type(local_ty);
                    self.sink
                        .build_conv(UnaryConvOp::BitConvert, val, dst_ll, "dag_bv_cast")
                } else {
                    val
                };
                self.sink
                    .build_store(store_val, ctx.local_slots[local.index()]);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_dag_place(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        plan: &CompactMatchPlan,
        spec: &ValidatedDagPlan,
        view_caches: &FxHashMap<ViewCallKey, DagViewCacheSlot>,
        node_idx: u32,
        place_extra: ExtraIdx,
        scrut_val: LlvmValId,
        scrut_ty_term: TermId,
    ) -> Result<(LlvmValId, TermId), EmitError> {
        let steps: Vec<CompactPlaceStep> = plan.as_ref().place_steps(place_extra).collect();
        let mut cur_val = scrut_val;
        let mut cur_ty = self.strip_computation_wrapper(scrut_ty_term);

        for (si, &step) in steps.iter().enumerate() {
            cur_ty = self.strip_computation_wrapper(cur_ty);
            let prefix = steps[..si].to_vec();
            match step {
                CompactPlaceStep::TupleField(idx) => {
                    let next_ty = self.project_field_term(cur_ty, idx).ok_or_else(|| {
                        EmitError::MalformedUnit("DAG TupleField out of bounds".into())
                    })?;
                    let phys_idx =
                        crate::llvm_emit::struct_physical_field_index(self.fcu, cur_ty, idx);
                    cur_val = self.sink.build_extract_value(cur_val, phys_idx, "dag_tf");
                    cur_ty = next_ty;
                }
                CompactPlaceStep::RecordField(sym) => {
                    let struct_key = (prefix.clone(), view_call_kind::STRUCT_FIELD, sym.0);
                    let map_key = (prefix, view_call_kind::MAP_FIELD, sym.0);
                    if view_caches.contains_key(&struct_key) {
                        let (v, t) =
                            self.emit_dag_view_call(ctx, view_caches, &struct_key, cur_val)?;
                        cur_val = v;
                        cur_ty = t;
                    } else if view_caches.contains_key(&map_key) {
                        let (v, t) =
                            self.emit_dag_view_call(ctx, view_caches, &map_key, cur_val)?;
                        cur_val = v;
                        cur_ty = t;
                    } else {
                        let (fidx, next_ty) =
                            self.resolve_record_field(cur_ty, sym).ok_or_else(|| {
                                EmitError::MalformedUnit("DAG RecordField unresolved".into())
                            })?;
                        let phys_idx =
                            crate::llvm_emit::struct_physical_field_index(self.fcu, cur_ty, fidx);
                        cur_val = self.sink.build_extract_value(cur_val, phys_idx, "dag_rf");
                        cur_ty = next_ty;
                    }
                }
                CompactPlaceStep::OptionalInner => {
                    let TermData::Optional(inner_ty) = self.fcu.pool.view(cur_ty) else {
                        return Err(EmitError::MalformedUnit(
                            "DAG OptionalInner on non-Optional".into(),
                        ));
                    };
                    if !self.fcu.has_option_case_impl(inner_ty) {
                        cur_val = self.sink.build_extract_value(cur_val, 1, "dag_opt");
                    }
                    cur_ty = inner_ty;
                }
                CompactPlaceStep::ErrorOkInner => {
                    let TermData::ErrorResult { result, .. } = self.fcu.pool.view(cur_ty) else {
                        return Err(EmitError::MalformedUnit(
                            "DAG ErrorOkInner on non-ErrorResult".into(),
                        ));
                    };
                    let pay_ty = self.lower_type(result);
                    cur_val = if self.is_void_term(result) {
                        self.sink.const_null(pay_ty)
                    } else {
                        let cur_llvm_ty = self.lower_type(cur_ty);
                        let slot = self.sink.build_alloca(cur_llvm_ty, "dag_eok");
                        self.sink.build_store(cur_val, slot);
                        let pptr = self
                            .sink
                            .build_struct_gep(cur_llvm_ty, slot, 1, "dag_eok_p");
                        self.sink.build_load(pay_ty, pptr, "dag_eok_v")
                    };
                    cur_ty = result;
                }
                CompactPlaceStep::ErrorErrInner => {
                    let TermData::ErrorResult { errors, .. } = self.fcu.pool.view(cur_ty) else {
                        return Err(EmitError::MalformedUnit(
                            "DAG ErrorErrInner on non-ErrorResult".into(),
                        ));
                    };
                    let err_ty = if errors.len() == 1 {
                        errors[0]
                    } else {
                        let prefix = steps[..si].to_vec();
                        spec.node_err_tys
                            .get(&(node_idx, prefix))
                            .copied()
                            .ok_or_else(|| {
                                EmitError::MalformedUnit(
                                    "DAG ErrorErrInner missing concrete error type".into(),
                                )
                            })?
                    };
                    let pay_ty = self.lower_type(err_ty);
                    cur_val = if self.is_void_term(err_ty) {
                        self.sink.const_null(pay_ty)
                    } else {
                        let cur_llvm_ty = self.lower_type(cur_ty);
                        let slot = self.sink.build_alloca(cur_llvm_ty, "dag_eerr");
                        self.sink.build_store(cur_val, slot);
                        let pptr = self
                            .sink
                            .build_struct_gep(cur_llvm_ty, slot, 1, "dag_eerr_p");
                        self.sink.build_load(pay_ty, pptr, "dag_eerr_v")
                    };
                    cur_ty = err_ty;
                }
                CompactPlaceStep::VariantTupleField { tag, index } => {
                    if index == 0
                        && let body_ir::CompactVariantTag::Named(sym) = tag
                    {
                        let key = (prefix.clone(), view_call_kind::VARIANT_PAYLOAD, sym.0);
                        if view_caches.contains_key(&key) {
                            let (v, t) =
                                self.emit_dag_view_call(ctx, view_caches, &key, cur_val)?;
                            cur_val = v;
                            cur_ty = t;
                            continue;
                        }
                    }
                    let TermData::Nominal { decl, args } = self.fcu.pool.view(cur_ty) else {
                        return Err(EmitError::MalformedUnit(
                            "DAG VariantTupleField on non-Enum".into(),
                        ));
                    };
                    let vidx = self.resolve_enum_variant_tag(decl, tag).ok_or_else(|| {
                        EmitError::MalformedUnit("DAG VariantTupleField unknown variant".into())
                    })?;
                    if let Some(pe) = self.dag_fixed_pattern_enum(decl) {
                        let vspec = pe.variants.get(vidx as usize).ok_or_else(|| {
                            EmitError::MalformedUnit(
                                "DAG VariantTupleField pattern enum variant OOB".into(),
                            )
                        })?;
                        let fspec = vspec.fields.get(index as usize).ok_or_else(|| {
                            EmitError::MalformedUnit(
                                "DAG VariantTupleField pattern enum field OOB".into(),
                            )
                        })?;
                        if crate::llvm_emit::is_overaligned_scalar_enum(self.fcu, decl, cur_ty) {
                            cur_val = self.sink.build_extract_value(cur_val, 0, "dag_pe_w");
                        }
                        cur_val = self.emit_dag_pattern_enum_field(cur_val, fspec);
                        cur_ty = fspec.ty;
                    } else {
                        let arg_vec: Vec<TermId> = args.into_iter().collect();
                        let fterms = enum_variant_field_terms(self.fcu, decl, vidx, &arg_vec);
                        let fty = *fterms.get(index as usize).ok_or_else(|| {
                            EmitError::MalformedUnit("DAG VariantTupleField field OOB".into())
                        })?;
                        cur_val = self.emit_dag_enum_payload_field(
                            cur_val, cur_ty, decl, &arg_vec, &fterms, index,
                        );
                        cur_ty = fty;
                    }
                }
                CompactPlaceStep::VariantRecordField { tag, field } => {
                    let TermData::Nominal { decl, args } = self.fcu.pool.view(cur_ty) else {
                        return Err(EmitError::MalformedUnit(
                            "DAG VariantRecordField on non-Enum".into(),
                        ));
                    };
                    let vidx = self.resolve_enum_variant_tag(decl, tag).ok_or_else(|| {
                        EmitError::MalformedUnit("DAG VariantRecordField unknown variant".into())
                    })?;
                    if let Some(pe) = self.dag_fixed_pattern_enum(decl) {
                        let vspec = pe.variants.get(vidx as usize).ok_or_else(|| {
                            EmitError::MalformedUnit(
                                "DAG VariantRecordField pattern enum variant OOB".into(),
                            )
                        })?;
                        let fspec =
                            vspec
                                .fields
                                .iter()
                                .find(|f| f.name == field)
                                .ok_or_else(|| {
                                    EmitError::MalformedUnit(
                                        "DAG VariantRecordField pattern enum unknown field".into(),
                                    )
                                })?;
                        if crate::llvm_emit::is_overaligned_scalar_enum(self.fcu, decl, cur_ty) {
                            cur_val = self.sink.build_extract_value(cur_val, 0, "dag_pe_w");
                        }
                        cur_val = self.emit_dag_pattern_enum_field(cur_val, fspec);
                        cur_ty = fspec.ty;
                    } else {
                        let arg_vec: Vec<TermId> = args.into_iter().collect();
                        let (fidx, fty) = self
                            .resolve_enum_variant_record_field(decl, vidx, &arg_vec, field)
                            .ok_or_else(|| {
                                EmitError::MalformedUnit(
                                    "DAG VariantRecordField unknown field".into(),
                                )
                            })?;
                        let fterms = enum_variant_field_terms(self.fcu, decl, vidx, &arg_vec);
                        cur_val = self.emit_dag_enum_payload_field(
                            cur_val, cur_ty, decl, &arg_vec, &fterms, fidx,
                        );
                        cur_ty = fty;
                    }
                }
                CompactPlaceStep::BitSlice { lo, hi } => {
                    let width = hi - lo;
                    cur_val = self.sink.build_bit_extract(cur_val, lo, width, "dag_bs");
                    cur_ty = self.fcu.pool.intern_term(
                        semantic_pool::ThreadId::MAIN,
                        &semantic_pool::TermKey::Primitive(Primitive::BitVec(width)),
                    );
                }
                CompactPlaceStep::ListElem(idx) => {
                    let key = (prefix, view_call_kind::LIST_ELEM, idx);
                    let (v, t) = self.emit_dag_view_call(ctx, view_caches, &key, cur_val)?;
                    cur_val = v;
                    cur_ty = t;
                }
                CompactPlaceStep::ListRest(start) => {
                    let key = (prefix, view_call_kind::LIST_REST, start);
                    let (v, t) = self.emit_dag_view_call(ctx, view_caches, &key, cur_val)?;
                    cur_val = v;
                    cur_ty = t;
                }
                CompactPlaceStep::CasePayload(case_id) => {
                    let key = (prefix, view_call_kind::CASE, case_id);
                    let returns_opt = view_caches
                        .get(&key)
                        .is_some_and(|s| s.info.returns_optional);
                    let (mut v, mut t) =
                        self.emit_dag_view_call(ctx, view_caches, &key, cur_val)?;
                    if returns_opt {
                        let TermData::Optional(inner_ty) = self.fcu.pool.view(t) else {
                            return Err(EmitError::MalformedUnit(
                                "DAG CasePayload on non-Optional".into(),
                            ));
                        };
                        if !self.fcu.has_option_case_impl(inner_ty) {
                            v = self.sink.build_extract_value(v, 1, "dag_case_pay");
                        }
                        t = inner_ty;
                    }
                    cur_val = v;
                    cur_ty = t;
                }
            }
        }
        Ok((cur_val, cur_ty))
    }

    fn emit_dag_enum_payload_field(
        &mut self,
        enum_val: LlvmValId,
        enum_ty_term: TermId,
        decl: DeclId,
        args: &[TermId],
        field_terms: &[TermId],
        field_idx: u32,
    ) -> LlvmValId {
        let repr = enum_physical_repr(self.fcu, decl, args);
        let ft = field_terms[field_idx as usize];
        match repr {
            EnumPhysicalRepr::ZeroSized | EnumPhysicalRepr::UnitTag { .. } => {
                let f_ll = self.lower_type(ft);
                self.sink.const_null(f_ll)
            }
            EnumPhysicalRepr::SingleVariantPayload { field_count } => {
                if field_count == 1 {
                    if crate::llvm_emit::is_overaligned_scalar_enum(self.fcu, decl, enum_ty_term) {
                        self.sink.build_extract_value(enum_val, 0, "dag_evf")
                    } else {
                        enum_val
                    }
                } else {
                    self.sink
                        .build_extract_value(enum_val, field_idx, "dag_evf")
                }
            }
            EnumPhysicalRepr::TaggedUnion { .. } => {
                let enum_ll_ty = self.lower_type(enum_ty_term);
                let field_ll_tys: Vec<LlvmTypeId> =
                    field_terms.iter().map(|&t| self.lower_type(t)).collect();
                let pay_struct_ty = self.sink.define_type(LlvmTypeDesc::Struct {
                    fields: field_ll_tys,
                    packed: false,
                });
                let slot = self.sink.build_alloca(enum_ll_ty, "dag_ev_unp");
                self.sink.build_store(enum_val, slot);
                let pptr = self
                    .sink
                    .build_struct_gep(enum_ll_ty, slot, 1, "dag_ev_pptr");
                let tup_val = self.sink.build_load(pay_struct_ty, pptr, "dag_ev_pay");
                self.sink.build_extract_value(tup_val, field_idx, "dag_evf")
            }
        }
    }

    // ── Switch Emission (Genuine LLVM `switch` + Tight Range Checks) ─────────

    #[allow(clippy::too_many_arguments)]
    fn emit_dag_switch(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        plan: &CompactMatchPlan,
        view_caches: &FxHashMap<ViewCallKey, DagViewCacheSlot>,
        place_steps: &[CompactPlaceStep],
        place_val: LlvmValId,
        place_ty: TermId,
        kind: CompactSwitchView<'_>,
        node_bbs: &FxHashMap<u32, LlvmBlockId>,
        trap_bb: Option<LlvmBlockId>,
        unreach_bb: Option<LlvmBlockId>,
    ) -> Result<(), EmitError> {
        let exhaustive = plan.flags.contains(MatchPlanFlags::EXHAUSTIVE);
        let resolve_default = |def: Option<u32>| -> LlvmBlockId {
            if let Some(d) = def {
                node_bbs[&d]
            } else if exhaustive {
                unreach_bb.or(trap_bb).expect("default terminator BB")
            } else {
                trap_bb.or(unreach_bb).expect("trap terminator BB")
            }
        };

        match kind {
            CompactSwitchView::Bool { on_false, on_true } => {
                self.sink
                    .build_cond_br(place_val, node_bbs[&on_true], node_bbs[&on_false]);
            }
            CompactSwitchView::Optional {
                on_null,
                on_present,
            } => {
                let TermData::Optional(inner_ty) = self.fcu.pool.view(place_ty) else {
                    return Err(EmitError::MalformedUnit(
                        "DAG Optional on non-Optional".into(),
                    ));
                };
                let is_some = if self.fcu.has_option_case_impl(inner_ty) {
                    let inner_ll = self.lower_type(inner_ty);
                    self.emit_option_case_is_some(ctx, place_val, inner_ty, inner_ll)?
                } else {
                    self.sink.build_extract_value(place_val, 0, "dag_opt_tag")
                };
                self.sink
                    .build_cond_br(is_some, node_bbs[&on_present], node_bbs[&on_null]);
            }
            CompactSwitchView::Error {
                on_ok, default_err, ..
            } => {
                let TermData::ErrorResult { errors, .. } = self.fcu.pool.view(place_ty) else {
                    return Err(EmitError::MalformedUnit(
                        "DAG Error on non-ErrorResult".into(),
                    ));
                };
                let tag_repr = self.error_tag_repr(&errors)?;
                let canon_errs = self.canonical_error_order(errors)?;
                let def_bb = resolve_default(default_err);
                let raw_err_cases = kind.error_cases().ok_or_else(|| {
                    EmitError::MalformedUnit("DAG Error switch missing cases".into())
                })?;
                let mut err_cases: Vec<(TermId, LlvmBlockId)> = Vec::new();
                for (sym, tgt) in raw_err_cases {
                    let et = self
                        .resolve_error_tag_sym(sym, &canon_errs)
                        .ok_or_else(|| {
                            EmitError::MalformedUnit("DAG Error switch unresolved error tag".into())
                        })?;
                    err_cases.push((et, node_bbs[&tgt]));
                }

                match tag_repr {
                    semantic_pool::ErrorTagRepr::LocalCompact { bits } => {
                        let tag_val = self.sink.build_extract_value(place_val, 0, "dag_etag");
                        let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(bits));
                        let mut sw_cases = Vec::with_capacity(1 + err_cases.len());
                        sw_cases.push((self.sink.const_int(tag_ty, 0, false), node_bbs[&on_ok]));
                        for (et, dest) in err_cases {
                            let tag_num = Self::error_member_tag(&canon_errs, et)?;
                            sw_cases.push((self.sink.const_int(tag_ty, tag_num, false), dest));
                        }
                        self.sink.build_switch(tag_val, def_bb, &sw_cases);
                    }
                    semantic_pool::ErrorTagRepr::OpenTypeId128Align8 => {
                        let is_ok = self.emit_error_tag_is_ok(tag_repr, place_val);
                        if err_cases.is_empty() {
                            self.sink.build_cond_br(is_ok, node_bbs[&on_ok], def_bb);
                        } else {
                            let first_err_lbl = self.fresh_label("dag_etid");
                            let mut cur_bb = self.sink.append_block(ctx.func, &first_err_lbl);
                            self.sink.build_cond_br(is_ok, node_bbs[&on_ok], cur_bb);
                            for (ci, &(et, dest)) in err_cases.iter().enumerate() {
                                self.sink.position_at_end(cur_bb);
                                ctx.current_bb = cur_bb;
                                let next_bb = if ci + 1 < err_cases.len() {
                                    let lbl = self.fresh_label("dag_etid");
                                    self.sink.append_block(ctx.func, &lbl)
                                } else {
                                    def_bb
                                };
                                let tag_num = Self::error_member_tag(&canon_errs, et)?;
                                let eq =
                                    self.emit_error_tag_matches(tag_repr, place_val, tag_num, et);
                                self.sink.build_cond_br(eq, dest, next_bb);
                                cur_bb = next_bb;
                            }
                        }
                    }
                }
            }
            CompactSwitchView::Enum { default, .. } => {
                let tag_key = (place_steps.to_vec(), view_call_kind::VARIANT_TAG, 0);
                let (sw_val, sw_ty) = if view_caches.contains_key(&tag_key) {
                    self.emit_dag_view_call(ctx, view_caches, &tag_key, place_val)?
                } else {
                    (place_val, place_ty)
                };
                let def_bb = resolve_default(default);
                if sw_ty == TermId::SYMBOL {
                    let text_ty = self.lower_type(TermId::SYMBOL);
                    let cases = kind.enum_cases().ok_or_else(|| {
                        EmitError::MalformedUnit("DAG Symbol switch missing enum cases".into())
                    })?;
                    // Dispatch on byte length, then distinguish equal-length names
                    // by content. No hash or global address defines Symbol identity.
                    let mut groups = std::collections::BTreeMap::new();
                    for (tag, tgt) in cases {
                        let CompactVariantTag::Named(sym) = tag else {
                            return Err(EmitError::MalformedUnit(
                                "expected named Symbol case".into(),
                            ));
                        };
                        let len = self.fcu.pool.sym_str(sym).len();
                        groups
                            .entry(len)
                            .or_insert_with(Vec::new)
                            .push((sym, node_bbs[&tgt]));
                    }
                    let len_ty = self
                        .sink
                        .define_type(LlvmTypeDesc::Int(self.fcu.target_pointer_bits));
                    let len = self.sink.build_extract_value(sw_val, 1, "symbol_len");
                    let branches: Vec<_> = groups
                        .keys()
                        .map(|&n| {
                            let label = self.fresh_label("symbol_group");
                            (
                                self.sink.const_int(len_ty, n as u64, false),
                                self.sink.append_block(ctx.func, &label),
                            )
                        })
                        .collect();
                    self.sink.build_switch(len, def_bb, &branches);
                    for ((n, group), (_, mut block)) in groups.into_iter().zip(branches) {
                        let mut entries = group.into_iter().peekable();
                        while let Some((sym, target)) = entries.next() {
                            self.sink.position_at_end(block);
                            ctx.current_bb = block;
                            if n == 0 {
                                self.sink.build_br(target);
                                break;
                            }
                            let literal = self.emit_text_literal(sym, text_ty);
                            let eq = self.sink.build_str_eq(sw_val, literal, "symbol_eq");
                            block = if entries.peek().is_some() {
                                let label = self.fresh_label("symbol_next");
                                self.sink.append_block(ctx.func, &label)
                            } else {
                                def_bb
                            };
                            self.sink.build_cond_br(eq, target, block);
                        }
                    }
                    return Ok(());
                }
                let TermData::Nominal { decl, args } = self.fcu.pool.view(sw_ty) else {
                    return Err(EmitError::MalformedUnit("DAG Enum on non-Enum".into()));
                };
                let raw_enum_cases = kind.enum_cases().ok_or_else(|| {
                    EmitError::MalformedUnit("DAG Enum switch missing enum cases".into())
                })?;
                let mut cases: Vec<(u32, LlvmBlockId)> = Vec::new();
                for (tag, tgt) in raw_enum_cases {
                    let vidx = self.resolve_enum_variant_tag(decl, tag).ok_or_else(|| {
                        EmitError::MalformedUnit("DAG Enum switch unresolved variant tag".into())
                    })?;
                    cases.push((vidx, node_bbs[&tgt]));
                }

                if let Some(pe) = self.dag_fixed_pattern_enum(decl) {
                    let raw_sw = if crate::llvm_emit::is_overaligned_scalar_enum(
                        self.fcu, decl, sw_ty,
                    ) {
                        self.sink.build_extract_value(sw_val, 0, "dag_pe_w")
                    } else {
                        sw_val
                    };
                    self.emit_dag_pattern_enum_switch(ctx, &pe, raw_sw, &cases, def_bb);
                    return Ok(());
                }

                let arg_vec: Vec<TermId> = args.into_iter().collect();
                let repr = enum_physical_repr(self.fcu, decl, &arg_vec);

                match repr {
                    EnumPhysicalRepr::ZeroSized | EnumPhysicalRepr::SingleVariantPayload { .. } => {
                        let dest = cases
                            .iter()
                            .find(|&&(vidx, _)| vidx == 0)
                            .map(|&(_, bb)| bb)
                            .unwrap_or(def_bb);
                        self.sink.build_br(dest);
                    }
                    EnumPhysicalRepr::UnitTag { tag_bits } => {
                        let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                        let tag_val = if crate::llvm_emit::is_overaligned_scalar_enum(
                            self.fcu, decl, sw_ty,
                        ) {
                            self.sink.build_extract_value(sw_val, 0, "dag_etag")
                        } else {
                            sw_val
                        };
                        let sw_cases: Vec<(LlvmValId, LlvmBlockId)> = cases
                            .into_iter()
                            .map(|(vidx, bb)| (self.sink.const_int(tag_ty, vidx as u64, false), bb))
                            .collect();
                        self.sink.build_switch(tag_val, def_bb, &sw_cases);
                    }
                    EnumPhysicalRepr::TaggedUnion { tag_bits } => {
                        let tag_ty = self.sink.define_type(LlvmTypeDesc::Int(tag_bits));
                        let tag_val = self.sink.build_extract_value(sw_val, 0, "dag_etag");
                        let sw_cases: Vec<(LlvmValId, LlvmBlockId)> = cases
                            .into_iter()
                            .map(|(vidx, bb)| (self.sink.const_int(tag_ty, vidx as u64, false), bb))
                            .collect();
                        self.sink.build_switch(tag_val, def_bb, &sw_cases);
                    }
                }
            }
            CompactSwitchView::Int { default, .. } => {
                let (signed, width) = self.dag_int_layout(place_ty).ok_or_else(|| {
                    EmitError::MalformedUnit("DAG Int switch on non-integer place".into())
                })?;
                let int_ty = self.lower_type(place_ty);
                let def_bb = resolve_default(default);
                let (min_dom, max_dom) = Self::int_domain_bounds(signed, width);
                let mut point_cases: Vec<(LlvmValId, LlvmBlockId)> = Vec::new();
                let mut range_cases: Vec<(Option<u128>, Option<u128>, LlvmBlockId)> = Vec::new();
                let mut seen_points = FxHashSet::default();

                let int_cases = kind.int_cases().ok_or_else(|| {
                    EmitError::MalformedUnit("DAG Int switch missing int cases".into())
                })?;
                for c in int_cases {
                    let target_bb = node_bbs[&c.target];
                    let lo_fi = match c.lo {
                        LowerPoint::NegInf => min_dom,
                        LowerPoint::Finite(v) => v,
                    };
                    let hi_fi = match c.hi {
                        UpperPoint::PosInf => max_dom,
                        UpperPoint::Finite(v) => v,
                    };
                    if lo_fi == hi_fi {
                        if seen_points.insert(lo_fi.low) {
                            let cv = self.const_int_u128(int_ty, width, lo_fi.low);
                            point_cases.push((cv, target_bb));
                        }
                    } else {
                        let lo_opt = (lo_fi > min_dom).then_some(lo_fi.low);
                        let hi_opt = (hi_fi < max_dom).then_some(hi_fi.low);
                        range_cases.push((lo_opt, hi_opt, target_bb));
                    }
                }

                self.emit_int_points_and_ranges(
                    ctx,
                    place_val,
                    int_ty,
                    width,
                    signed,
                    &point_cases,
                    &range_cases,
                    def_bb,
                );
            }
            CompactSwitchView::Char { default, .. } => {
                let char_ty = self.lower_type(place_ty);
                let def_bb = resolve_default(default);
                let mut point_cases: Vec<(LlvmValId, LlvmBlockId)> = Vec::new();
                let mut range_cases: Vec<(Option<u128>, Option<u128>, LlvmBlockId)> = Vec::new();
                let mut seen_points = FxHashSet::default();

                let char_cases = kind.char_cases().ok_or_else(|| {
                    EmitError::MalformedUnit("DAG Char switch missing char cases".into())
                })?;
                for c in char_cases {
                    let target_bb = node_bbs[&c.target];
                    let lo_u = c.lo as u32;
                    let hi_u = c.hi as u32;
                    if lo_u == hi_u {
                        if seen_points.insert(lo_u) {
                            let cv = self.sink.const_int(char_ty, lo_u as u64, false);
                            point_cases.push((cv, target_bb));
                        }
                    } else {
                        range_cases.push((Some(lo_u as u128), Some(hi_u as u128), target_bb));
                    }
                }

                self.emit_int_points_and_ranges(
                    ctx,
                    place_val,
                    char_ty,
                    32,
                    false,
                    &point_cases,
                    &range_cases,
                    def_bb,
                );
            }
            CompactSwitchView::BitSlice {
                lo,
                hi,
                width,
                default,
                ..
            } => {
                let slice_val = self
                    .sink
                    .build_bit_extract(place_val, lo, hi - lo, "dag_bs");
                let slice_ty = self.sink.define_type(LlvmTypeDesc::Int(width));
                let def_bb = resolve_default(default);
                let max_u128 = if width >= 128 {
                    u128::MAX
                } else {
                    (1u128 << width) - 1
                };
                let bs_cases = kind.bit_slice_cases().ok_or_else(|| {
                    EmitError::MalformedUnit("DAG BitSlice switch missing cases".into())
                })?;
                let intervals: Vec<(u128, u128, LlvmBlockId)> = bs_cases
                    .map(|c| {
                        (
                            Self::decode_bit_words_u128(c.lo_words_u32),
                            Self::decode_bit_words_u128(c.hi_words_u32),
                            node_bbs[&c.target],
                        )
                    })
                    .collect();

                self.emit_coalesced_unsigned_intervals(
                    ctx, slice_val, slice_ty, width, max_u128, intervals, def_bb,
                );
            }
            CompactSwitchView::ListLen { default, .. } => {
                let key = (place_steps.to_vec(), view_call_kind::LIST_LEN, 0);
                let (len_val, len_ty_term) =
                    self.emit_dag_view_call(ctx, view_caches, &key, place_val)?;
                let (_, width) = self.dag_int_layout(len_ty_term).ok_or_else(|| {
                    EmitError::MalformedUnit("DAG ListLen on non-integer length".into())
                })?;
                let len_ll_ty = self.lower_type(len_ty_term);
                let cases = kind
                    .list_len_cases()
                    .ok_or_else(|| EmitError::MalformedUnit("malformed ListLen cases".into()))?;
                let def_bb = resolve_default(default);

                let mut point_cases: Vec<(LlvmValId, LlvmBlockId)> = Vec::new();
                let mut range_cases: Vec<(Option<u128>, Option<u128>, LlvmBlockId)> = Vec::new();
                for c in cases {
                    let target_bb = node_bbs[&c.target];
                    if c.max_inclusive == Some(c.min) {
                        let cv = self.const_int_u128(len_ll_ty, width, c.min as u128);
                        point_cases.push((cv, target_bb));
                    } else {
                        let lo_opt = if c.min == 0 {
                            None
                        } else {
                            Some(c.min as u128)
                        };
                        let hi_opt = c.max_inclusive.map(|m| m as u128);
                        range_cases.push((lo_opt, hi_opt, target_bb));
                    }
                }
                self.emit_int_points_and_ranges(
                    ctx,
                    len_val,
                    len_ll_ty,
                    width,
                    false,
                    &point_cases,
                    &range_cases,
                    def_bb,
                );
            }
            CompactSwitchView::Case {
                id,
                is_predicate,
                on_miss,
                on_hit,
            } => {
                let key = (place_steps.to_vec(), view_call_kind::CASE, id);
                let (res_val, res_ty) =
                    self.emit_dag_view_call(ctx, view_caches, &key, place_val)?;
                if is_predicate {
                    self.sink
                        .build_cond_br(res_val, node_bbs[&on_hit], node_bbs[&on_miss]);
                } else {
                    let TermData::Optional(inner_ty) = self.fcu.pool.view(res_ty) else {
                        return Err(EmitError::MalformedUnit(
                            "DAG Case switch on non-Optional".into(),
                        ));
                    };
                    let is_some = if self.fcu.has_option_case_impl(inner_ty) {
                        let inner_ll = self.lower_type(inner_ty);
                        self.emit_option_case_is_some(ctx, res_val, inner_ty, inner_ll)?
                    } else {
                        self.sink.build_extract_value(res_val, 0, "dag_case_tag")
                    };
                    self.sink
                        .build_cond_br(is_some, node_bbs[&on_hit], node_bbs[&on_miss]);
                }
            }
            CompactSwitchView::Unknown(_) => {
                return Err(EmitError::MalformedUnit(
                    "unexpected unsupported switch kind in validated DAG".into(),
                ));
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_int_points_and_ranges(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        val: LlvmValId,
        int_ty: LlvmTypeId,
        width: u32,
        signed: bool,
        point_cases: &[(LlvmValId, LlvmBlockId)],
        range_cases: &[(Option<u128>, Option<u128>, LlvmBlockId)],
        def_bb: LlvmBlockId,
    ) {
        let range_entry_bb = if range_cases.is_empty() {
            def_bb
        } else if !point_cases.is_empty() {
            let lbl = self.fresh_label("dag_rng");
            self.sink.append_block(ctx.func, &lbl)
        } else {
            ctx.current_bb
        };

        if !point_cases.is_empty() {
            self.sink.build_switch(val, range_entry_bb, point_cases);
            if range_cases.is_empty() {
                return;
            }
            self.sink.position_at_end(range_entry_bb);
            ctx.current_bb = range_entry_bb;
        }

        let ge_pred = if signed {
            LlvmCmpPred::Sge
        } else {
            LlvmCmpPred::Uge
        };
        let le_pred = if signed {
            LlvmCmpPred::Sle
        } else {
            LlvmCmpPred::Ule
        };

        for (ri, &(lo_opt, hi_opt, target_bb)) in range_cases.iter().enumerate() {
            let next_bb = if ri + 1 < range_cases.len() {
                let lbl = self.fresh_label("dag_rng");
                self.sink.append_block(ctx.func, &lbl)
            } else {
                def_bb
            };
            match (lo_opt, hi_opt) {
                (None, None) => {
                    self.sink.build_br(target_bb);
                    return;
                }
                (Some(lo), None) => {
                    let lo_v = self.const_int_u128(int_ty, width, lo);
                    let cmp = self.sink.build_icmp(ge_pred, val, lo_v, "dag_ge");
                    self.sink.build_cond_br(cmp, target_bb, next_bb);
                }
                (None, Some(hi)) => {
                    let hi_v = self.const_int_u128(int_ty, width, hi);
                    let cmp = self.sink.build_icmp(le_pred, val, hi_v, "dag_le");
                    self.sink.build_cond_br(cmp, target_bb, next_bb);
                }
                (Some(lo), Some(hi)) => {
                    let lo_v = self.const_int_u128(int_ty, width, lo);
                    let hi_v = self.const_int_u128(int_ty, width, hi);
                    let ge = self.sink.build_icmp(ge_pred, val, lo_v, "dag_ge");
                    let le = self.sink.build_icmp(le_pred, val, hi_v, "dag_le");
                    let both = self.sink.build_and(ge, le, "dag_in");
                    self.sink.build_cond_br(both, target_bb, next_bb);
                }
            }
            if ri + 1 < range_cases.len() {
                self.sink.position_at_end(next_bb);
                ctx.current_bb = next_bb;
            }
        }
    }

    // ── Pattern-Enum & Coalesced Unsigned Bit-Interval Lowering ──────────────

    fn dag_fixed_pattern_enum(&self, decl: DeclId) -> Option<fcu::PatternEnumLayout> {
        let pe = self.fcu.pattern_enums.read().get(&decl)?.clone();
        if !pe.is_dst && pe.bit_width > 0 && pe.bit_width <= 128 && !pe.variants.is_empty() {
            Some(pe)
        } else {
            None
        }
    }

    fn is_unsupported_pattern_enum(&self, decl: DeclId) -> bool {
        self.fcu.pattern_enums.read().get(&decl).is_some_and(|pe| {
            pe.is_dst || pe.bit_width == 0 || pe.bit_width > 128 || pe.variants.is_empty()
        })
    }

    fn bitvec_slice_binding_compatible(&self, place_ty: TermId, local_ty: TermId) -> bool {
        let TermData::Primitive(Primitive::BitVec(w)) = self.fcu.pool.view(place_ty) else {
            return false;
        };
        if w == 0 || w > 128 {
            return false;
        }
        match self.fcu.pool.view(local_ty) {
            TermData::Primitive(Primitive::BitVec(w2)) => w2 == w,
            TermData::Primitive(Primitive::Bool) => w == 1,
            _ => self.dag_int_layout(local_ty).is_some_and(|(_, iw)| iw == w),
        }
    }

    fn emit_dag_pattern_enum_field(
        &mut self,
        raw_val: LlvmValId,
        fspec: &fcu::PatternEnumFieldSpec,
    ) -> LlvmValId {
        let raw = self.sink.build_bit_extract(
            raw_val,
            fspec.bit_start,
            fspec.bit_width.max(1),
            "dag_pe_f",
        );
        let f_phys = lower_term_to_physical_type(self.fcu, fspec.ty);
        if matches!(f_phys, PhysicalLlvmType::Int(_)) {
            raw
        } else {
            let ft_llvm = self.lower_type(fspec.ty);
            self.sink
                .build_conv(UnaryConvOp::BitConvert, raw, ft_llvm, "dag_pe_fv")
        }
    }

    fn emit_dag_pattern_enum_switch(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        pe: &fcu::PatternEnumLayout,
        raw_val: LlvmValId,
        cases: &[(u32, LlvmBlockId)],
        def_bb: LlvmBlockId,
    ) {
        let width = pe.bit_width;
        let int_ty = self.sink.define_type(LlvmTypeDesc::Int(width));
        let width_mask = if width >= 128 {
            u128::MAX
        } else {
            (1u128 << width) - 1
        };

        let mut direct_intervals: Vec<(u128, u128, LlvmBlockId)> = Vec::new();
        let mut masked_groups: std::collections::BTreeMap<u128, Vec<(u128, u128, LlvmBlockId)>> =
            std::collections::BTreeMap::new();

        for &(vidx, target_bb) in cases {
            let vspec = &pe.variants[vidx as usize];
            if !vspec.ranges.is_empty() {
                for &(rlo, rhi) in &vspec.ranges {
                    direct_intervals.push((rlo & width_mask, rhi & width_mask, target_bb));
                }
                continue;
            }
            let mask = vspec.fixed_mask & width_mask;
            let val = vspec.fixed_value & mask;
            let free = (!mask) & width_mask;
            if free == 0 {
                direct_intervals.push((val, val, target_bb));
            } else if free == u128::MAX || (free & free.wrapping_add(1)) == 0 {
                // Free bits form a contiguous LSB suffix `[0..k)`: exact unsigned range!
                direct_intervals.push((val, val | free, target_bb));
            } else {
                masked_groups
                    .entry(mask)
                    .or_default()
                    .push((val, val, target_bb));
            }
        }

        let masked_list: Vec<(u128, Vec<(u128, u128, LlvmBlockId)>)> =
            masked_groups.into_iter().collect();

        if direct_intervals.is_empty() && masked_list.is_empty() {
            self.sink.build_br(def_bb);
            return;
        }

        let next_after_direct = if masked_list.is_empty() {
            def_bb
        } else if !direct_intervals.is_empty() {
            let lbl = self.fresh_label("dag_pe_mg");
            self.sink.append_block(ctx.func, &lbl)
        } else {
            ctx.current_bb
        };

        if !direct_intervals.is_empty() {
            self.emit_coalesced_unsigned_intervals(
                ctx,
                raw_val,
                int_ty,
                width,
                width_mask,
                direct_intervals,
                next_after_direct,
            );
            if masked_list.is_empty() {
                return;
            }
            self.sink.position_at_end(next_after_direct);
            ctx.current_bb = next_after_direct;
        }

        for (gi, (mask, group_intervals)) in masked_list.iter().enumerate() {
            let fallthrough_bb = if gi + 1 < masked_list.len() {
                let lbl = self.fresh_label("dag_pe_mg");
                self.sink.append_block(ctx.func, &lbl)
            } else {
                def_bb
            };
            let mask_c = self.const_int_u128(int_ty, width, *mask);
            let masked_val = self.sink.build_and(raw_val, mask_c, "dag_pe_m");
            self.emit_coalesced_unsigned_intervals(
                ctx,
                masked_val,
                int_ty,
                width,
                width_mask,
                group_intervals.clone(),
                fallthrough_bb,
            );
            if gi + 1 < masked_list.len() {
                self.sink.position_at_end(fallthrough_bb);
                ctx.current_bb = fallthrough_bb;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_coalesced_unsigned_intervals(
        &mut self,
        ctx: &mut FnEmitCtx<'_>,
        val: LlvmValId,
        int_ty: LlvmTypeId,
        width: u32,
        width_mask: u128,
        mut intervals: Vec<(u128, u128, LlvmBlockId)>,
        def_bb: LlvmBlockId,
    ) {
        intervals.sort_unstable_by_key(|&(lo, hi, _)| (lo, hi));
        let mut merged: Vec<(u128, u128, LlvmBlockId)> = Vec::with_capacity(intervals.len());
        for (lo, hi, bb) in intervals {
            if let Some(last) = merged.last_mut()
                && last.2 == bb
                && last.1 < width_mask
                && last.1 + 1 == lo
            {
                last.1 = hi;
            } else {
                merged.push((lo, hi, bb));
            }
        }

        let mut point_cases: Vec<(LlvmValId, LlvmBlockId)> = Vec::new();
        let mut range_cases: Vec<(Option<u128>, Option<u128>, LlvmBlockId)> = Vec::new();
        let mut seen_points = FxHashSet::default();
        for (lo, hi, bb) in merged {
            if lo == hi {
                if seen_points.insert(lo) {
                    let cv = self.const_int_u128(int_ty, width, lo);
                    point_cases.push((cv, bb));
                }
            } else {
                let lo_opt = (lo > 0).then_some(lo);
                let hi_opt = (hi < width_mask).then_some(hi);
                range_cases.push((lo_opt, hi_opt, bb));
            }
        }

        self.emit_int_points_and_ranges(
            ctx,
            val,
            int_ty,
            width,
            false,
            &point_cases,
            &range_cases,
            def_bb,
        );
    }

    // ── Metadata Resolution Helpers ──────────────────────────────────────────

    fn dag_int_layout(&self, ty: TermId) -> Option<(bool, u32)> {
        let TermData::Primitive(p) = self.fcu.pool.view(ty) else {
            return None;
        };
        match p {
            Primitive::I8 => Some((true, 8)),
            Primitive::I16 => Some((true, 16)),
            Primitive::I32 => Some((true, 32)),
            Primitive::I64 => Some((true, 64)),
            Primitive::I128 => Some((true, 128)),
            Primitive::U8 => Some((false, 8)),
            Primitive::U16 => Some((false, 16)),
            Primitive::U32 => Some((false, 32)),
            Primitive::U64 => Some((false, 64)),
            Primitive::U128 => Some((false, 128)),
            Primitive::Isize => Some((true, self.fcu.target_pointer_bits)),
            Primitive::Usize => Some((false, self.fcu.target_pointer_bits)),
            Primitive::SizedInt { signed, width } if (1..=128).contains(&width) => {
                Some((signed, width as u32))
            }
            _ => None,
        }
    }

    fn int_domain_bounds(signed: bool, width: u32) -> (FiniteInt, FiniteInt) {
        let bits = width as u8;
        if signed {
            (FiniteInt::min_signed(bits), FiniteInt::max_signed(bits))
        } else {
            (FiniteInt::ZERO, FiniteInt::max_unsigned(bits))
        }
    }

    fn int_bounds_fit(signed: bool, width: u32, lo: LowerPoint, hi: UpperPoint) -> bool {
        let (min_dom, max_dom) = Self::int_domain_bounds(signed, width);
        let lo_ok = match lo {
            LowerPoint::NegInf => true,
            LowerPoint::Finite(v) => v >= min_dom && v <= max_dom,
        };
        let hi_ok = match hi {
            UpperPoint::PosInf => true,
            UpperPoint::Finite(v) => v >= min_dom && v <= max_dom,
        };
        lo_ok && hi_ok
    }

    fn decode_bit_words_u128(words: &[u32]) -> u128 {
        let mut acc = 0u128;
        for (i, &w) in words.iter().take(4).enumerate() {
            acc |= (w as u128) << (i * 32);
        }
        acc
    }

    fn resolve_error_tag_sym(&self, sym: fcu::SymId, canon_errs: &[TermId]) -> Option<TermId> {
        let s = self.fcu.pool.sym_str(sym);
        let raw = s.strip_prefix('E')?.parse::<u32>().ok()?;
        let t = TermId(raw);
        canon_errs.contains(&t).then_some(t)
    }

    fn resolve_enum_variant_tag(&self, decl: DeclId, tag: CompactVariantTag) -> Option<u32> {
        let hdr = self.fcu.decls.nominals.get(decl.0)?;
        let words = self.fcu.pool.extra_slice(hdr.variants);
        if words.is_empty() {
            return None;
        }
        let count = words[0] as usize;
        match tag {
            CompactVariantTag::Discrete(code) => {
                let idx = u32::try_from(code).ok()?;
                ((idx as usize) < count).then_some(idx)
            }
            CompactVariantTag::Named(target_sym) => {
                let target_str = self.fcu.pool.sym_str(target_sym);
                let stripped = self.fcu.decls.meta(decl).and_then(|m| {
                    let ename = self.fcu.pool.sym_str(m.name);
                    target_str
                        .strip_prefix(ename)
                        .and_then(|r| r.strip_prefix('.'))
                });
                let mut cursor = 1usize;
                for vi in 0..count {
                    if cursor + 3 > words.len() {
                        break;
                    }
                    let name_sym = fcu::SymId(words[cursor]);
                    let field_count = words[cursor + 2] as usize;
                    if name_sym == target_sym
                        || stripped.is_some_and(|s| self.fcu.pool.sym_str(name_sym) == s)
                    {
                        return Some(vi as u32);
                    }
                    cursor += 3 + field_count * 2;
                }
                None
            }
        }
    }

    fn resolve_record_field(&self, ty: TermId, field_sym: fcu::SymId) -> Option<(u32, TermId)> {
        match self.fcu.pool.view(ty) {
            TermData::Nominal { decl, args } => {
                let hdr = self.fcu.decls.nominals.get(decl.0)?;
                if hdr.kind != DeclKind::Struct || hdr.packed_mode == 2 {
                    return None;
                }
                let words = self.fcu.pool.extra_slice(hdr.fields);
                let arg_vec: Vec<TermId> = args.into_iter().collect();
                for (fi, chunk) in words.chunks_exact(2).enumerate() {
                    if fcu::SymId(chunk[0]) == field_sym {
                        let fty = resolve_bound_term(self.fcu, TermId(chunk[1]), &arg_vec);
                        return Some((fi as u32, fty));
                    }
                }
                None
            }
            TermData::Record(fs) => {
                for (fi, (sym, fty)) in fs.into_iter().enumerate() {
                    if sym == field_sym {
                        return Some((fi as u32, fty));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn resolve_enum_variant_record_field(
        &self,
        decl: DeclId,
        variant_idx: u32,
        args: &[TermId],
        field_sym: fcu::SymId,
    ) -> Option<(u32, TermId)> {
        let hdr = self.fcu.decls.nominals.get(decl.0)?;
        let words = self.fcu.pool.extra_slice(hdr.variants);
        if words.is_empty() {
            return None;
        }
        let count = words[0] as usize;
        let mut cursor = 1usize;
        for vi in 0..count {
            if cursor + 3 > words.len() {
                break;
            }
            let field_count = words[cursor + 2] as usize;
            cursor += 3;
            if vi as u32 == variant_idx {
                for fi in 0..field_count {
                    if cursor + 2 > words.len() {
                        break;
                    }
                    if fcu::SymId(words[cursor]) == field_sym {
                        let fty = resolve_bound_term(self.fcu, TermId(words[cursor + 1]), args);
                        return Some((fi as u32, fty));
                    }
                    cursor += 2;
                }
                return None;
            }
            cursor += field_count * 2;
        }
        None
    }
}
