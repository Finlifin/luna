//! Sub-Verifier 3 — Scalar Flow & Check-Elision (`flow_elisions` bitset), Text Region
//! Provenance (O(1) gated), Bounded Stack Frame Certification (`stack_bytes` / `StackBoundKind`),
//! and LLVM Behavior / `VerifyFlags` Assembly (`04-downstream-no-package.md` §2.2–2.3).

use body_ir::{
    BodyFlags, BodyIrRef, ExprId, ExprView, FieldOwner, IntegerOp, LocalIdx, PredicateKind,
    PredicateRole,
};
use fcu::{
    AnalUnit, ContractBoundary, DeclId, DeclSigData, DiagId, FileId, MemoryEffect, OptDeclId,
    PerThread, PurityTier, SafetyLevel, Severity, SourceSpan, StackBoundKind, SymId, TermId,
    VerifyFlags,
};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{Primitive, TermData};

use crate::affine_cleanup::AffineCleanupOutput;
use crate::codec::{
    FlowElisionBitset, SummaryDraft, TextRegionEntry, TextRegionKind, diag_code, join_purity_tier,
};
use crate::memory_effects::MemoryEffectOutput;
use crate::provider::{
    CalleeOracle, VerifyBodyProvider, extract_direct_callee_decl, extract_result_rows,
    inspect_fn_signature, is_nominal_volatile_ty, stack_slot_bytes, type_contains_str,
    type_contains_volatile,
};

/// Issue a root-stack cleanup plan only when the function receives its
/// caller's execution context and every destructor is a whole-value,
/// environment-free scope cleanup. All other paths keep their original
/// local destructor costs, including overwrites and partial drops.
fn plan_root_cleanup(
    fcu: &fcu::Fcu,
    body: BodyIrRef<'_>,
    effect_row: TermId,
    affine: &mut AffineCleanupOutput,
    mem: &MemoryEffectOutput,
) {
    use crate::codec::{CallsiteBehaviorFlags, CleanupAction};
    if affine.has_implicit_drop || affine.drop_glue_roots.is_empty() || !mem.has_non_direct_effect {
        return;
    }
    let Some(layout) = fcu.continuation_stack_layout() else {
        return;
    };
    let TermData::Computation { effects, .. } = fcu.pool.view(effect_row) else {
        return;
    };
    if !effects.iter().any(|op| {
        mem.callsite_behaviors.iter().any(|site| {
            site.flags
                .contains(CallsiteBehaviorFlags::NON_DIRECT_EFFECT)
                && site.target_id == op.decl.0
        })
    }) {
        return;
    }
    let mut planned = FxHashSet::default();
    for site in &affine.cleanup_sites {
        match site.action {
            CleanupAction::RestoreStackPool => continue,
            CleanupAction::ScopeExitDrop => {
                let Some(meta) = body.locals.get(site.local.index()) else {
                    return;
                };
                if !meta.ty.env.is_empty()
                    || meta.ty.core != site.drop_ty
                    || !matches!(fcu.pool.view(site.drop_ty), TermData::Nominal { args, .. } if args.is_empty())
                {
                    return;
                }
                planned.insert(site.drop_ty);
            }
            _ => return,
        }
    }
    if !affine.drop_glue_roots.iter().all(|ty| planned.contains(ty)) {
        return;
    }
    // exec_ctx, glue, and slot travel together. Keep a call frame for
    // the synchronous runtime bridge in addition to the switch image.
    let Some(bridge) =
        layout.suspension_bytes(3 * 8 + fcu::ContinuationStackLayout::CALL_BRIDGE_BYTES)
    else {
        return;
    };
    for site in &mut affine.cleanup_sites {
        if site.action == CleanupAction::ScopeExitDrop {
            site.action = CleanupAction::DropOnRoot;
        }
    }
    affine.drop_stack_bound = StackBoundKind::UpperBounded;
    affine.drop_max_stack_bytes = bridge;
}

/// Pre-isel estimate. Keep arithmetic checked all the way to the summary:
/// an unknown layout, large slot or unresolved call cannot certify a stack.
fn stack_estimate(
    pt: &mut PerThread<'_>,
    provider: &dyn VerifyBodyProvider,
    body: BodyIrRef<'_>,
    affine: &AffineCleanupOutput,
    mem: &MemoryEffectOutput,
) -> Option<(u32, StackBoundKind)> {
    let mut kind =
        crate::codec::join_stack_bound_kind(mem.callee_stack_bound, affine.drop_stack_bound);
    if kind == StackBoundKind::Unbounded {
        return None;
    }
    let locals = stack_slot_bytes(pt, provider, body.locals.iter().map(|slot| slot.ty.core))?;
    let mut frame = locals;
    if mem.has_non_direct_effect || affine.has_drop_across_unwind_point {
        // One intrusive node (32 bytes) and its compact frame header (16)
        // per linked frame. A separate margin covers frame setup and spills.
        let cleanup = if affine.has_drop_across_unwind_point {
            48
        } else {
            0
        };
        frame = locals
            .checked_add(cleanup)?
            .checked_add(64)?
            .checked_next_multiple_of(fcu::ContinuationStackLayout::ALIGNMENT)?;
        kind = StackBoundKind::UpperBounded;
    }
    // Calls and sequential local destructors share scratch space. Nested
    // cleanup is accounted for by each destructor's own summary.
    let extra = mem.callee_max_stack_bytes.max(affine.drop_max_stack_bytes);
    let runtime = frame.checked_add(extra)?;
    let initial = if mem.has_non_direct_effect {
        pt.fcu.continuation_stack_layout()?.initial_image_bytes
    } else {
        0
    };
    Some((initial.max(runtime), kind))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScalarVal {
    Bool(bool),
    Int(i64),
    Uint(u64),
    NonZero,
    Unknown,
}

#[derive(Clone, Debug, Default)]
struct FactEnv {
    consts: FxHashMap<LocalIdx, ScalarVal>,
    non_zero: FxHashSet<LocalIdx>,
}

impl FactEnv {
    fn set_val(&mut self, local: LocalIdx, val: ScalarVal) {
        match val {
            ScalarVal::Int(v) if v != 0 => {
                self.consts.insert(local, val);
                self.non_zero.insert(local);
            }
            ScalarVal::Uint(v) if v != 0 => {
                self.consts.insert(local, val);
                self.non_zero.insert(local);
            }
            ScalarVal::NonZero => {
                self.consts.remove(&local);
                self.non_zero.insert(local);
            }
            ScalarVal::Unknown => {
                self.consts.remove(&local);
                self.non_zero.remove(&local);
            }
            other => {
                self.consts.insert(local, other);
                self.non_zero.remove(&local);
            }
        }
    }

    fn intersect_with(&mut self, other: &Self) {
        self.consts
            .retain(|k, v| other.consts.get(k).is_some_and(|ov| ov == v));
        self.non_zero.retain(|k| other.non_zero.contains(k));
    }
}

/// Monotone lattice of `str` text provenance origins (`LocalBuffer` > `Param` > `OwnedHeap` > `Constant`).
///
/// Joining two branches or aggregate fields preserves EVERY possible provenance origin so an
/// escaping `LocalBuffer` in a later branch or field is never masked by an earlier `Constant`
/// or `Param` origin (`SND-05-02`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TextOriginSet {
    local_buffer: Option<LocalIdx>,
    params: Vec<u32>,
    has_owned_heap: bool,
    has_constant: bool,
}

impl TextOriginSet {
    fn constant() -> Self {
        Self {
            has_constant: true,
            ..Self::default()
        }
    }

    fn param(slot: u32) -> Self {
        Self {
            params: vec![slot],
            ..Self::default()
        }
    }

    fn local_buffer(local: LocalIdx) -> Self {
        Self {
            local_buffer: Some(local),
            ..Self::default()
        }
    }

    fn owned_heap() -> Self {
        Self {
            has_owned_heap: true,
            ..Self::default()
        }
    }

    fn is_empty(&self) -> bool {
        self.local_buffer.is_none()
            && self.params.is_empty()
            && !self.has_owned_heap
            && !self.has_constant
    }

    fn clear(&mut self) {
        self.local_buffer = None;
        self.params.clear();
        self.has_owned_heap = false;
        self.has_constant = false;
    }

    fn join(&mut self, other: &Self) {
        self.local_buffer = match (self.local_buffer, other.local_buffer) {
            (Some(a), Some(b)) => Some(LocalIdx(a.0.min(b.0))),
            (a, b) => a.or(b),
        };
        for &p in &other.params {
            if let Err(pos) = self.params.binary_search(&p) {
                self.params.insert(pos, p);
            }
        }
        self.has_owned_heap |= other.has_owned_heap;
        self.has_constant |= other.has_constant;
    }
}

fn join_text_origin_slots(dst: &mut [TextOriginSet], src: &[TextOriginSet]) {
    for (d, s) in dst.iter_mut().zip(src.iter()) {
        d.join(s);
    }
}

struct FlowBehaviorChecker<'a, 'fcu> {
    pt: &'a mut PerThread<'fcu>,
    unit: AnalUnit,
    file: FileId,
    safety_level: SafetyLevel,
    body: BodyIrRef<'a>,
    oracle: &'a dyn CalleeOracle,
    flow_elisions: FlowElisionBitset,
    has_unbounded_loop: bool,
    has_self_recursion: bool,
    has_volatile_access: bool,
    saw_unsafe_scope: bool,
    clears_no_trap: bool,
    has_unproven_assume: Option<ExprId>,
    first_error: Option<DiagId>,
    text_active: bool,
    text_origins: Vec<TextOriginSet>,
    text_regions: Vec<TextRegionEntry>,
}

impl<'a, 'fcu> FlowBehaviorChecker<'a, 'fcu> {
    fn emit_error_with_notes(
        &mut self,
        expr: ExprId,
        code: u32,
        msg: impl Into<String>,
        notes: Vec<fcu::DiagNote>,
    ) -> DiagId {
        let span = if expr.is_some() && expr.index() < self.body.spans.len() {
            let r = self.body.span(expr);
            SourceSpan::new(r.start, r.end)
        } else {
            SourceSpan::new(
                self.body.header.body_span.start,
                self.body.header.body_span.end,
            )
        };
        let id = if self.oracle.suppress_diagnostics() {
            DiagId(u32::MAX - 1)
        } else {
            self.pt.fcu.diags.emit_with_notes(
                self.unit,
                self.file,
                span,
                Severity::Error,
                Some(code),
                msg,
                notes,
            )
        };
        if self.first_error.is_none() {
            self.first_error = Some(id);
        }
        id
    }

    fn emit_error(&mut self, expr: ExprId, code: u32, msg: impl Into<String>) -> DiagId {
        self.emit_error_with_notes(expr, code, msg, Vec::new())
    }

    fn nominal_decl_of_ty(&self, mut ty: TermId) -> Option<DeclId> {
        for _ in 0..8 {
            match self.pt.fcu.pool.view(ty) {
                TermData::Pointer(inner) | TermData::Lift(inner) => ty = inner,
                TermData::Nominal { decl, .. } => return Some(decl),
                _ => return None,
            }
        }
        None
    }

    fn type_is_volatile_whole(&self, mut ty: TermId) -> bool {
        for _ in 0..8 {
            match self.pt.fcu.pool.view(ty) {
                TermData::Pointer(inner) | TermData::Lift(inner) => ty = inner,
                _ => return type_contains_volatile(self.pt.fcu, ty, 0),
            }
        }
        false
    }

    fn check_volatile_whole_expr(&mut self, expr: ExprId) {
        if expr.is_some()
            && expr.index() < self.body.node_count()
            && self.type_is_volatile_whole(self.body.ty(expr).core)
        {
            self.has_volatile_access = true;
        }
    }

    fn check_volatile_field_access(
        &mut self,
        container_expr: ExprId,
        declaration: OptDeclId,
        index: u32,
        result_expr: ExprId,
    ) {
        let decl = declaration.get().or_else(|| {
            (container_expr.is_some() && container_expr.index() < self.body.node_count())
                .then(|| self.nominal_decl_of_ty(self.body.ty(container_expr).core))
                .flatten()
        });
        if let Some(d) = decl
            && self
                .pt
                .fcu
                .decls
                .is_field_volatile(&self.pt.fcu.pool, d, index)
        {
            self.has_volatile_access = true;
        }
        self.check_volatile_whole_expr(result_expr);
    }

    fn check_volatile_named_field_access(
        &mut self,
        container_expr: ExprId,
        name: SymId,
        result_expr: ExprId,
    ) {
        if container_expr.is_some() && container_expr.index() < self.body.node_count() {
            if let Some(decl) = self.nominal_decl_of_ty(self.body.ty(container_expr).core) {
                if self.pt.fcu.decls.is_nominal_volatile(decl) {
                    self.has_volatile_access = true;
                } else if let Some(hdr) = self.pt.fcu.decls.nominals.get(decl.0) {
                    let words = self.pt.fcu.pool.extra_slice(hdr.fields);
                    for (idx, chunk) in words.chunks_exact(2).enumerate() {
                        if SymId(chunk[0]) == name
                            && self.pt.fcu.decls.is_field_volatile(
                                &self.pt.fcu.pool,
                                decl,
                                idx as u32,
                            )
                        {
                            self.has_volatile_access = true;
                            break;
                        }
                    }
                }
            }
        }
        self.check_volatile_whole_expr(result_expr);
    }

    fn check_volatile_ptr_expr(&mut self, ptr_expr: ExprId) {
        if ptr_expr.is_none() || ptr_expr.index() >= self.body.node_count() {
            return;
        }
        // Loading/storing through `ptr_expr` accesses its entire pointee value, so any
        // struct/tuple/field-level volatile inside the pointee makes the access volatile.
        if let TermData::Pointer(pointee) = self.pt.fcu.pool.view(self.body.ty(ptr_expr).core)
            && type_contains_volatile(self.pt.fcu, pointee, 0)
        {
            self.has_volatile_access = true;
            return;
        }
        let mut cur = ptr_expr;
        let mut projected_field = false;
        for _ in 0..16 {
            if cur.is_none() || cur.index() >= self.body.node_count() {
                break;
            }
            match self.body.expr_view(cur) {
                ExprView::StaticAddress(decl) => {
                    if self.pt.fcu.decls.is_static_volatile(decl)
                        || (!projected_field
                            && self
                                .pt
                                .fcu
                                .decls
                                .statics
                                .get(decl.0)
                                .is_some_and(|st| type_contains_volatile(self.pt.fcu, st.ty, 0)))
                        || (projected_field
                            && self
                                .pt
                                .fcu
                                .decls
                                .statics
                                .get(decl.0)
                                .is_some_and(|st| is_nominal_volatile_ty(self.pt.fcu, st.ty)))
                    {
                        self.has_volatile_access = true;
                    }
                    break;
                }
                ExprView::PtrField {
                    pointer,
                    declaration,
                    index,
                } => {
                    let decl = declaration.get().or_else(|| {
                        (pointer.is_some() && pointer.index() < self.body.node_count())
                            .then(|| self.nominal_decl_of_ty(self.body.ty(pointer).core))
                            .flatten()
                    });
                    if let Some(d) = decl
                        && self
                            .pt
                            .fcu
                            .decls
                            .is_field_volatile(&self.pt.fcu.pool, d, index)
                    {
                        self.has_volatile_access = true;
                        break;
                    }
                    projected_field = true;
                    cur = pointer;
                }
                ExprView::PtrAnonField { pointer, .. } => {
                    projected_field = true;
                    cur = pointer;
                }
                ExprView::AddressOf(inner) => {
                    if inner.is_some() && inner.index() < self.body.node_count() {
                        let inner_ty = self.body.ty(inner).core;
                        let inner_vol = if projected_field {
                            is_nominal_volatile_ty(self.pt.fcu, inner_ty)
                        } else {
                            type_contains_volatile(self.pt.fcu, inner_ty, 0)
                        };
                        if inner_vol {
                            self.has_volatile_access = true;
                        } else if let ExprView::Field {
                            value,
                            declaration,
                            index,
                        } = self.body.expr_view(inner)
                        {
                            self.check_volatile_field_access(value, declaration, index, inner);
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
    }

    fn check_volatile_place(&mut self, place: &body_ir::PlaceView<'_>, value_expr: ExprId) {
        let mut has_fields = false;
        for pf in place.fields() {
            has_fields = true;
            if let FieldOwner::Nominal(decl) = pf.owner
                && self
                    .pt
                    .fcu
                    .decls
                    .is_field_volatile(&self.pt.fcu.pool, decl, pf.index)
            {
                self.has_volatile_access = true;
            }
        }
        if let Some(slot) = self.body.locals.get(place.root.index()) {
            if !has_fields {
                if self.type_is_volatile_whole(slot.ty.core) {
                    self.has_volatile_access = true;
                }
            } else if is_nominal_volatile_ty(self.pt.fcu, slot.ty.core) {
                self.has_volatile_access = true;
            }
        }
        self.check_volatile_whole_expr(value_expr);
    }

    fn tail_return_expr(&self, mut expr: ExprId) -> ExprId {
        for _ in 0..12 {
            if expr.is_none() || expr.index() >= self.body.node_count() {
                break;
            }
            match self.body.expr_view(expr) {
                ExprView::Block { result, .. } | ExprView::CallPrep { result, .. }
                    if result.is_some() =>
                {
                    expr = result;
                }
                ExprView::OptionalPresent(inner) | ExprView::ErrorConvert { value: inner, .. }
                    if inner.is_some() =>
                {
                    expr = inner;
                }
                _ => break,
            }
        }
        expr
    }

    fn eval_scalar(&self, env: &FactEnv, expr: ExprId) -> ScalarVal {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return ScalarVal::Unknown;
        }
        match self.body.expr_view(expr) {
            ExprView::LitBool(b) => ScalarVal::Bool(b),
            ExprView::LitI64(v) => ScalarVal::Int(v),
            ExprView::LitU64(v) => ScalarVal::Uint(v),
            ExprView::Local(l) => {
                if let Some(&v) = env.consts.get(&l) {
                    v
                } else if env.non_zero.contains(&l) {
                    ScalarVal::NonZero
                } else {
                    ScalarVal::Unknown
                }
            }
            ExprView::Not(inner) => match self.eval_scalar(env, inner) {
                ScalarVal::Bool(b) => ScalarVal::Bool(!b),
                _ => ScalarVal::Unknown,
            },
            ExprView::And(l, r) => match (self.eval_scalar(env, l), self.eval_scalar(env, r)) {
                (ScalarVal::Bool(false), _) | (_, ScalarVal::Bool(false)) => ScalarVal::Bool(false),
                (ScalarVal::Bool(true), ScalarVal::Bool(true)) => ScalarVal::Bool(true),
                _ => ScalarVal::Unknown,
            },
            ExprView::Or(l, r) => match (self.eval_scalar(env, l), self.eval_scalar(env, r)) {
                (ScalarVal::Bool(true), _) | (_, ScalarVal::Bool(true)) => ScalarVal::Bool(true),
                (ScalarVal::Bool(false), ScalarVal::Bool(false)) => ScalarVal::Bool(false),
                _ => ScalarVal::Unknown,
            },
            ExprView::IntNeg(inner) => match self.eval_scalar(env, inner) {
                ScalarVal::Int(v) => v.checked_neg().map_or(ScalarVal::Unknown, ScalarVal::Int),
                _ => ScalarVal::Unknown,
            },
            ExprView::IntBinary { op, left, right } => {
                let lv = self.eval_scalar(env, left);
                let rv = self.eval_scalar(env, right);
                match (op, lv, rv) {
                    (IntegerOp::Add, ScalarVal::Int(a), ScalarVal::Int(b)) => {
                        a.checked_add(b).map_or(ScalarVal::Unknown, ScalarVal::Int)
                    }
                    (IntegerOp::Subtract, ScalarVal::Int(a), ScalarVal::Int(b)) => {
                        a.checked_sub(b).map_or(ScalarVal::Unknown, ScalarVal::Int)
                    }
                    (IntegerOp::Multiply, ScalarVal::Int(a), ScalarVal::Int(b)) => {
                        a.checked_mul(b).map_or(ScalarVal::Unknown, ScalarVal::Int)
                    }
                    (IntegerOp::DivideTrunc, ScalarVal::Int(a), ScalarVal::Int(b)) if b != 0 => {
                        a.checked_div(b).map_or(ScalarVal::Unknown, ScalarVal::Int)
                    }
                    (IntegerOp::RemainderTrunc, ScalarVal::Int(a), ScalarVal::Int(b)) if b != 0 => {
                        a.checked_rem(b).map_or(ScalarVal::Unknown, ScalarVal::Int)
                    }
                    (IntegerOp::Equal, ScalarVal::Int(a), ScalarVal::Int(b)) => {
                        ScalarVal::Bool(a == b)
                    }
                    (IntegerOp::NotEqual, ScalarVal::Int(a), ScalarVal::Int(b)) => {
                        ScalarVal::Bool(a != b)
                    }
                    (IntegerOp::NotEqual, ScalarVal::NonZero, ScalarVal::Int(0))
                    | (IntegerOp::NotEqual, ScalarVal::Int(0), ScalarVal::NonZero)
                    | (IntegerOp::NotEqual, ScalarVal::NonZero, ScalarVal::Uint(0))
                    | (IntegerOp::NotEqual, ScalarVal::Uint(0), ScalarVal::NonZero) => {
                        ScalarVal::Bool(true)
                    }
                    (IntegerOp::Less, ScalarVal::Int(a), ScalarVal::Int(b)) => {
                        ScalarVal::Bool(a < b)
                    }
                    (IntegerOp::LessEqual, ScalarVal::Int(a), ScalarVal::Int(b)) => {
                        ScalarVal::Bool(a <= b)
                    }
                    (IntegerOp::Greater, ScalarVal::Int(a), ScalarVal::Int(b)) => {
                        ScalarVal::Bool(a > b)
                    }
                    (IntegerOp::GreaterEqual, ScalarVal::Int(a), ScalarVal::Int(b)) => {
                        ScalarVal::Bool(a >= b)
                    }
                    (IntegerOp::Equal, _, _) if left == right => ScalarVal::Bool(true),
                    _ => ScalarVal::Unknown,
                }
            }
            ExprView::ScalarEq(l, r) => {
                if l == r {
                    ScalarVal::Bool(true)
                } else {
                    match (self.eval_scalar(env, l), self.eval_scalar(env, r)) {
                        (ScalarVal::Int(a), ScalarVal::Int(b)) => ScalarVal::Bool(a == b),
                        (ScalarVal::Uint(a), ScalarVal::Uint(b)) => ScalarVal::Bool(a == b),
                        (ScalarVal::Bool(a), ScalarVal::Bool(b)) => ScalarVal::Bool(a == b),
                        _ => ScalarVal::Unknown,
                    }
                }
            }
            ExprView::ScalarLt(l, r) => {
                match (self.eval_scalar(env, l), self.eval_scalar(env, r)) {
                    (ScalarVal::Int(a), ScalarVal::Int(b)) => ScalarVal::Bool(a < b),
                    (ScalarVal::Uint(a), ScalarVal::Uint(b)) => ScalarVal::Bool(a < b),
                    _ => ScalarVal::Unknown,
                }
            }
            ExprView::ScalarLe(l, r) => {
                match (self.eval_scalar(env, l), self.eval_scalar(env, r)) {
                    (ScalarVal::Int(a), ScalarVal::Int(b)) => ScalarVal::Bool(a <= b),
                    (ScalarVal::Uint(a), ScalarVal::Uint(b)) => ScalarVal::Bool(a <= b),
                    _ => ScalarVal::Unknown,
                }
            }
            ExprView::ScalarGt(l, r) => {
                match (self.eval_scalar(env, l), self.eval_scalar(env, r)) {
                    (ScalarVal::Int(a), ScalarVal::Int(b)) => ScalarVal::Bool(a > b),
                    (ScalarVal::Uint(a), ScalarVal::Uint(b)) => ScalarVal::Bool(a > b),
                    _ => ScalarVal::Unknown,
                }
            }
            ExprView::ScalarGe(l, r) => {
                match (self.eval_scalar(env, l), self.eval_scalar(env, r)) {
                    (ScalarVal::Int(a), ScalarVal::Int(b)) => ScalarVal::Bool(a >= b),
                    (ScalarVal::Uint(a), ScalarVal::Uint(b)) => ScalarVal::Bool(a >= b),
                    _ => ScalarVal::Unknown,
                }
            }
            _ => ScalarVal::Unknown,
        }
    }

    fn refine_env_with_condition(&self, env: &mut FactEnv, cond: ExprId, truth: bool) {
        if cond.is_none() || cond.index() >= self.body.node_count() {
            return;
        }
        match self.body.expr_view(cond) {
            ExprView::Not(inner) => self.refine_env_with_condition(env, inner, !truth),
            ExprView::And(l, r) if truth => {
                self.refine_env_with_condition(env, l, true);
                self.refine_env_with_condition(env, r, true);
            }
            ExprView::Local(l) => {
                env.set_val(l, ScalarVal::Bool(truth));
            }
            ExprView::IntBinary { op, left, right } => {
                let is_zero = |e: ExprId| {
                    matches!(
                        self.eval_scalar(env, e),
                        ScalarVal::Int(0) | ScalarVal::Uint(0)
                    )
                };
                match (op, truth) {
                    (IntegerOp::NotEqual, true) | (IntegerOp::Equal, false) => {
                        if let ExprView::Local(l) = self.body.expr_view(left) {
                            if is_zero(right) {
                                env.non_zero.insert(l);
                            }
                        } else if let ExprView::Local(l) = self.body.expr_view(right) {
                            if is_zero(left) {
                                env.non_zero.insert(l);
                            }
                        }
                    }
                    (IntegerOp::Greater, true) => {
                        if let ExprView::Local(l) = self.body.expr_view(left) {
                            if matches!(
                                self.eval_scalar(env, right),
                                ScalarVal::Int(v) if v >= 0
                            ) || matches!(self.eval_scalar(env, right), ScalarVal::Uint(_))
                            {
                                env.non_zero.insert(l);
                            }
                        }
                    }
                    (IntegerOp::GreaterEqual, true) => {
                        if let ExprView::Local(l) = self.body.expr_view(left) {
                            if matches!(self.eval_scalar(env, right), ScalarVal::Int(v) if v >= 1)
                                || matches!(
                                    self.eval_scalar(env, right),
                                    ScalarVal::Uint(v) if v >= 1
                                )
                            {
                                env.non_zero.insert(l);
                            }
                        }
                    }
                    (IntegerOp::Less, true) => {
                        if let ExprView::Local(l) = self.body.expr_view(left) {
                            if matches!(self.eval_scalar(env, right), ScalarVal::Int(v) if v <= 0) {
                                env.non_zero.insert(l);
                            }
                        }
                    }
                    _ => {}
                }
            }
            ExprView::ScalarGt(left, right) if truth => {
                if let ExprView::Local(l) = self.body.expr_view(left) {
                    if matches!(self.eval_scalar(env, right), ScalarVal::Int(v) if v >= 0) {
                        env.non_zero.insert(l);
                    }
                }
            }
            ExprView::ScalarGe(left, right) if truth => {
                if let ExprView::Local(l) = self.body.expr_view(left) {
                    if matches!(self.eval_scalar(env, right), ScalarVal::Int(v) if v >= 1) {
                        env.non_zero.insert(l);
                    }
                }
            }
            _ => {}
        }
    }

    fn walk_expr(&mut self, env: &mut FactEnv, expr: ExprId) -> TextOriginSet {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return TextOriginSet::default();
        }
        match self.body.expr_view(expr) {
            ExprView::LitStr(_) => {
                if self.text_active {
                    let entry = TextRegionEntry {
                        kind: TextRegionKind::ConstantStr,
                        source_slot: 0,
                        flags: 0,
                    };
                    if !self.text_regions.contains(&entry) {
                        self.text_regions.push(entry);
                    }
                    TextOriginSet::constant()
                } else {
                    TextOriginSet::default()
                }
            }

            ExprView::Local(l) => {
                if self.text_active {
                    self.text_origins
                        .get(l.index())
                        .cloned()
                        .unwrap_or_default()
                } else {
                    TextOriginSet::default()
                }
            }

            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                for s in statements.iter() {
                    self.walk_expr(env, s);
                }
                if result.is_some() {
                    self.walk_expr(env, result)
                } else {
                    TextOriginSet::default()
                }
            }

            ExprView::Let { binding, value } => {
                let text_o = self.walk_expr(env, value);
                let val = self.eval_scalar(env, value);
                env.set_val(binding, val);
                if self.text_active {
                    if let Some(slot) = self.text_origins.get_mut(binding.index()) {
                        // Only mark a binding as `LocalBuffer` if it holds an owned stack buffer
                        // (`Array` / stack allocation), NOT when it holds a `str` slice view
                        // returned by a call, field projection, or match arm!
                        if !text_o.is_empty() {
                            *slot = text_o;
                        } else if matches!(
                            self.body.expr_view(value),
                            ExprView::Array(_) | ExprView::AddressOf(_)
                        ) {
                            *slot = TextOriginSet::local_buffer(binding);
                        } else {
                            slot.clear();
                        }
                    }
                }
                TextOriginSet::default()
            }

            ExprView::AssignLocal { root, value } => {
                let text_o = self.walk_expr(env, value);
                let val = self.eval_scalar(env, value);
                env.set_val(root, val);
                if self.text_active {
                    if let Some(slot) = self.text_origins.get_mut(root.index()) {
                        *slot = text_o;
                    }
                }
                TextOriginSet::default()
            }

            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.walk_expr(env, condition);
                let mut then_env = env.clone();
                self.refine_env_with_condition(&mut then_env, condition, true);
                let mut else_env = env.clone();
                self.refine_env_with_condition(&mut else_env, condition, false);

                let base_text = if self.text_active {
                    self.text_origins.clone()
                } else {
                    Vec::new()
                };

                let mut merged_origin = self.walk_expr(&mut then_env, then_branch);
                let then_text = if self.text_active {
                    std::mem::replace(&mut self.text_origins, base_text.clone())
                } else {
                    Vec::new()
                };

                let e_origin = if else_branch.is_some() {
                    self.walk_expr(&mut else_env, else_branch)
                } else {
                    TextOriginSet::default()
                };
                if self.text_active {
                    join_text_origin_slots(&mut self.text_origins, &then_text);
                }
                then_env.intersect_with(&else_env);
                *env = then_env;
                merged_origin.join(&e_origin);
                merged_origin
            }

            ExprView::Match {
                value, arms_raw, ..
            } => {
                self.walk_expr(env, value);
                let arms: Vec<_> = ExprView::match_arms(arms_raw).collect();
                let base = env.clone();
                let base_text = if self.text_active {
                    self.text_origins.clone()
                } else {
                    Vec::new()
                };
                let mut merged: Option<FactEnv> = None;
                let mut merged_text_slots: Option<Vec<TextOriginSet>> = None;
                let mut text_res = TextOriginSet::default();
                for arm in arms {
                    let mut arm_env = base.clone();
                    if self.text_active {
                        self.text_origins = base_text.clone();
                    }
                    if arm.guard.is_some() {
                        self.walk_expr(&mut arm_env, arm.guard);
                        self.refine_env_with_condition(&mut arm_env, arm.guard, true);
                    }
                    let o = self.walk_expr(&mut arm_env, arm.body);
                    text_res.join(&o);
                    if self.text_active {
                        if let Some(ref mut acc_slots) = merged_text_slots {
                            join_text_origin_slots(acc_slots, &self.text_origins);
                        } else {
                            merged_text_slots = Some(self.text_origins.clone());
                        }
                    }
                    if let Some(ref mut acc) = merged {
                        acc.intersect_with(&arm_env);
                    } else {
                        merged = Some(arm_env);
                    }
                }
                if let Some(m) = merged {
                    *env = m;
                }
                if self.text_active
                    && let Some(ms) = merged_text_slots
                {
                    self.text_origins = ms;
                }
                text_res
            }

            ExprView::Loop { body, .. } => {
                // Soundness (`SND-05-01` / `DIV-05-02`): never grant `TERMINATES` / `P5` / LLVM
                // `willreturn` based solely on a syntactic `decreases` clause. Until a well-founded
                // decreasing variant prover discharges loop termination, every loop is conservatively
                // treated as potentially non-terminating.
                self.has_unbounded_loop = true;
                let entry_text = if self.text_active {
                    self.text_origins.clone()
                } else {
                    Vec::new()
                };
                let mut loop_env = FactEnv::default();
                self.walk_expr(&mut loop_env, body);
                if self.text_active {
                    join_text_origin_slots(&mut self.text_origins, &entry_text);
                }
                // Loops conservatively clear mutated scalar constants outside.
                env.consts.clear();
                env.non_zero.clear();
                TextOriginSet::default()
            }

            ExprView::Return(val) => {
                let origin = self.walk_expr(env, val);
                self.check_text_return(&origin, expr);
                TextOriginSet::default()
            }

            ExprView::UnsafeScope(inner) => {
                self.saw_unsafe_scope = true;
                self.walk_expr(env, inner)
            }

            ExprView::Predicate {
                kind,
                role,
                condition,
            } => {
                self.walk_expr(env, condition);
                if role == Some(PredicateRole::LoopDecreases) {
                    // Unproven syntactic `decreases` metric: never certifies termination (`SND-05-01`)
                    // and must be rejected statically inside `verified fn` (`DIV-05-02` / `SND-05-05`).
                    // Mark elided as a non-boolean metric so `fcu_iir` lowers it as `Discard` rather
                    // than an invalid boolean `RuntimeCheck` branch on an integer variant value.
                    self.flow_elisions.set(expr.0);
                    self.clears_no_trap = true;
                    if self.safety_level == SafetyLevel::Verified {
                        self.emit_error(
                            expr,
                            diag_code::UNPROVEN_PREDICATE,
                            "verified function `decreases` termination measure cannot be statically proven",
                        );
                    }
                    return TextOriginSet::default();
                }
                let eval = self.eval_scalar(env, condition);
                match (kind, role) {
                    (PredicateKind::Require, _) | (_, Some(PredicateRole::Assume)) => {
                        self.refine_env_with_condition(env, condition, true);
                        if eval == ScalarVal::Bool(true) {
                            self.flow_elisions.set(expr.0);
                        } else if role == Some(PredicateRole::Assume) {
                            if self.has_unproven_assume.is_none() {
                                self.has_unproven_assume = Some(expr);
                            }
                            self.clears_no_trap = true;
                        }
                    }
                    (PredicateKind::Check | PredicateKind::Ensure, _) => match eval {
                        ScalarVal::Bool(true) => {
                            // Statically proven predicate -> record in `flow_elisions`!
                            self.flow_elisions.set(expr.0);
                        }
                        ScalarVal::Bool(false) => {
                            self.emit_error(
                                expr,
                                diag_code::UNPROVEN_PREDICATE,
                                "verification predicate statically evaluates to false",
                            );
                            self.clears_no_trap = true;
                        }
                        _ => {
                            self.clears_no_trap = true;
                            if self.safety_level == SafetyLevel::Verified {
                                self.emit_error(
                                    expr,
                                    diag_code::UNPROVEN_PREDICATE,
                                    "verified function predicate (`asserts`/`invariant`/`ensures`) cannot be statically proven",
                                );
                            }
                        }
                    },
                }
                TextOriginSet::default()
            }

            ExprView::IntBinary { op, left, right } => {
                self.walk_expr(env, left);
                self.walk_expr(env, right);
                if matches!(
                    op,
                    IntegerOp::DivideTrunc
                        | IntegerOp::RemainderTrunc
                        | IntegerOp::WrappingDivideTrunc
                ) {
                    match self.eval_scalar(env, right) {
                        ScalarVal::Int(0) | ScalarVal::Uint(0) => {
                            self.emit_error(
                                expr,
                                diag_code::UNPROVEN_DIV_BY_ZERO,
                                "integer division or remainder by constant zero",
                            );
                            self.clears_no_trap = true;
                        }
                        ScalarVal::Int(_) | ScalarVal::Uint(_) | ScalarVal::NonZero => {
                            // Divisor proven non-zero -> elide runtime div-zero trap check!
                            self.flow_elisions.set(expr.0);
                        }
                        _ => {
                            self.clears_no_trap = true;
                            if self.safety_level == SafetyLevel::Verified {
                                self.emit_error(
                                    expr,
                                    diag_code::UNPROVEN_DIV_BY_ZERO,
                                    "verified function integer division or remainder requires a statically proven non-zero divisor",
                                );
                            }
                        }
                    }
                }
                TextOriginSet::default()
            }

            ExprView::BitIndex(val, idx) => {
                self.walk_expr(env, val);
                self.walk_expr(env, idx);
                let width = match self.pt.fcu.pool.view(self.body.ty(val).core) {
                    TermData::Primitive(Primitive::BitVec(w)) => Some(w),
                    _ => None,
                };
                match (width, self.eval_scalar(env, idx)) {
                    (Some(w), ScalarVal::Int(i)) if i >= 0 && (i as u64) < (w as u64) => {
                        self.flow_elisions.set(expr.0);
                    }
                    (Some(w), ScalarVal::Uint(u)) if u < (w as u64) => {
                        self.flow_elisions.set(expr.0);
                    }
                    _ => {
                        self.clears_no_trap = true;
                        if self.safety_level == SafetyLevel::Verified {
                            self.emit_error(
                                expr,
                                diag_code::UNPROVEN_PREDICATE,
                                "verified function bit-vector index bounds cannot be statically proven",
                            );
                        }
                    }
                }
                TextOriginSet::default()
            }

            ExprView::BitSlice { value, start, end } => {
                self.walk_expr(env, value);
                let width = match self.pt.fcu.pool.view(self.body.ty(value).core) {
                    TermData::Primitive(Primitive::BitVec(w)) => Some(w),
                    _ => None,
                };
                if let Some(w) = width {
                    if start <= end && end <= w {
                        self.flow_elisions.set(expr.0);
                    } else {
                        self.clears_no_trap = true;
                        if self.safety_level == SafetyLevel::Verified {
                            self.emit_error(
                                expr,
                                diag_code::UNPROVEN_PREDICATE,
                                "verified function bit-vector slice bounds are out of range",
                            );
                        }
                    }
                }
                TextOriginSet::default()
            }

            ExprView::BitWindow { value, start, end } => {
                self.walk_expr(env, value);
                self.walk_expr(env, start);
                self.walk_expr(env, end);
                self.clears_no_trap = true;
                if self.safety_level == SafetyLevel::Verified {
                    self.emit_error(
                        expr,
                        diag_code::UNPROVEN_PREDICATE,
                        "verified function dynamic bit-vector window bounds cannot be statically proven",
                    );
                }
                TextOriginSet::default()
            }

            ExprView::CompileError(msg) => {
                self.walk_expr(env, msg);
                self.clears_no_trap = true;
                TextOriginSet::default()
            }

            ExprView::TextQuery { subject, .. } => {
                let origin = self.walk_expr(env, subject);
                if self.text_active {
                    for &p in &origin.params {
                        let entry = TextRegionEntry {
                            kind: TextRegionKind::DerivedFromParam,
                            source_slot: p,
                            flags: 0,
                        };
                        if !self.text_regions.contains(&entry) {
                            self.text_regions.push(entry);
                        }
                    }
                }
                origin
            }

            ExprView::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                // Soundness (`SND-05-01` / `DIV-05-02`): direct self-recursion is conservatively
                // non-terminating regardless of unproven syntactic `decreases` clauses.
                if extract_direct_callee_decl(self.body, callee) == Some(self.body.header.decl) {
                    self.has_self_recursion = true;
                }
                self.walk_expr(env, callee);
                let mut arg_origins = TextOriginSet::default();
                for arg in arguments.iter() {
                    let o = self.walk_expr(env, arg.value);
                    arg_origins.join(&o);
                }
                for e in env_arguments.iter() {
                    self.walk_expr(env, e);
                }
                if self.text_active && type_contains_str(self.pt.fcu, self.body.ty(expr).core) {
                    if arg_origins.is_empty() {
                        TextOriginSet::owned_heap()
                    } else {
                        arg_origins
                    }
                } else {
                    TextOriginSet::default()
                }
            }

            ExprView::CallSimple { callee, arguments } => {
                if extract_direct_callee_decl(self.body, callee) == Some(self.body.header.decl) {
                    self.has_self_recursion = true;
                }
                self.walk_expr(env, callee);
                let mut arg_origins = TextOriginSet::default();
                for arg in arguments.iter() {
                    let o = self.walk_expr(env, arg);
                    arg_origins.join(&o);
                }
                if self.text_active && type_contains_str(self.pt.fcu, self.body.ty(expr).core) {
                    if arg_origins.is_empty() {
                        TextOriginSet::owned_heap()
                    } else {
                        arg_origins
                    }
                } else {
                    TextOriginSet::default()
                }
            }

            ExprView::Intrinsic {
                variant,
                binding,
                inputs,
                ..
            } => {
                if binding.is_some()
                    && self
                        .pt
                        .fcu
                        .pool
                        .try_sym_str(semantic_pool::SymId(variant))
                        .is_some_and(|s| s.rsplit('.').next() == Some("representation_byte"))
                    && let Some(ptr) = inputs.iter().next()
                {
                    self.check_volatile_ptr_expr(ptr);
                    self.clears_no_trap = true;
                }
                for inp in inputs.iter() {
                    self.walk_expr(env, inp);
                }
                TextOriginSet::default()
            }

            ExprView::DynCall {
                receiver,
                arguments,
                ..
            } => {
                self.walk_expr(env, receiver);
                for arg in arguments.iter() {
                    self.walk_expr(env, arg.value);
                }
                TextOriginSet::default()
            }

            ExprView::StaticAddress(decl) => {
                if self.pt.fcu.decls.is_static_volatile(decl)
                    || self
                        .pt
                        .fcu
                        .decls
                        .statics
                        .get(decl.0)
                        .is_some_and(|st| type_contains_volatile(self.pt.fcu, st.ty, 0))
                {
                    self.has_volatile_access = true;
                }
                TextOriginSet::default()
            }

            ExprView::ReadPtr(e) => {
                self.check_volatile_ptr_expr(e);
                self.check_volatile_whole_expr(expr);
                self.walk_expr(env, e)
            }

            ExprView::Field {
                value: e,
                declaration,
                index,
            } => {
                self.check_volatile_field_access(e, declaration, index, expr);
                if e.is_some()
                    && e.index() < self.body.node_count()
                    && is_nominal_volatile_ty(self.pt.fcu, self.body.ty(e).core)
                {
                    self.has_volatile_access = true;
                }
                self.walk_expr(env, e)
            }

            ExprView::PtrField {
                pointer: e,
                declaration,
                index,
            } => {
                self.check_volatile_field_access(e, declaration, index, expr);
                self.walk_expr(env, e)
            }

            ExprView::NamedField { value: e, name } => {
                self.check_volatile_named_field_access(e, name, expr);
                self.walk_expr(env, e)
            }

            ExprView::AnonField { value: e, .. } | ExprView::PtrAnonField { pointer: e, .. } => {
                self.check_volatile_whole_expr(expr);
                self.walk_expr(env, e)
            }

            ExprView::Discard(e)
            | ExprView::OptionalPresent(e)
            | ExprView::ErrorConvert { value: e, .. }
            | ExprView::EffectResume(e)
            | ExprView::EffectRun { computation: e, .. }
            | ExprView::EffectComputation { body: e, .. }
            | ExprView::IntNeg(e)
            | ExprView::FloatNeg(e)
            | ExprView::Not(e)
            | ExprView::UnaryConv { operand: e, .. }
            | ExprView::AddressOf(e)
            | ExprView::AssertReachability { value: e, .. }
            | ExprView::DynCast { value: e, .. } => self.walk_expr(env, e),

            ExprView::WritePtr { pointer, value } => {
                self.check_volatile_ptr_expr(pointer);
                self.check_volatile_whole_expr(value);
                self.walk_expr(env, pointer);
                self.walk_expr(env, value);
                TextOriginSet::default()
            }

            ExprView::FloatBinary {
                left: pointer,
                right: value,
                ..
            }
            | ExprView::ScalarEq(pointer, value)
            | ExprView::TemplateEq(pointer, value)
            | ExprView::ScalarLe(pointer, value)
            | ExprView::ScalarLt(pointer, value)
            | ExprView::ScalarGt(pointer, value)
            | ExprView::ScalarGe(pointer, value)
            | ExprView::BitEq(pointer, value)
            | ExprView::And(pointer, value)
            | ExprView::Or(pointer, value)
            | ExprView::BitConcat(pointer, value) => {
                self.walk_expr(env, pointer);
                self.walk_expr(env, value);
                TextOriginSet::default()
            }

            ExprView::Tuple(items)
            | ExprView::Array(items)
            | ExprView::AnonRecord(items)
            | ExprView::Record { fields: items, .. }
            | ExprView::Variant { fields: items, .. }
            | ExprView::EffectRequest {
                arguments: items, ..
            } => {
                let mut res = TextOriginSet::default();
                for it in items.iter() {
                    let o = self.walk_expr(env, it);
                    res.join(&o);
                }
                res
            }

            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                let mut res = self.walk_expr(env, computation);
                for h in handlers.iter() {
                    for arm in h.arms() {
                        let mut arm_env = env.clone();
                        if arm.guard.is_some() {
                            self.walk_expr(&mut arm_env, arm.guard);
                        }
                        let o = self.walk_expr(&mut arm_env, arm.body);
                        res.join(&o);
                    }
                }
                res
            }

            ExprView::Closure { body, captures, .. } => {
                for cap in captures.iter() {
                    self.walk_expr(env, cap.initializer);
                }
                let mut closure_env = FactEnv::default();
                self.walk_expr(&mut closure_env, body);
                TextOriginSet::default()
            }

            ExprView::LetPattern {
                value,
                guard,
                otherwise,
                ..
            } => {
                self.walk_expr(env, value);
                if guard.is_some() {
                    self.walk_expr(env, guard);
                }
                if otherwise.is_some() {
                    self.walk_expr(env, otherwise);
                }
                TextOriginSet::default()
            }

            ExprView::AssignPlace { place, value } => {
                self.check_volatile_place(&place, value);
                self.walk_expr(env, value);
                TextOriginSet::default()
            }

            ExprView::BitAssign { place, value, .. } | ExprView::BitUpdate { place, value, .. } => {
                self.check_volatile_place(&place, value);
                self.walk_expr(env, value);
                TextOriginSet::default()
            }

            ExprView::BitWritePtr { pointer, value, .. } => {
                self.check_volatile_ptr_expr(pointer);
                self.check_volatile_whole_expr(value);
                self.walk_expr(env, pointer);
                self.walk_expr(env, value);
                TextOriginSet::default()
            }

            _ => TextOriginSet::default(),
        }
    }

    fn check_text_return(&mut self, origin: &TextOriginSet, ret_expr: ExprId) {
        if !self.text_active {
            return;
        }
        if let Some(local) = origin.local_buffer {
            let diag_expr = self.tail_return_expr(ret_expr);
            let local_desc = self
                .body
                .locals
                .get(local.index())
                .and_then(|m| m.name.get())
                .map(|sym| self.pt.fcu.pool.sym_str(sym))
                .filter(|s| !s.is_empty() && !s.starts_with("__"))
                .map(|name| format!("local buffer `{name}`"))
                .unwrap_or_else(|| "a local buffer".to_string());
            let notes = vec![fcu::DiagNote {
                file: self.file,
                span: SourceSpan::DUMMY,
                message: "help: return an owned `String` instead of a borrowed `str` view into local storage".to_string(),
            }];
            self.emit_error_with_notes(
                diag_expr,
                diag_code::TEXT_REGION_ESCAPE,
                format!(
                    "`str` text slice derived from {local_desc} cannot outlive its owning scope"
                ),
                notes,
            );
        }
        for &p in &origin.params {
            let entry = TextRegionEntry {
                kind: TextRegionKind::ParamStr,
                source_slot: p,
                flags: 1,
            };
            if !self.text_regions.contains(&entry) {
                self.text_regions.push(entry);
            }
        }
        if origin.has_constant {
            let entry = TextRegionEntry {
                kind: TextRegionKind::ConstantStr,
                source_slot: 0,
                flags: 1,
            };
            if !self.text_regions.contains(&entry) {
                self.text_regions.push(entry);
            }
        }
        if origin.has_owned_heap {
            let entry = TextRegionEntry {
                kind: TextRegionKind::OwnedBuffer,
                source_slot: 0,
                flags: 1,
            };
            if !self.text_regions.contains(&entry) {
                self.text_regions.push(entry);
            }
        }
    }
}

/// Run Sub-Verifier 3 and assemble the complete `SummaryDraft` ready for SCC lattice joining
/// or final canonical publication into `Fcu::summaries`.
#[allow(clippy::too_many_arguments)]
pub fn verify_flow_and_certify_summary(
    pt: &mut PerThread<'_>,
    unit: AnalUnit,
    file: FileId,
    boundary: ContractBoundary,
    safety_level: SafetyLevel,
    is_spec: bool,
    declared_pure: bool,
    decl_sig: Option<DeclSigData>,
    body: BodyIrRef<'_>,
    mut affine: AffineCleanupOutput,
    mem: MemoryEffectOutput,
    provider: &dyn VerifyBodyProvider,
    oracle: &dyn CalleeOracle,
) -> (SummaryDraft, Option<DiagId>) {
    // 1. O(1) gate for text region provenance (`04-downstream-no-package.md` §2.3).
    let text_active = body.header.flags.contains(BodyFlags::MENTIONS_STR)
        || mem.has_callee_text_provenance
        || body
            .locals
            .iter()
            .any(|l| type_contains_str(pt.fcu, l.ty.core))
        || (body.root.is_some()
            && body.root.index() < body.node_count()
            && type_contains_str(pt.fcu, body.ty(body.root).core));

    let param_count = (body.header.param_count as usize).min(body.locals.len());
    let mut text_origins = vec![TextOriginSet::default(); body.locals.len()];
    if text_active {
        for i in 0..param_count {
            if type_contains_str(pt.fcu, body.locals[i].ty.core) {
                text_origins[i] = TextOriginSet::param(i as u32);
            }
        }
    }

    let mut checker = FlowBehaviorChecker {
        pt,
        unit,
        file,
        safety_level,
        body,
        oracle,
        flow_elisions: FlowElisionBitset::new(),
        has_unbounded_loop: false,
        has_self_recursion: false,
        has_volatile_access: false,
        saw_unsafe_scope: false,
        clears_no_trap: false,
        has_unproven_assume: None,
        first_error: None,
        text_active,
        text_origins,
        text_regions: mem.callee_text_regions.clone(),
    };

    // 2. Seed `FactEnv` from preconditions and walk `body.root`.
    let mut env = FactEnv::default();
    let preconds: Vec<ExprId> = body
        .contracts
        .preconditions_slice(body.extra)
        .iter()
        .collect();
    for pre in preconds {
        checker.walk_expr(&mut env, pre);
        checker.refine_env_with_condition(&mut env, pre, true);
    }

    if body.root.is_some() {
        let tail_text = checker.walk_expr(&mut env, body.root);
        checker.check_text_return(&tail_text, body.root);
    }

    // Check postconditions (`ensures`) with final `env`.
    let postconds: Vec<ExprId> = body
        .contracts
        .postconditions_slice(body.extra)
        .iter()
        .collect();
    for post in postconds {
        checker.walk_expr(&mut env, post);
        match checker.eval_scalar(&env, post) {
            ScalarVal::Bool(true) => {}
            ScalarVal::Bool(false) => {
                checker.emit_error(
                    post,
                    diag_code::UNPROVEN_PREDICATE,
                    "postcondition (`ensures`) statically evaluates to false",
                );
                checker.clears_no_trap = true;
            }
            _ => {
                checker.clears_no_trap = true;
                if safety_level == SafetyLevel::Verified {
                    checker.emit_error(
                        post,
                        diag_code::UNPROVEN_PREDICATE,
                        "verified function postcondition (`ensures`) cannot be statically proven",
                    );
                }
            }
        }
    }

    // Check function-level `decreases` termination clauses.
    let dec_clauses: Vec<ExprId> = body.contracts.decreases_slice(body.extra).iter().collect();
    for dec in dec_clauses {
        checker.walk_expr(&mut env, dec);
        if safety_level == SafetyLevel::Verified {
            checker.emit_error(
                dec,
                diag_code::UNPROVEN_PREDICATE,
                "verified function `decreases` termination clause cannot be statically proven",
            );
        }
    }

    // Enforce additional `SafetyLevel::Verified` static obligations (`docs/program-verification/safety.md`,
    // `SND-05-05`): `verified fn` supports only direct-passing algebraic effects and cannot contain
    // unverified `unsafe` blocks.
    if safety_level == SafetyLevel::Verified {
        if mem.has_non_direct_effect {
            checker.emit_error(
                body.root,
                diag_code::UNPROVEN_PREDICATE,
                "verified function cannot perform non-direct algebraic effects without an `assumes` boundary",
            );
        }
        if checker.saw_unsafe_scope {
            checker.emit_error(
                body.root,
                diag_code::UNPROVEN_PREDICATE,
                "verified function contains an unverified `unsafe` block",
            );
        }
    }

    // 3. Initialization and execution reuse the same aligned stack image.
    // The entry on a disjoint stack does not include its outer handler's frame.
    if let Some(sig) = decl_sig {
        let (_, _, row, _, _) = inspect_fn_signature(checker.pt.fcu, sig.sig);
        plan_root_cleanup(checker.pt.fcu, body, row, &mut affine, &mem);
    }
    let in_cyclic_scc = checker.oracle.is_in_cyclic_scc();
    let (stack_bytes, stack_bound_kind) = if in_cyclic_scc || mem.has_dynamic_call {
        (0, StackBoundKind::Unbounded)
    } else {
        stack_estimate(checker.pt, provider, body, &affine, &mem)
            .unwrap_or((0, StackBoundKind::Unbounded))
    };

    // 4. Extract strictly separated `error_row` and `effect_row` (`AGENTS.md` §5).
    let (mut error_row, mut effect_row) = decl_sig
        .map(|s| {
            let (_, er, ef, _, _) = inspect_fn_signature(checker.pt.fcu, s.sig);
            (er, ef)
        })
        .unwrap_or((TermId::EMPTY_ROW, TermId::EMPTY_ROW));
    if body.root.is_some() && body.root.index() < body.node_count() {
        let (root_er, root_ef) = extract_result_rows(checker.pt.fcu, body.ty(body.root).core);
        if error_row == TermId::EMPTY_ROW {
            error_row = root_er;
        }
        if effect_row == TermId::EMPTY_ROW {
            effect_row = root_ef;
        }
    }

    // 4b. Enforce P4 runtime purity against uneliminated algebraic effects and unproven `assumes`.
    if declared_pure {
        if effect_row != TermId::EMPTY_ROW {
            checker.emit_error(
                body.root,
                diag_code::PURE_VIOLATION,
                "`pure fn` cannot declare or request unhandled algebraic effects (P4)",
            );
        }
        if let Some(assume_expr) = checker.has_unproven_assume {
            checker.emit_error(
                assume_expr,
                diag_code::PURE_VIOLATION,
                "`pure fn` cannot contain unproven `assumes` predicate (P4)",
            );
        }
    }

    // 5. Certify `VerifyFlags`, `PurityTier`, and `MemoryEffect`.
    let terminates = !in_cyclic_scc
        && !checker.has_unbounded_loop
        && !checker.has_self_recursion
        && !mem.clears_terminates
        && !mem.has_dynamic_call
        && !affine.drop_clears_terminates;
    let no_trap = !checker.clears_no_trap
        && !mem.clears_no_trap
        && !mem.may_abort_oom
        && !affine.drop_clears_no_trap;
    let no_free = !mem.clears_no_free && !affine.drop_clears_no_free;
    let no_sync =
        !mem.clears_no_sync && !affine.drop_clears_no_sync && !checker.has_volatile_access;

    let mut purity_tier = mem.purity_tier;
    let mut memory_effect = mem.memory_effect;
    if !no_sync || checker.has_volatile_access || effect_row != TermId::EMPTY_ROW {
        purity_tier = PurityTier::P0;
    }
    if checker.has_volatile_access {
        // Soundness (`SND-05-03` / `DIV-05-05`): volatile reads/writes have observable side effects
        // and must synchronously downgrade `SummaryDraft.memory_effect` to `MemoryEffect::Unknown`
        // so downstream LLVM emission never attaches `memory(none|read|argmem: ...)`.
        memory_effect = MemoryEffect::Unknown;
    }
    if !terminates && (purity_tier as u8) > (PurityTier::P4 as u8) {
        // Soundness invariant (`04-downstream-no-package.md` §2.3): cyclic SCCs,
        // unbounded recursion, and non-terminating loops are capped at `P4` (never `P5`).
        purity_tier = PurityTier::P4;
    }
    if !no_trap && (purity_tier as u8) > (PurityTier::P4 as u8) {
        purity_tier = join_purity_tier(purity_tier, PurityTier::P4);
    }

    if declared_pure
        && (checker.has_volatile_access || !no_sync)
        && mem.first_error.is_none()
        && checker.first_error.is_none()
    {
        checker.emit_error(
            body.root,
            diag_code::PURE_VIOLATION,
            "`pure fn` cannot perform volatile or synchronization memory access (P4)",
        );
    }

    // 5b. Enforce declared `^attrs.purity.p0..p5` attribute tier (`docs/resource-management/runtime-purity.md`).
    if let Some(req_tier) = decl_sig.and_then(|s| s.attrs.declared_purity_tier()) {
        let tier_ok = (purity_tier as u8) >= (req_tier as u8)
            && (req_tier != PurityTier::P5 || (terminates && no_trap));
        if !tier_ok && mem.first_error.is_none() && checker.first_error.is_none() {
            let reason = if checker.has_volatile_access || !no_sync {
                "volatile or synchronization access lowers purity to P0"
            } else if effect_row != TermId::EMPTY_ROW {
                "unhandled algebraic effects lower purity to P0"
            } else if req_tier == PurityTier::P5 && !terminates {
                "P5 total purity requires proven termination (no unbounded loop or recursion)"
            } else if req_tier == PurityTier::P5 && !no_trap {
                "P5 total purity forbids potential traps (e.g., unproven division/remainder or bounds check)"
            } else {
                "body memory/call effects exceed declared purity tier"
            };
            checker.emit_error(
                body.root,
                diag_code::PURE_VIOLATION,
                format!(
                    "function declared `{req_tier:?}` purity (`^attrs.purity`) only achieves `{purity_tier:?}`: {reason}"
                ),
            );
        }
    }

    let mut flags = VerifyFlags::EMPTY;
    let effective_pure = (declared_pure || body.header.flags.contains(BodyFlags::PURE))
        || ((purity_tier as u8) >= (PurityTier::P4 as u8)
            && matches!(memory_effect, MemoryEffect::None | MemoryEffect::ArgMemRead));
    if effective_pure
        && !checker.has_volatile_access
        && mem.first_error.is_none()
        && checker.first_error.is_none()
    {
        flags = flags.with(VerifyFlags::IS_PURE);
    }
    if safety_level == SafetyLevel::Unsafe
        || body.header.flags.contains(BodyFlags::HAS_UNSAFE)
        || checker.saw_unsafe_scope
    {
        flags = flags.with(VerifyFlags::IS_UNSAFE);
    }
    if is_spec {
        flags = flags.with(VerifyFlags::IS_SPEC);
    }
    if checker.text_active {
        flags = flags.with(VerifyFlags::HAS_TEXT_PROVENANCE);
    }
    if terminates {
        flags = flags.with(VerifyFlags::TERMINATES);
    }
    if no_trap {
        flags = flags.with(VerifyFlags::NO_TRAP_OR_UNWIND);
    }
    if no_free {
        flags = flags.with(VerifyFlags::NO_FREE);
    }
    if no_sync {
        flags = flags.with(VerifyFlags::NO_SYNC);
    }
    if mem.may_abort_oom || affine.drop_may_abort_oom {
        flags = flags.with(VerifyFlags::MAY_ABORT_OOM);
    }
    if mem.has_non_direct_effect {
        flags = flags.with(VerifyFlags::HAS_NON_DIRECT_EFFECT);
    }
    if mem.has_dynamic_call {
        flags = flags.with(VerifyFlags::HAS_DYNAMIC_CALL);
    }
    if affine.first_error.is_none() {
        flags = flags.with(VerifyFlags::AFFINE_ONCE_VERIFIED);
    }
    if !affine.cleanup_sites.is_empty() || !affine.drop_glue_roots.is_empty() {
        flags = flags.with(VerifyFlags::NEEDS_DROP_GLUE);
    }
    if affine.has_drop_across_unwind_point {
        flags = flags.with(VerifyFlags::HAS_DROP_ACROSS_UNWIND);
    }

    let first_err = affine
        .first_error
        .or(mem.first_error)
        .or(checker.first_error);

    let mut draft = SummaryDraft {
        flags,
        safety_level,
        purity_tier,
        memory_effect,
        boundary,
        stack_bytes,
        stack_bound_kind,
        error_row,
        effect_row,
        footprint: mem.footprint,
        reachability: mem.reachability,
        param_contracts: mem.param_contracts,
        separated_pairs: mem.separated_pairs,
        cleanup_sites: affine.cleanup_sites,
        drop_glue_roots: affine.drop_glue_roots,
        flow_elisions: checker.flow_elisions,
        text_regions: checker.text_regions,
        callsite_behaviors: mem.callsite_behaviors,
    };
    draft.canonicalize();

    (draft, first_err)
}
