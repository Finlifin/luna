//! Sub-Verifier 3 — Scalar Flow & Check-Elision (`flow_elisions` bitset), Sound Arithmetic &
//! Well-Founded Termination Prover (`arith_prover`), Text Region Provenance (O(1) gated),
//! Bounded Stack Frame Certification (`stack_bytes` / `StackBoundKind`), and LLVM Behavior /
//! `VerifyFlags` Assembly (`04-downstream-no-package.md` §2.2–2.3).

use body_ir::{
    BodyFlags, BodyIrRef, ExprId, ExprView, FieldOwner, IntegerOp, LocalFlags, LocalIdx, PatId,
    PatView, PredicateKind, PredicateRole,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, DeclId, DeclSigData, DiagId, FileId, MemoryEffect, OptDeclId,
    PerThread, PurityTier, SafetyLevel, Severity, SourceSpan, StackBoundKind, SymId, TermId,
    VerifyFlags, VerifyKey,
};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{Primitive, TermData};
use smallvec::SmallVec;

use crate::affine_cleanup::AffineCleanupOutput;
use crate::arith_prover::{
    ArithEnv, ArithVal, Bound, EvalMode, Interval, LinExpr, eval_bool_predicate,
    eval_bool_predicate_mapped, eval_expr_arith, extract_decreases_measures, primitive_int_domain,
    prove_lex_strict_decrease, prove_measures_well_founded, refine_env_with_expr,
};
use crate::codec::{
    CallsiteBehaviorEntry, CallsiteBehaviorFlags, CleanupAction, FlowElisionBitset, SummaryDraft,
    TextRegionEntry, TextRegionKind, diag_code, join_purity_tier,
};
use crate::memory_effects::MemoryEffectOutput;
use crate::provider::{
    CalleeOracle, VerifyBodyProvider, extract_direct_callee_decl, extract_result_rows,
    inspect_fn_signature, is_nominal_volatile_ty, stack_slot_bytes, type_contains_str,
    type_contains_volatile,
};

/// Base synthetic `LocalIdx` reserved for immutable entry-parameter snapshots (self-recursion `decreases`).
const PARAM_SNAP_BASE: u32 = 0x2000_0000;

/// Base synthetic `LocalIdx` reserved for per-loop iteration-start snapshots (loop `decreases`).
const LOOP_SNAP_BASE: u32 = 0x4000_0000;

/// Stride between nested loop snapshot namespaces.
const LOOP_SNAP_STRIDE: u32 = 256;

/// Base synthetic `LocalIdx` reserved for binding callee parameters during call-site `requires`
/// precondition verification (`Issue 0140`).
const CALLEE_PARAM_BASE: u32 = 0x6000_0000;

/// Base synthetic `LocalIdx` reserved for frozen call-argument and bit-window operand snapshots
/// (`Issue 0298`), preventing later arguments from mutating earlier arguments' abstract values.
const ARG_SNAP_BASE: u32 = 0x7000_0000;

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
            CleanupAction::DropUnconditional
            | CleanupAction::DropConditional
            | CleanupAction::DropPartialField
            | CleanupAction::SetDropFlag
            | CleanupAction::ClearDropFlag
            | CleanupAction::DropOnRoot
            | CleanupAction::ConsumeClosureEnv => return,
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

/// Monotone lattice of `str` text provenance origins (`LocalBuffer` > `Param` > `OwnedHeap` > `Constant`).
///
/// Joining two branches or aggregate fields preserves EVERY possible provenance origin so an
/// escaping `LocalBuffer` in a later branch or field is never masked by an earlier `Constant`
/// or `Param` origin (`SND-05-02`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TextOriginSet {
    local_buffer: Option<LocalIdx>,
    params: smallvec::SmallVec<[u32; 4]>,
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
        let mut params = smallvec::SmallVec::new();
        params.push(slot);
        Self {
            params,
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

struct LoopFlowFrame {
    identity: LocalIdx,
    break_envs: Vec<ArithEnv>,
    continue_envs: Vec<ArithEnv>,
    break_text_origins: Vec<Vec<TextOriginSet>>,
    continue_text_origins: Vec<Vec<TextOriginSet>>,
}

impl LoopFlowFrame {
    fn new(identity: LocalIdx) -> Self {
        Self {
            identity,
            break_envs: Vec::new(),
            continue_envs: Vec::new(),
            break_text_origins: Vec::new(),
            continue_text_origins: Vec::new(),
        }
    }
}

struct WalkResult {
    text: TextOriginSet,
    arith: ArithVal,
}

impl WalkResult {
    fn empty() -> Self {
        Self {
            text: TextOriginSet::default(),
            arith: ArithVal::unknown_with_domain(Interval::TOP),
        }
    }
}

fn join_arith_vals(a: &ArithVal, b: &ArithVal) -> ArithVal {
    ArithVal {
        interval: a.interval.hull(b.interval),
        lin: if a.lin == b.lin { a.lin.clone() } else { None },
        bool_val: if a.bool_val == b.bool_val {
            a.bool_val
        } else {
            None
        },
        is_nonzero: a.is_nonzero && b.is_nonzero,
        is_not_neg_one: a.is_not_neg_one && b.is_not_neg_one,
        strict_less_than: if a.strict_less_than == b.strict_less_than {
            a.strict_less_than
        } else {
            None
        },
    }
}

/// Extract root local (if any) underlying an address-taken expression (`&x`, `&x.f`, ...).
fn extract_address_root_local(body: BodyIrRef<'_>, mut expr: ExprId) -> Option<LocalIdx> {
    for _ in 0..16 {
        if expr.is_none() || expr.index() >= body.node_count() {
            return None;
        }
        match body.expr_view(expr) {
            ExprView::Local(l) => return Some(l),
            ExprView::Field { value, .. }
            | ExprView::AnonField { value, .. }
            | ExprView::NamedField { value, .. }
            | ExprView::UnaryConv { operand: value, .. } => expr = value,
            _ => return None,
        }
    }
    None
}

/// Pre-scan an expression subtree to collect all modified locals, address-taken locals,
/// and locally defined locals.
fn scan_expr_locals(
    body: BodyIrRef<'_>,
    root: ExprId,
    modified: &mut FxHashSet<LocalIdx>,
    addr_taken: &mut FxHashSet<LocalIdx>,
    defined: &mut FxHashSet<LocalIdx>,
) {
    visit_flow_exprs(body, root, |_, node| match node {
        ExprView::Let { binding, .. } => {
            defined.insert(*binding);
            modified.insert(*binding);
        }
        ExprView::AssignLocal { root, .. } => {
            modified.insert(*root);
        }
        ExprView::AssignPlace { place, .. } => {
            modified.insert(place.root);
            addr_taken.insert(place.root);
        }
        ExprView::BitAssign { place, .. } | ExprView::BitUpdate { place, .. } => {
            modified.insert(place.root);
        }
        ExprView::AddressOf(inner) => {
            if let Some(loc) = extract_address_root_local(body, *inner) {
                addr_taken.insert(loc);
                modified.insert(loc);
            }
        }
        _ => {}
    });
}

/// A predicate observes the state at its program point. It cannot
/// establish its own preconditions by writing surrounding state.
fn predicate_write(
    fcu: &fcu::Fcu,
    body: BodyIrRef<'_>,
    root: ExprId,
    calls: &[CallsiteBehaviorEntry],
) -> Option<ExprId> {
    let mut defined = FxHashSet::default();
    let mut writes = Vec::new();
    visit_flow_exprs(body, root, |expr, node| match node {
        ExprView::Let { binding, .. } => {
            defined.insert(*binding);
        }
        ExprView::AssignLocal { root, .. } => writes.push((expr, Some(*root))),
        ExprView::AssignPlace { place, .. }
        | ExprView::BitAssign { place, .. }
        | ExprView::BitUpdate { place, .. } => writes.push((expr, Some(place.root))),
        ExprView::Call { callee, .. } | ExprView::CallSimple { callee, .. }
            if crate::memory_effects::is_pure_callable_type(fcu, body.ty(*callee).core) => {}
        ExprView::Call { .. } | ExprView::CallSimple { .. } | ExprView::DynCall { .. }
            if !calls.iter().any(|site| {
                site.expr_id == expr.0 && site.flags.contains(CallsiteBehaviorFlags::READ_ONLY)
            }) =>
        {
            writes.push((expr, None));
        }
        ExprView::WritePtr { .. }
        | ExprView::BitWritePtr { .. }
        | ExprView::EffectRequest { .. } => writes.push((expr, None)),
        _ => {}
    });
    writes
        .into_iter()
        .find_map(|(expr, local)| (!local.is_some_and(|l| defined.contains(&l))).then_some(expr))
}

fn push_pattern_exprs(body: BodyIrRef<'_>, pat: PatId, stack: &mut Vec<ExprId>) {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return;
    }
    let mut pat_stack: SmallVec<[PatId; 8]> = SmallVec::new();
    pat_stack.push(pat);
    while let Some(p) = pat_stack.pop() {
        if p.is_none() || p.index() >= body.patterns.len() {
            continue;
        }
        match body.pat_view(p) {
            PatView::Guard { pattern, condition } => {
                if condition.is_some() {
                    stack.push(condition);
                }
                pat_stack.push(pattern);
            }
            PatView::Then { first, value, next } => {
                if value.is_some() {
                    stack.push(value);
                }
                pat_stack.push(next);
                pat_stack.push(first);
            }
            PatView::Binding { inner, .. } | PatView::Observe { inner, .. } => {
                if inner.is_some() {
                    pat_stack.push(inner);
                }
            }
            PatView::OptionalPresent(inner)
            | PatView::ErrorResult { inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                pat_stack.push(inner);
            }
            PatView::Variant { fields, .. }
            | PatView::Record { fields, .. }
            | PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            }
            | PatView::Or(fields) => {
                for f in fields.iter() {
                    pat_stack.push(f);
                }
            }
            PatView::AnonRecord(fields) => {
                for (_, f) in fields.iter() {
                    pat_stack.push(f);
                }
            }
            _ => {}
        }
    }
}

fn pat_is_irrefutable_without_exprs(body: BodyIrRef<'_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return true;
    }
    match body.pat_view(pat) {
        PatView::Wild => true,
        PatView::Binding { inner, .. } => {
            inner.is_none() || pat_is_irrefutable_without_exprs(body, inner)
        }
        PatView::Tuple(fields) => fields
            .iter()
            .all(|f| pat_is_irrefutable_without_exprs(body, f)),
        _ => false,
    }
}

fn visit_flow_exprs(
    body: BodyIrRef<'_>,
    root: ExprId,
    mut visit: impl FnMut(ExprId, &ExprView<'_>),
) {
    if root.is_none() || root.index() >= body.node_count() {
        return;
    }
    let mut stack = vec![root];
    let mut visited = FxHashSet::default();
    while let Some(e) = stack.pop() {
        if e.is_none() || e.index() >= body.node_count() || !visited.insert(e) {
            continue;
        }
        let node = body.expr_view(e);
        visit(e, &node);
        match node {
            ExprView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                stack.push(value);
                push_pattern_exprs(body, pattern, &mut stack);
                stack.push(guard);
                stack.push(otherwise);
            }
            ExprView::Let { value, .. }
            | ExprView::AssignLocal { value, .. }
            | ExprView::AssignPlace { value, .. }
            | ExprView::BitAssign { value, .. }
            | ExprView::AddressOf(value) => stack.push(value),
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                for s in statements.iter() {
                    stack.push(s);
                }
                stack.push(result);
            }
            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                stack.push(condition);
                stack.push(then_branch);
                stack.push(else_branch);
            }
            ExprView::Match {
                value, arms_raw, ..
            } => {
                stack.push(value);
                for arm in ExprView::match_arms(arms_raw) {
                    push_pattern_exprs(body, arm.pattern, &mut stack);
                    stack.push(arm.guard);
                    stack.push(arm.body);
                }
            }
            ExprView::Loop { body: lb, .. } => stack.push(lb),
            ExprView::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                stack.push(callee);
                for a in arguments.iter() {
                    stack.push(a.value);
                }
                for ev in env_arguments.iter() {
                    stack.push(ev);
                }
            }
            ExprView::CallSimple { callee, arguments } => {
                stack.push(callee);
                for a in arguments.iter() {
                    stack.push(a);
                }
            }
            ExprView::DynCall {
                receiver,
                arguments,
                ..
            } => {
                stack.push(receiver);
                for a in arguments.iter() {
                    stack.push(a.value);
                }
            }
            ExprView::Intrinsic { inputs, .. } => {
                for inp in inputs.iter() {
                    stack.push(inp);
                }
            }
            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                stack.push(computation);
                for h in handlers.iter() {
                    for arm in h.arms() {
                        push_pattern_exprs(body, arm.pattern, &mut stack);
                        stack.push(arm.guard);
                        stack.push(arm.body);
                    }
                }
            }
            ExprView::Closure { captures, .. } => {
                // Only capture initializers execute in the enclosing flow.
                for cap in captures.iter() {
                    stack.push(cap.initializer);
                }
            }
            ExprView::Return(a)
            | ExprView::Discard(a)
            | ExprView::UnsafeScope(a)
            | ExprView::OptionalPresent(a)
            | ExprView::ErrorConvert { value: a, .. }
            | ExprView::EffectResume(a)
            | ExprView::EffectRun { computation: a, .. }
            | ExprView::EffectComputation { body: a, .. }
            | ExprView::IntNeg(a)
            | ExprView::FloatNeg(a)
            | ExprView::Not(a)
            | ExprView::UnaryConv { operand: a, .. }
            | ExprView::BitSlice { value: a, .. }
            | ExprView::ReadPtr(a)
            | ExprView::Field { value: a, .. }
            | ExprView::AnonField { value: a, .. }
            | ExprView::NamedField { value: a, .. }
            | ExprView::PtrField { pointer: a, .. }
            | ExprView::PtrAnonField { pointer: a, .. }
            | ExprView::Predicate { condition: a, .. }
            | ExprView::TextQuery { subject: a, .. }
            | ExprView::CompileError(a)
            | ExprView::EmitDiagnostic(a)
            | ExprView::DynCast { value: a, .. }
            | ExprView::ConstAddress { value: a, .. }
            | ExprView::AssertReachability { value: a, .. } => stack.push(a),
            ExprView::IntBinary {
                left: a, right: b, ..
            }
            | ExprView::FloatBinary {
                left: a, right: b, ..
            }
            | ExprView::ScalarEq(a, b)
            | ExprView::TemplateEq(a, b)
            | ExprView::ScalarLe(a, b)
            | ExprView::ScalarLt(a, b)
            | ExprView::ScalarGt(a, b)
            | ExprView::ScalarGe(a, b)
            | ExprView::BitEq(a, b)
            | ExprView::And(a, b)
            | ExprView::Or(a, b)
            | ExprView::BitIndex(a, b)
            | ExprView::BitConcat(a, b)
            | ExprView::WritePtr {
                pointer: a,
                value: b,
            } => {
                stack.push(a);
                stack.push(b);
            }
            ExprView::BitUpdate {
                value, selections, ..
            } => {
                stack.push(value);
                stack.extend(selections.operands());
            }
            ExprView::BitWritePtr {
                pointer,
                value,
                selections,
            } => {
                stack.push(pointer);
                stack.push(value);
                stack.extend(selections.operands());
            }
            ExprView::BitWindow { value, start, end } => {
                stack.push(value);
                stack.push(start);
                stack.push(end);
            }
            ExprView::Tuple(items)
            | ExprView::Array(items)
            | ExprView::AnonRecord(items)
            | ExprView::TypeList(items)
            | ExprView::Record { fields: items, .. }
            | ExprView::Variant { fields: items, .. }
            | ExprView::EffectRequest {
                arguments: items, ..
            } => {
                for it in items.iter() {
                    stack.push(it);
                }
            }
            ExprView::Object(entries) => {
                for ent in entries.iter() {
                    stack.push(ent.value);
                }
            }
            ExprView::Unit
            | ExprView::LitBool(_)
            | ExprView::LitChar(_)
            | ExprView::LitF16(_)
            | ExprView::LitBf16(_)
            | ExprView::LitF32(_)
            | ExprView::LitF64(_)
            | ExprView::LitI64(_)
            | ExprView::LitU64(_)
            | ExprView::LitStr(_)
            | ExprView::LitSym(_)
            | ExprView::LitTerm(_)
            | ExprView::LitPendingNum { .. }
            | ExprView::Local(_)
            | ExprView::Function(_)
            | ExprView::TypeValue(_)
            | ExprView::ComptimeValue(_)
            | ExprView::StagedValue(_)
            | ExprView::OptionalAbsent
            | ExprView::Break(_)
            | ExprView::Continue(_)
            | ExprView::VariantUnit { .. }
            | ExprView::FunctionInstance { .. }
            | ExprView::TraitMethod { .. }
            | ExprView::AssociatedValue { .. }
            | ExprView::ComptimeFnInstance { .. }
            | ExprView::PlannedFnInstance { .. }
            | ExprView::BuildMetadata { .. }
            | ExprView::StaticAddress(_)
            | ExprView::TypeUnary { .. }
            | ExprView::TraitObjectType { .. }
            | ExprView::ClosureType { .. }
            | ExprView::FunctionType { .. }
            | ExprView::FunctionResultType { .. }
            | ExprView::NominalType { .. }
            | ExprView::WithTypeInputs { .. }
            | ExprView::CheckTypeAlias { .. }
            | ExprView::NormalFormType { .. }
            | ExprView::ApplyNormalForm { .. }
            | ExprView::TypeEqual(_, _)
            | ExprView::ReflectUnary { .. }
            | ExprView::ImplicitQuery { .. }
            | ExprView::EnumStructure { .. }
            | ExprView::TypeKind { .. }
            | ExprView::TypeQualified { .. }
            | ExprView::TypeLayout { .. }
            | ExprView::ObjectEdit { .. }
            | ExprView::ObjectQuery { .. }
            | ExprView::TypeListIndex(_, _)
            | ExprView::ListConcat(_, _)
            | ExprView::TypeHasField { .. }
            | ExprView::TypeFieldType { .. }
            | ExprView::StructFieldType { .. }
            | ExprView::FieldPtr { .. }
            | ExprView::FieldValue { .. }
            | ExprView::ConstructStruct { .. }
            | ExprView::ConstructEnum { .. }
            | ExprView::VariantFieldType { .. }
            | ExprView::ComptimeFieldEntry { .. }
            | ExprView::EnumVariantFieldPtr { .. }
            | ExprView::BuildNominal { .. }
            | ExprView::PublishLocalDef { .. }
            | ExprView::MemoryViewRoot(_)
            | ExprView::MemoryViewEmpty
            | ExprView::MemSpecUnary { .. }
            | ExprView::MemRefCellView { .. }
            | ExprView::MemViewUnion(_)
            | ExprView::MemEffectAtomic { .. }
            | ExprView::MemEffectJoin(_, _)
            | ExprView::MemSeparated(_, _)
            | ExprView::MemSubView(_, _)
            | ExprView::QuoteExpr { .. }
            | ExprView::SpliceExpr { .. }
            | ExprView::Unknown(_, _) => {}
        }
    }
}

/// Collect every `LocalIdx` referenced inside an expression (used to identify `ensures` return bindings).
fn collect_referenced_locals(body: BodyIrRef<'_>, root: ExprId, out: &mut FxHashSet<LocalIdx>) {
    if root.is_none() || root.index() >= body.node_count() {
        return;
    }
    let mut stack = vec![root];
    let mut visited = FxHashSet::default();
    while let Some(e) = stack.pop() {
        if e.is_none() || e.index() >= body.node_count() || !visited.insert(e) {
            continue;
        }
        match body.expr_view(e) {
            ExprView::Local(l) => {
                out.insert(l);
            }
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                for s in statements.iter() {
                    stack.push(s);
                }
                stack.push(result);
            }
            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                stack.push(condition);
                stack.push(then_branch);
                stack.push(else_branch);
            }
            ExprView::IntBinary { left, right, .. }
            | ExprView::FloatBinary { left, right, .. }
            | ExprView::ScalarEq(left, right)
            | ExprView::TemplateEq(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right)
            | ExprView::BitEq(left, right)
            | ExprView::And(left, right)
            | ExprView::Or(left, right)
            | ExprView::BitIndex(left, right)
            | ExprView::BitConcat(left, right) => {
                stack.push(left);
                stack.push(right);
            }
            ExprView::IntNeg(a)
            | ExprView::FloatNeg(a)
            | ExprView::Not(a)
            | ExprView::UnaryConv { operand: a, .. }
            | ExprView::Field { value: a, .. }
            | ExprView::AnonField { value: a, .. }
            | ExprView::NamedField { value: a, .. }
            | ExprView::BitSlice { value: a, .. }
            | ExprView::ReadPtr(a) => stack.push(a),
            ExprView::BitUpdate {
                value, selections, ..
            } => {
                stack.push(value);
                stack.extend(selections.operands());
            }
            ExprView::BitWritePtr {
                pointer,
                value,
                selections,
            } => {
                stack.push(pointer);
                stack.push(value);
                stack.extend(selections.operands());
            }
            ExprView::BitWindow { value, start, end } => {
                stack.push(value);
                stack.push(start);
                stack.push(end);
            }
            ExprView::Tuple(items)
            | ExprView::Array(items)
            | ExprView::Record { fields: items, .. }
            | ExprView::Variant { fields: items, .. } => {
                for it in items.iter() {
                    stack.push(it);
                }
            }
            ExprView::Call {
                callee, arguments, ..
            } => {
                stack.push(callee);
                for a in arguments.iter() {
                    stack.push(a.value);
                }
            }
            ExprView::CallSimple { callee, arguments } => {
                stack.push(callee);
                for a in arguments.iter() {
                    stack.push(a);
                }
            }
            _ => {}
        }
    }
}

/// Flatten top-level statements and tail expression of a loop body block (unwrapping `Discard`).
fn flatten_block_stmts(body: BodyIrRef<'_>, expr: ExprId, out: &mut Vec<ExprId>) {
    if expr.is_none() || expr.index() >= body.node_count() {
        return;
    }
    match body.expr_view(expr) {
        ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
            for s in statements.iter() {
                flatten_block_stmts(body, s, out);
            }
            if result.is_some() {
                flatten_block_stmts(body, result, out);
            }
        }
        ExprView::Discard(inner) => flatten_block_stmts(body, inner, out),
        _ => out.push(expr),
    }
}

/// Check if an expression is a pure side-effect-free empty/unit branch (`None` or `Unit`).
fn expr_is_noop(body: BodyIrRef<'_>, expr: ExprId) -> bool {
    if expr.is_none() || expr.index() >= body.node_count() {
        return true;
    }
    match body.expr_view(expr) {
        ExprView::Unit => true,
        ExprView::Discard(inner) => expr_is_noop(body, inner),
        ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
            statements.is_empty() && expr_is_noop(body, result)
        }
        _ => false,
    }
}

/// Check if an expression unconditionally executes `Break(target_loop)`.
fn expr_is_unconditional_break(body: BodyIrRef<'_>, expr: ExprId, target_loop: LocalIdx) -> bool {
    if expr.is_none() || expr.index() >= body.node_count() {
        return false;
    }
    match body.expr_view(expr) {
        ExprView::Break(id) => id == target_loop,
        ExprView::Discard(inner) => expr_is_unconditional_break(body, inner, target_loop),
        ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
            if statements
                .iter()
                .any(|s| expr_is_unconditional_break(body, s, target_loop))
            {
                return true;
            }
            result.is_some() && expr_is_unconditional_break(body, result, target_loop)
        }
        _ => false,
    }
}

/// Returns `true` iff `expr` is a side-effect-free pure arithmetic/boolean expression
/// (contains no assignments, calls, effects, blocks with statements, or control flow).
fn expr_is_pure_arith(body: BodyIrRef<'_>, expr: ExprId) -> bool {
    let mut stack = vec![expr];
    while let Some(e) = stack.pop() {
        if e.is_none() || e.index() >= body.node_count() {
            continue;
        }
        match body.expr_view(e) {
            ExprView::LitBool(_)
            | ExprView::LitI64(_)
            | ExprView::LitU64(_)
            | ExprView::LitChar(_)
            | ExprView::LitF16(_)
            | ExprView::LitBf16(_)
            | ExprView::LitF32(_)
            | ExprView::LitF64(_)
            | ExprView::Local(_)
            | ExprView::Unit => {}
            ExprView::Not(a)
            | ExprView::IntNeg(a)
            | ExprView::FloatNeg(a)
            | ExprView::UnaryConv { operand: a, .. } => {
                stack.push(a);
            }
            ExprView::IntBinary { left, right, .. }
            | ExprView::FloatBinary { left, right, .. }
            | ExprView::ScalarEq(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right)
            | ExprView::And(left, right)
            | ExprView::Or(left, right) => {
                stack.push(left);
                stack.push(right);
            }
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result }
                if statements.is_empty() && result.is_some() =>
            {
                stack.push(result);
            }
            _ => return false,
        }
    }
    true
}

/// Returns `true` iff `expr` contains any (possibly nested) `Continue(target_loop)` edge.
fn expr_may_continue_loop(body: BodyIrRef<'_>, expr: ExprId, target_loop: LocalIdx) -> bool {
    let mut stack = vec![expr];
    while let Some(e) = stack.pop() {
        if e.is_none() || e.index() >= body.node_count() {
            continue;
        }
        match body.expr_view(e) {
            ExprView::Continue(id) => {
                if id == target_loop {
                    return true;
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
            ExprView::Match {
                value, arms_raw, ..
            } => {
                stack.push(value);
                for arm in ExprView::match_arms(arms_raw) {
                    push_pattern_exprs(body, arm.pattern, &mut stack);
                    if arm.guard.is_some() {
                        stack.push(arm.guard);
                    }
                    stack.push(arm.body);
                }
            }
            ExprView::Loop { body: inner, .. } => {
                stack.push(inner);
            }
            ExprView::Let { value, .. }
            | ExprView::AssignLocal { value, .. }
            | ExprView::AssignPlace { value, .. }
            | ExprView::BitAssign { value, .. }
            | ExprView::Return(value)
            | ExprView::Discard(value)
            | ExprView::OptionalPresent(value)
            | ExprView::ErrorConvert { value, .. }
            | ExprView::EffectResume(value)
            | ExprView::EffectRun {
                computation: value, ..
            }
            | ExprView::EffectComputation { body: value, .. }
            | ExprView::UnsafeScope(value)
            | ExprView::IntNeg(value)
            | ExprView::FloatNeg(value)
            | ExprView::Not(value)
            | ExprView::UnaryConv { operand: value, .. }
            | ExprView::Field { value, .. }
            | ExprView::AnonField { value, .. }
            | ExprView::NamedField { value, .. }
            | ExprView::PtrField { pointer: value, .. }
            | ExprView::PtrAnonField { pointer: value, .. }
            | ExprView::ReadPtr(value)
            | ExprView::AddressOf(value)
            | ExprView::ConstAddress { value, .. }
            | ExprView::AssertReachability { value, .. }
            | ExprView::EmitDiagnostic(value)
            | ExprView::BitSlice { value, .. }
            | ExprView::TextQuery { subject: value, .. }
            | ExprView::Predicate {
                condition: value, ..
            } => {
                if value.is_some() {
                    stack.push(value);
                }
            }
            ExprView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                stack.push(value);
                push_pattern_exprs(body, pattern, &mut stack);
                if guard.is_some() {
                    stack.push(guard);
                }
                if otherwise.is_some() {
                    stack.push(otherwise);
                }
            }
            ExprView::WritePtr { pointer, value } => {
                stack.push(pointer);
                stack.push(value);
            }
            ExprView::IntBinary { left, right, .. }
            | ExprView::FloatBinary { left, right, .. }
            | ExprView::ScalarEq(left, right)
            | ExprView::TemplateEq(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right)
            | ExprView::BitEq(left, right)
            | ExprView::And(left, right)
            | ExprView::Or(left, right)
            | ExprView::BitIndex(left, right)
            | ExprView::BitConcat(left, right) => {
                stack.push(left);
                stack.push(right);
            }
            ExprView::BitUpdate {
                value, selections, ..
            } => {
                stack.push(value);
                stack.extend(selections.operands());
            }
            ExprView::BitWritePtr {
                pointer,
                value,
                selections,
            } => {
                stack.push(pointer);
                stack.push(value);
                stack.extend(selections.operands());
            }
            ExprView::BitWindow { value, start, end } => {
                stack.push(value);
                stack.push(start);
                stack.push(end);
            }
            ExprView::Tuple(items)
            | ExprView::Array(items)
            | ExprView::AnonRecord(items)
            | ExprView::Record { fields: items, .. }
            | ExprView::Variant { fields: items, .. }
            | ExprView::EffectRequest {
                arguments: items, ..
            }
            | ExprView::Intrinsic { inputs: items, .. } => {
                for it in items.iter() {
                    stack.push(it);
                }
            }
            ExprView::Object(entries) => {
                for ent in entries.iter() {
                    stack.push(ent.value);
                }
            }
            ExprView::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                stack.push(callee);
                for a in arguments.iter() {
                    stack.push(a.value);
                }
                for ea in env_arguments.iter() {
                    stack.push(ea);
                }
            }
            ExprView::CallSimple { callee, arguments } => {
                stack.push(callee);
                for a in arguments.iter() {
                    stack.push(a);
                }
            }
            ExprView::DynCall {
                receiver,
                arguments,
                ..
            } => {
                stack.push(receiver);
                for a in arguments.iter() {
                    stack.push(a.value);
                }
            }
            ExprView::DynCast {
                value,
                env_arguments,
                ..
            } => {
                stack.push(value);
                for ea in env_arguments.iter() {
                    stack.push(ea);
                }
            }
            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                stack.push(computation);
                for h in handlers.iter() {
                    for arm in h.arms() {
                        if arm.guard.is_some() {
                            stack.push(arm.guard);
                        }
                        stack.push(arm.body);
                    }
                }
            }
            ExprView::Closure { captures, .. } => {
                for cap in captures.iter() {
                    stack.push(cap.initializer);
                }
            }
            _ => {}
        }
    }
    false
}

struct LoopHeaderInfo {
    /// Leading exit guard `if cond { break :L; }` -> `(guard_cond, continue_truth)`.
    /// For `while c { ... }` lowered as `if !c { break :L; }`, `guard_cond` is `!c` and
    /// `continue_truth` is `false` (so refining `(guard_cond, false)` refines `c == true`!).
    leading_guard: Option<(ExprId, bool)>,
    /// Index in `stmts` immediately after a recognized pure `leading_guard` (1 if recognized, else 0).
    start_idx: usize,
    /// Top-level `invariant` predicate nodes `(pred_expr, condition_expr)` at the start of the loop.
    invariants: Vec<(ExprId, ExprId)>,
    /// First top-level `decreases` predicate node `(pred_expr, measure_expr, stmt_index)` if valid.
    decreases: Option<(ExprId, ExprId, usize)>,
    /// Flattened top-level statements of the loop body.
    stmts: Vec<ExprId>,
}

fn inspect_loop_header(
    body: BodyIrRef<'_>,
    identity: LocalIdx,
    loop_body: ExprId,
) -> LoopHeaderInfo {
    let mut stmts = Vec::new();
    flatten_block_stmts(body, loop_body, &mut stmts);

    let mut leading_guard = None;
    let mut invariants = Vec::new();
    let mut decreases = None;

    let mut start_idx = 0usize;
    if let Some(&first) = stmts.first()
        && let ExprView::If {
            condition,
            then_branch,
            else_branch,
        } = body.expr_view(first)
        && expr_is_pure_arith(body, condition)
    {
        if expr_is_unconditional_break(body, then_branch, identity)
            && expr_is_noop(body, else_branch)
        {
            leading_guard = Some((condition, false));
            start_idx = 1;
        } else if !expr_is_noop(body, else_branch)
            && expr_is_unconditional_break(body, else_branch, identity)
            && expr_is_noop(body, then_branch)
        {
            leading_guard = Some((condition, true));
            start_idx = 1;
        }
    }

    // Collect top-level `invariant` and `decreases` clauses appearing before any `continue`
    // (including nested `continue` inside `if`/`match`/blocks) or mutation of the measure.
    let mut modified_prefix = FxHashSet::default();
    let mut dummy_addr = FxHashSet::default();
    let mut dummy_def = FxHashSet::default();
    for (idx, &stmt) in stmts.iter().enumerate().skip(start_idx) {
        match body.expr_view(stmt) {
            ExprView::Predicate {
                role: Some(PredicateRole::Invariant),
                condition,
                ..
            } => {
                if !expr_is_pure_arith(body, condition) {
                    break;
                }
                if modified_prefix.is_empty() {
                    invariants.push((stmt, condition));
                }
            }
            ExprView::Predicate {
                role: Some(PredicateRole::LoopDecreases),
                condition,
                ..
            } => {
                if !expr_is_pure_arith(body, condition) {
                    break;
                }
                if decreases.is_none() {
                    // Check whether any local used in `condition` was already modified in prefix.
                    let mut used = FxHashSet::default();
                    collect_referenced_locals(body, condition, &mut used);
                    if used.is_disjoint(&modified_prefix) {
                        decreases = Some((stmt, condition, idx));
                    }
                }
            }
            _ => {
                if expr_may_continue_loop(body, stmt, identity) {
                    break;
                }
                scan_expr_locals(
                    body,
                    stmt,
                    &mut modified_prefix,
                    &mut dummy_addr,
                    &mut dummy_def,
                );
            }
        }
    }

    LoopHeaderInfo {
        leading_guard,
        start_idx,
        invariants,
        decreases,
        stmts,
    }
}

fn flatten_and_conjuncts(body: BodyIrRef<'_>, expr: ExprId, out: &mut Vec<ExprId>) {
    if expr.is_none() || expr.index() >= body.node_count() {
        return;
    }
    match body.expr_view(expr) {
        ExprView::And(l, r) => {
            flatten_and_conjuncts(body, l, out);
            flatten_and_conjuncts(body, r, out);
        }
        ExprView::Block { statements, result } | ExprView::CallPrep { statements, result }
            if statements.is_empty() && result.is_some() =>
        {
            flatten_and_conjuncts(body, result, out);
        }
        ExprView::Return(inner)
        | ExprView::Predicate {
            condition: inner, ..
        } => {
            flatten_and_conjuncts(body, inner, out);
        }
        _ => out.push(expr),
    }
}

fn is_non_runtime_precondition(fcu: &fcu::Fcu, body: BodyIrRef<'_>, expr: ExprId) -> bool {
    if expr.is_none() || expr.index() >= body.node_count() {
        return false;
    }
    match body.expr_view(expr) {
        ExprView::MemSeparated(_, _)
        | ExprView::MemSubView(_, _)
        | ExprView::TypeEqual(_, _)
        | ExprView::ImplicitQuery { .. }
        | ExprView::TypeHasField { .. }
        | ExprView::TypeKind { .. }
        | ExprView::TypeQualified { .. } => true,
        ExprView::Not(inner) => is_non_runtime_precondition(fcu, body, inner),
        ExprView::And(l, r) | ExprView::Or(l, r) => {
            is_non_runtime_precondition(fcu, body, l) && is_non_runtime_precondition(fcu, body, r)
        }
        ExprView::Block { statements, result } | ExprView::CallPrep { statements, result }
            if statements.is_empty() && result.is_some() =>
        {
            is_non_runtime_precondition(fcu, body, result)
        }
        ExprView::Return(inner)
        | ExprView::Predicate {
            condition: inner, ..
        } => is_non_runtime_precondition(fcu, body, inner),
        ExprView::Call { callee, .. } | ExprView::CallSimple { callee, .. } => {
            crate::provider::extract_direct_callee_decl(body, callee).is_some_and(|decl| {
                fcu.decls.meta(decl).is_some_and(|m| {
                    matches!(
                        fcu.pool.sym_str(m.name),
                        "repeatable"
                            | "nonescaping_args"
                            | "returns_only"
                            | "sub_view"
                            | "separated"
                            | "reach_subset"
                            | "reach_static"
                    )
                })
            })
        }
        _ => false,
    }
}

fn is_non_runtime_precondition_expanded(
    pt: &mut PerThread<'_>,
    provider: &dyn VerifyBodyProvider,
    body: BodyIrRef<'_>,
    expr: ExprId,
    active_stack: &mut SmallVec<[DeclId; 8]>,
) -> bool {
    if expr.is_none() || expr.index() >= body.node_count() {
        return false;
    }
    if is_non_runtime_precondition(pt.fcu, body, expr) {
        return true;
    }
    match body.expr_view(expr) {
        ExprView::Not(inner) => {
            is_non_runtime_precondition_expanded(pt, provider, body, inner, active_stack)
        }
        ExprView::And(l, r) | ExprView::Or(l, r) => {
            is_non_runtime_precondition_expanded(pt, provider, body, l, active_stack)
                && is_non_runtime_precondition_expanded(pt, provider, body, r, active_stack)
        }
        ExprView::Block { statements, result } | ExprView::CallPrep { statements, result }
            if statements.is_empty() && result.is_some() =>
        {
            is_non_runtime_precondition_expanded(pt, provider, body, result, active_stack)
        }
        ExprView::Return(inner)
        | ExprView::Predicate {
            condition: inner, ..
        } => is_non_runtime_precondition_expanded(pt, provider, body, inner, active_stack),
        ExprView::Call { callee, .. } | ExprView::CallSimple { callee, .. } => {
            if active_stack.len() >= 16 {
                return false;
            }
            let Some(decl) = crate::provider::extract_direct_callee_decl(body, callee) else {
                return false;
            };
            if active_stack.contains(&decl) {
                return false;
            }
            if !pt
                .fcu
                .decls
                .meta(decl)
                .is_some_and(|m| m.flags.contains(fcu::DeclFlags::IS_SPEC))
            {
                return false;
            }
            let Ok(Some(spec_arc)) = provider.body_for(pt, VerifyKey::Decl(decl)) else {
                return false;
            };
            active_stack.push(decl);
            let res = is_non_runtime_precondition_expanded(
                pt,
                provider,
                spec_arc.as_ref().as_ref(),
                spec_arc.root,
                active_stack,
            );
            active_stack.pop();
            res
        }
        _ => false,
    }
}

struct FlowBehaviorChecker<'a, 'fcu> {
    pt: &'a mut PerThread<'fcu>,
    unit: AnalUnit,
    file: FileId,
    safety_level: SafetyLevel,
    body: BodyIrRef<'a>,
    provider: &'a dyn VerifyBodyProvider,
    oracle: &'a dyn CalleeOracle,
    calls: &'a [CallsiteBehaviorEntry],
    /// Expression nodes at which `affine_cleanup` schedules an implicit `Drop` execution
    /// (block exit, reassignment overwrite, temporary retirement), used to havoc address-taken
    /// locals in `ArithEnv` after `Drop.drop` may mutate them (Issue 0252).
    drop_exprs: &'a FxHashSet<ExprId>,
    flow_elisions: FlowElisionBitset,
    has_unbounded_loop: bool,
    has_self_recursion: bool,
    has_unproven_self_recursion: bool,
    has_volatile_access: bool,
    saw_unsafe_scope: bool,
    clears_no_trap: bool,
    has_unproven_assume: Option<ExprId>,
    first_error: Option<DiagId>,
    text_active: bool,
    text_origins: Vec<TextOriginSet>,
    text_regions: Vec<TextRegionEntry>,
    /// Locals whose address is taken anywhere in the function (conservatively havoc'd on ptr writes/calls).
    address_taken_locals: FxHashSet<LocalIdx>,
    /// Stack of locals mutated by enclosing `EffectHandle` handler arms; havoc'd at every
    /// `EffectRequest` and call inside the handled computation so stale pre-handler facts never survive.
    active_handler_modified: Vec<SmallVec<[LocalIdx; 4]>>,
    /// Active loop frames for `Break`/`Continue` environment collection.
    loop_stack: Vec<LoopFlowFrame>,
    /// Reachable explicit `Return(val)` paths for `ensures` checking.
    return_paths: Vec<(ArithEnv, ArithVal)>,
    /// Loop `invariant` and `decreases` predicate nodes already discharged by the loop prover.
    proven_predicates: FxHashSet<ExprId>,
    /// When `true`, we are running a read-only inductive probe pass (no diagnostics/side-effects).
    in_probe: bool,
    /// Depth counter for generating fresh non-overlapping loop snapshot `LocalIdx` ranges.
    loop_depth: u32,
    /// Monotonic counter for fresh call-argument / bit-window snapshot locals (`ARG_SNAP_BASE`).
    next_arg_snap: u32,
    /// Parsed function-level `decreases` measures (over parameters) and their entry-snapshot forms.
    self_dec_param_measures: Option<Vec<LinExpr>>,
    self_dec_entry_measures: Option<Vec<LinExpr>>,
}

impl<'a, 'fcu> FlowBehaviorChecker<'a, 'fcu> {
    /// A declaration and its lifted closures share BodyIr indices, but each
    /// callable has its own entry facts, control transfers and proof obligations.
    #[allow(clippy::too_many_arguments)]
    fn for_callable(
        pt: &'a mut PerThread<'fcu>,
        unit: AnalUnit,
        file: FileId,
        safety_level: SafetyLevel,
        body: BodyIrRef<'a>,
        provider: &'a dyn VerifyBodyProvider,
        oracle: &'a dyn CalleeOracle,
        calls: &'a [CallsiteBehaviorEntry],
        drop_exprs: &'a FxHashSet<ExprId>,
        root: ExprId,
        text_active: bool,
        params: impl IntoIterator<Item = LocalIdx>,
    ) -> (Self, ArithEnv, FxHashSet<LocalIdx>) {
        let mut text_origins = vec![TextOriginSet::default(); body.locals.len()];
        if text_active {
            for (i, loc) in params.into_iter().enumerate() {
                if let Some(meta) = body.locals.get(loc.index())
                    && type_contains_str(pt.fcu, meta.ty.core)
                {
                    text_origins[loc.index()] = TextOriginSet::param(i as u32);
                }
            }
        }

        // Pre-scan body for address-taken locals and locally defined locals.
        let mut body_modified = FxHashSet::default();
        let mut address_taken_locals = FxHashSet::default();
        let mut body_defined_locals = FxHashSet::default();
        if root.is_some() {
            scan_expr_locals(
                body,
                root,
                &mut body_modified,
                &mut address_taken_locals,
                &mut body_defined_locals,
            );
        }

        // Seed `ArithEnv` from primitive integer type domains (giving `u8..u128`/`usize >= 0`
        //    and exact machine bounds for overflow-free proofs).
        let mut env = ArithEnv::new();
        for (idx, meta) in body.locals.iter().enumerate() {
            if let Some(dom) = primitive_int_domain(pt.fcu, meta.ty.core) {
                env.seed_local_type(LocalIdx::new(idx as u32), dom);
            }
        }

        let checker = Self {
            pt,
            unit,
            file,
            safety_level,
            body,
            provider,
            oracle,
            calls,
            drop_exprs,
            flow_elisions: FlowElisionBitset::new(),
            has_unbounded_loop: false,
            has_self_recursion: false,
            has_unproven_self_recursion: false,
            has_volatile_access: false,
            saw_unsafe_scope: false,
            clears_no_trap: false,
            has_unproven_assume: None,
            first_error: None,
            text_active,
            text_origins,
            text_regions: Vec::new(),
            address_taken_locals,
            active_handler_modified: Vec::new(),
            loop_stack: Vec::new(),
            return_paths: Vec::new(),
            proven_predicates: FxHashSet::default(),
            in_probe: false,
            loop_depth: 0,
            next_arg_snap: 0,
            self_dec_param_measures: None,
            self_dec_entry_measures: None,
        };

        (checker, env, body_defined_locals)
    }

    fn walk_closure(
        &mut self,
        env: &mut ArithEnv,
        expr: ExprId,
        body: ExprId,
        parameters: body_ir::LocalSlice<'_>,
        captures: body_ir::CapturesSlice<'_>,
    ) {
        let mut origins = SmallVec::<[(LocalIdx, TextOriginSet); 2]>::new();
        for cap in captures.iter() {
            let init = self.walk_expr(env, cap.initializer);
            if self.text_active && !self.in_probe {
                origins.push((cap.binding, init.text));
            }
        }
        if self.in_probe {
            return;
        }

        let (mut closure, mut entry, _) = FlowBehaviorChecker::for_callable(
            self.pt,
            self.unit,
            self.file,
            self.safety_level,
            self.body,
            self.provider,
            self.oracle,
            self.calls,
            self.drop_exprs,
            body,
            self.text_active,
            parameters.iter(),
        );
        for (loc, origin) in origins {
            if let Some(slot) = closure.text_origins.get_mut(loc.index()) {
                *slot = origin;
            }
        }
        let tail = closure.walk_expr(&mut entry, body);
        if !entry.is_unreachable() {
            closure.check_text_return(&tail.text, body);
        }
        if let Some(assume) = closure.has_unproven_assume
            && crate::memory_effects::is_pure_callable_type(
                closure.pt.fcu,
                closure.body.ty(expr).core,
            )
        {
            closure.emit_error(
                assume,
                diag_code::PURE_VIOLATION,
                "pure closure cannot contain unproven `assumes` predicate (P4)",
            );
        }

        // Keep lexical safety obligations and per-expression lowering proofs.
        // No return, loop edge or invocation behavior escapes into construction.
        self.first_error = self.first_error.or(closure.first_error);
        self.saw_unsafe_scope |= closure.saw_unsafe_scope;
        self.flow_elisions.union_with(&closure.flow_elisions);
    }

    fn emit_drop_effect_error(
        &mut self,
        code: u32,
        origin: crate::affine_cleanup::DropEffectOrigin,
        effect: &str,
    ) {
        let ty = crate::memory_effects::format_type_short_inner(self.pt.fcu, origin.ty, 0);
        let target = origin
            .site
            .and_then(|(idx, _)| self.body.locals.get(idx.index()))
            .and_then(|meta| meta.name.get())
            .map(|sym| self.pt.fcu.pool.sym_str(sym))
            .filter(|name| !name.is_empty() && !name.starts_with("__"))
            .map(|name| format!("local `{name}`"))
            .unwrap_or_else(|| "a value".to_string());
        let expr = origin.site.map_or(self.body.root, |(_, expr)| expr);
        self.emit_error(
            expr,
            code,
            format!("implicit `Drop` of {target} of type `{ty}` {effect}"),
        );
    }

    fn emit_error_with_notes(
        &mut self,
        expr: ExprId,
        code: u32,
        msg: impl Into<String>,
        notes: Vec<fcu::DiagNote>,
    ) -> DiagId {
        if self.in_probe {
            return DiagId(u32::MAX - 1);
        }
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

    fn havoc_address_taken(&self, env: &mut ArithEnv) {
        for &loc in &self.address_taken_locals {
            env.havoc_local(loc);
        }
    }

    fn havoc_active_handler_locals(&self, env: &mut ArithEnv) {
        for frame in &self.active_handler_modified {
            for &loc in frame {
                env.havoc_local(loc);
            }
        }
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
        if self.in_probe {
            return;
        }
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
        if self.in_probe {
            return;
        }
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
        if self.in_probe {
            return;
        }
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
        if self.in_probe || ptr_expr.is_none() || ptr_expr.index() >= self.body.node_count() {
            return;
        }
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
        if self.in_probe {
            return;
        }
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

    fn alloc_arg_snap(&mut self) -> LocalIdx {
        let idx = self.next_arg_snap;
        self.next_arg_snap = self.next_arg_snap.wrapping_add(1);
        LocalIdx(ARG_SNAP_BASE.wrapping_add(idx & 0x0FFF_FFFF))
    }

    fn snapshot_evaluated_arg(
        &mut self,
        env: &mut ArithEnv,
        arg_expr: ExprId,
        walk_res: &WalkResult,
    ) -> LocalIdx {
        let arg_val = if expr_is_pure_arith(self.body, arg_expr) {
            eval_expr_arith(
                self.pt.fcu,
                self.body,
                env,
                arg_expr,
                EvalMode::RuntimeChecked,
            )
        } else {
            walk_res.arith.clone()
        };
        let snap = self.alloc_arg_snap();
        if arg_expr.is_some()
            && arg_expr.index() < self.body.node_count()
            && let Some(dom) = primitive_int_domain(self.pt.fcu, self.body.ty(arg_expr).core)
        {
            env.seed_local_type(snap, dom);
        }
        env.assign_val(snap, &arg_val);
        snap
    }

    /// Issue 0140: verify callee runtime `requires` preconditions at direct call sites
    /// (`docs/program-verification/safety.md:71-75`).
    ///
    /// - Statically false preconditions (`Some(false)`) emit `E7504` in BOTH `verified` and `safe`
    ///   callers (and clear `NO_TRAP_OR_UNWIND`).
    /// - Unproven preconditions (`None`) emit `E7504` in `verified` callers and clear
    ///   `NO_TRAP_OR_UNWIND` in `safe` callers (which rely on runtime precondition guards).
    fn check_callee_preconditions(
        &mut self,
        env: &ArithEnv,
        call_expr: ExprId,
        callee_decl: DeclId,
        arg_snaps: &[LocalIdx],
    ) {
        if self.in_probe || env.is_unreachable() {
            return;
        }
        if callee_decl == self.body.header.decl {
            self.check_callee_body_preconditions(env, call_expr, callee_decl, self.body, arg_snaps);
            return;
        }
        let contract = self.provider.resolve_contract(self.pt, callee_decl);
        let has_contract_pre = contract.is_some_and(|c| !c.preconditions.is_empty());
        let has_live_body = self.pt.fcu.decls.bodies.get(callee_decl.0).is_live();
        if !has_contract_pre && !has_live_body {
            return;
        }
        match self
            .provider
            .body_for(self.pt, VerifyKey::Decl(callee_decl))
        {
            Ok(Some(callee_body_arc)) => {
                self.check_callee_body_preconditions(
                    env,
                    call_expr,
                    callee_decl,
                    (*callee_body_arc).as_ref(),
                    arg_snaps,
                );
            }
            Ok(None) | Err(_) => {
                if !has_contract_pre {
                    return;
                }
                let pre_count = contract
                    .map(|c| self.pt.fcu.pool.extra_slice(c.preconditions).len())
                    .unwrap_or(0);
                let non_runtime_count = self
                    .provider
                    .resolve_decl_sig(self.pt, callee_decl)
                    .map(|s| {
                        SignatureGuarantee::decode(
                            self.pt.fcu.pool.extra_slice(s.result_guarantees),
                        )
                        .filter(|g| {
                            matches!(
                                g,
                                SignatureGuarantee::Separated(..)
                                    | SignatureGuarantee::SeparatedCarried(..)
                                    | SignatureGuarantee::Repeatable(..)
                                    | SignatureGuarantee::NonescapingArgs(..)
                                    | SignatureGuarantee::ReturnsOnly(..)
                                    | SignatureGuarantee::SubView(..)
                                    | SignatureGuarantee::SubViewRoot(..)
                                    | SignatureGuarantee::ReachStatic(..)
                                    | SignatureGuarantee::ReachSubset(..)
                                    | SignatureGuarantee::GhostWritable(..)
                                    | SignatureGuarantee::GhostReadOnly(..)
                                    | SignatureGuarantee::GhostAlignment(..)
                            )
                        })
                        .count()
                    })
                    .unwrap_or(0);
                if pre_count > non_runtime_count {
                    self.clears_no_trap = true;
                    if self.safety_level == SafetyLevel::Verified {
                        let callee_name = self
                            .pt
                            .fcu
                            .decls
                            .meta(callee_decl)
                            .map(|m| self.pt.fcu.pool.sym_str(m.name).to_string())
                            .unwrap_or_else(|| format!("fn#{}", callee_decl.0));
                        self.emit_error(
                            call_expr,
                            diag_code::UNPROVEN_PREDICATE,
                            format!(
                                "verified function cannot statically prove callee precondition (`requires`) for `{callee_name}`"
                            ),
                        );
                    }
                }
            }
        }
    }

    fn check_callee_body_preconditions(
        &mut self,
        env: &ArithEnv,
        call_expr: ExprId,
        callee_decl: DeclId,
        callee_body: BodyIrRef<'_>,
        arg_snaps: &[LocalIdx],
    ) {
        if callee_body.contracts.preconditions.is_empty() {
            return;
        }
        let mut conjuncts = Vec::new();
        for pre in callee_body
            .contracts
            .preconditions_slice(callee_body.extra)
            .iter()
        {
            flatten_and_conjuncts(callee_body, pre, &mut conjuncts);
        }
        let mut active_stack = SmallVec::new();
        conjuncts.retain(|&c| {
            !is_non_runtime_precondition_expanded(
                self.pt,
                self.provider,
                callee_body,
                c,
                &mut active_stack,
            )
        });
        if conjuncts.is_empty() {
            return;
        }

        let mut eval_env = env.clone();
        let callee_param_count =
            (callee_body.header.param_count as usize).min(callee_body.locals.len());
        for i in 0..callee_param_count {
            let synth_loc = LocalIdx(CALLEE_PARAM_BASE + i as u32);
            if let Some(dom) = primitive_int_domain(self.pt.fcu, callee_body.locals[i].ty.core) {
                eval_env.seed_local_type(synth_loc, dom);
            }
            if let Some(&snap) = arg_snaps.get(i) {
                let arg_val = env.snapshot_val(snap);
                eval_env.assign_val(synth_loc, &arg_val);
            }
        }

        let callee_name = self
            .pt
            .fcu
            .decls
            .meta(callee_decl)
            .map(|m| self.pt.fcu.pool.sym_str(m.name).to_string())
            .unwrap_or_else(|| format!("fn#{}", callee_decl.0));

        for conj in conjuncts {
            let mut active = SmallVec::new();
            self.check_precondition_expr_expanded(
                &eval_env,
                call_expr,
                &callee_name,
                callee_body,
                conj,
                CALLEE_PARAM_BASE,
                &mut active,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_precondition_expr_expanded(
        &mut self,
        eval_env: &ArithEnv,
        call_expr: ExprId,
        callee_name: &str,
        pred_body: BodyIrRef<'_>,
        expr: ExprId,
        param_base: u32,
        active_stack: &mut SmallVec<[DeclId; 8]>,
    ) {
        if expr.is_none() || expr.index() >= pred_body.node_count() {
            return;
        }
        let mut conjuncts = Vec::new();
        flatten_and_conjuncts(pred_body, expr, &mut conjuncts);
        for conj in conjuncts {
            if is_non_runtime_precondition_expanded(
                self.pt,
                self.provider,
                pred_body,
                conj,
                active_stack,
            ) {
                continue;
            }
            // Recursively expand user/library `spec fn(...) -> bool` calls in `requires`/`refines`
            // so runtime arithmetic conjuncts inside a `spec fn -> bool` are checked soundly!
            let spec_call_info: Option<(DeclId, SmallVec<[ExprId; 4]>)> =
                match pred_body.expr_view(conj) {
                    ExprView::CallSimple { callee, arguments } => {
                        crate::provider::extract_direct_callee_decl(pred_body, callee)
                            .map(|d| (d, arguments.iter().collect()))
                    }
                    ExprView::Call {
                        callee, arguments, ..
                    } => crate::provider::extract_direct_callee_decl(pred_body, callee)
                        .map(|d| (d, arguments.iter().map(|a| a.value).collect())),
                    _ => None,
                };
            if let Some((spec_decl, args)) = spec_call_info
                && active_stack.len() < 16
                && !active_stack.contains(&spec_decl)
                && self
                    .pt
                    .fcu
                    .decls
                    .meta(spec_decl)
                    .is_some_and(|m| m.flags.contains(fcu::DeclFlags::IS_SPEC))
                && let Ok(Some(spec_arc)) =
                    self.provider.body_for(self.pt, VerifyKey::Decl(spec_decl))
            {
                let spec_body = spec_arc.as_ref().as_ref();
                let next_base = param_base.wrapping_add(128);
                let mut child_env = eval_env.clone();
                let spec_param_count =
                    (spec_body.header.param_count as usize).min(spec_body.locals.len());
                for i in 0..spec_param_count {
                    let synth_loc = LocalIdx(next_base + i as u32);
                    if let Some(dom) =
                        primitive_int_domain(self.pt.fcu, spec_body.locals[i].ty.core)
                    {
                        child_env.seed_local_type(synth_loc, dom);
                    }
                    if let Some(&arg_e) = args.get(i) {
                        match pred_body.expr_view(arg_e) {
                            ExprView::Local(l) => {
                                let v =
                                    eval_env.snapshot_val(LocalIdx(l.0.wrapping_add(param_base)));
                                child_env.assign_val(synth_loc, &v);
                            }
                            ExprView::LitI64(c) => {
                                child_env.assign_val(synth_loc, &ArithVal::constant_int(c as i128));
                            }
                            ExprView::LitU64(c) => {
                                child_env.assign_val(synth_loc, &ArithVal::constant_int(c as i128));
                            }
                            ExprView::LitBool(b) => {
                                child_env.assign_val(synth_loc, &ArithVal::constant_bool(b));
                            }
                            _ => {}
                        }
                    }
                }
                active_stack.push(spec_decl);
                self.check_precondition_expr_expanded(
                    &child_env,
                    call_expr,
                    callee_name,
                    spec_body,
                    spec_body.root,
                    next_base,
                    active_stack,
                );
                active_stack.pop();
                continue;
            }
            match eval_bool_predicate_mapped(self.pt.fcu, pred_body, eval_env, conj, param_base) {
                Some(true) => {}
                Some(false) => {
                    self.clears_no_trap = true;
                    self.emit_error(
                        call_expr,
                        diag_code::UNPROVEN_PREDICATE,
                        format!(
                            "call to `{callee_name}` statically violates callee precondition (`requires`)"
                        ),
                    );
                }
                None => {
                    self.clears_no_trap = true;
                    if self.safety_level == SafetyLevel::Verified {
                        self.emit_error(
                            call_expr,
                            diag_code::UNPROVEN_PREDICATE,
                            format!(
                                "verified function cannot statically prove callee precondition (`requires`) for `{callee_name}`"
                            ),
                        );
                    }
                }
            }
        }
    }

    /// Check whether a direct self-recursive call satisfies the function's `decreases` measure
    /// (both well-foundedness `M_entry >= 0` and strict lexicographic decrease `M_call < M_entry`
    /// with overflow-free call arguments).
    fn check_direct_self_call(&mut self, env: &ArithEnv, arg_snaps: &[LocalIdx]) {
        if self.in_probe {
            return;
        }
        self.has_self_recursion = true;
        if env.is_unreachable() {
            return;
        }
        let (Some(param_measures), Some(entry_measures)) = (
            self.self_dec_param_measures.as_ref(),
            self.self_dec_entry_measures.as_ref(),
        ) else {
            self.has_unproven_self_recursion = true;
            return;
        };

        // 1. Entry measure must be well-founded (non-negative in `Z`) at this recursive call site.
        if !prove_measures_well_founded(env, entry_measures) {
            self.has_unproven_self_recursion = true;
            return;
        }

        // 2. Build parameter substitution `param_i -> LinExpr(snap_i)` from frozen per-arg snapshots
        //    captured when each argument finished evaluating (Issue 0298).
        let mut subst: FxHashMap<LocalIdx, LinExpr> = FxHashMap::default();
        for m in param_measures {
            for p_loc in m.used_locals() {
                if subst.contains_key(&p_loc) {
                    continue;
                }
                let Some(&snap) = arg_snaps.get(p_loc.index()) else {
                    self.has_unproven_self_recursion = true;
                    return;
                };
                subst.insert(p_loc, LinExpr::var(snap));
            }
        }

        // 3. Substitute arguments into `param_measures` and prove strict lexicographic decrease.
        let mut call_measures = Vec::with_capacity(param_measures.len());
        for m in param_measures {
            let Some(cm) = m.substitute(&subst) else {
                self.has_unproven_self_recursion = true;
                return;
            };
            call_measures.push(cm);
        }
        if !prove_lex_strict_decrease(env, entry_measures, &call_measures) {
            self.has_unproven_self_recursion = true;
        }
    }

    /// Run a read-only probe walk of a slice of statements inside a loop to collect all
    /// reachable back-edge environments (`Continue(identity)` + fallthrough).
    fn probe_loop_back_edges(
        &mut self,
        identity: LocalIdx,
        start_env: ArithEnv,
        stmts: &[ExprId],
    ) -> Vec<ArithEnv> {
        let saved_probe = self.in_probe;
        let saved_text_active = self.text_active;
        self.in_probe = true;
        self.text_active = false;

        // Candidate invariants and synthetic snapshot locals are private to
        // this probe. Only a real walk may write to enclosing real loop frames.
        let real_loops = std::mem::take(&mut self.loop_stack);
        self.loop_stack.push(LoopFlowFrame::new(identity));

        let mut env = start_env;
        for &s in stmts {
            if env.is_unreachable() {
                break;
            }
            self.walk_expr(&mut env, s);
        }

        let mut back_edges = Vec::new();
        if let Some(frame) = self.loop_stack.pop() {
            back_edges.extend(frame.continue_envs);
        }
        if !env.is_unreachable() {
            back_edges.push(env);
        }

        self.loop_stack = real_loops;
        self.in_probe = saved_probe;
        self.text_active = saved_text_active;
        back_edges
    }

    fn walk_pattern_exprs(&mut self, env: &mut ArithEnv, pat: PatId) {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return;
        }
        match self.body.pat_view(pat) {
            PatView::Guard { pattern, condition } => {
                self.walk_pattern_exprs(env, pattern);
                self.walk_expr(env, condition);
            }
            PatView::Then { first, value, next } => {
                self.walk_pattern_exprs(env, first);
                self.walk_expr(env, value);
                self.walk_pattern_exprs(env, next);
            }
            PatView::Binding { inner, .. } | PatView::Observe { inner, .. } => {
                if inner.is_some() {
                    self.walk_pattern_exprs(env, inner);
                }
            }
            PatView::OptionalPresent(inner)
            | PatView::ErrorResult { inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                self.walk_pattern_exprs(env, inner);
            }
            PatView::Variant { fields, .. }
            | PatView::Record { fields, .. }
            | PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            }
            | PatView::Or(fields) => {
                for f in fields.iter() {
                    self.walk_pattern_exprs(env, f);
                }
            }
            PatView::AnonRecord(fields) => {
                for (_, p) in fields.iter() {
                    self.walk_pattern_exprs(env, p);
                }
            }
            _ => {}
        }
    }

    /// Soundly verify a loop's invariants (Houdini inductive subset) and well-founded `decreases`
    /// termination measure, then perform the single real walk over `loop_body`.
    fn verify_loop(
        &mut self,
        env: &mut ArithEnv,
        identity: LocalIdx,
        loop_body: ExprId,
    ) -> WalkResult {
        // 1. Pre-scan locals modified inside this loop body.
        let mut modified_locals = FxHashSet::default();
        let mut loop_addr_taken = FxHashSet::default();
        let mut loop_defined = FxHashSet::default();
        scan_expr_locals(
            self.body,
            loop_body,
            &mut modified_locals,
            &mut loop_addr_taken,
            &mut loop_defined,
        );
        let mut havoc_env = env.clone();
        for &loc in &modified_locals {
            havoc_env.havoc_local(loc);
        }
        for &loc in &self.address_taken_locals {
            havoc_env.havoc_local(loc);
        }

        if self.in_probe {
            // One arbitrary iteration covers exits from any visit. Walk it
            // without trying to prove the inner loop recursively, retaining
            // labelled exits to outer frames and only joining local breaks.
            return self.walk_loop_iteration(env, identity, loop_body, havoc_env);
        }

        let header = inspect_loop_header(self.body, identity, loop_body);
        let entry_env = env.clone();

        // 2. Inductive Houdini verification for top-level `invariant` clauses.
        //    - Header invariants hold at `entry_env` AND at every back-edge (valid on loop exit too!).
        //    - Body invariants hold at `entry_env + continue_cond` AND at every `back_edge + continue_cond`.
        let mut active_header_invs: Vec<(ExprId, ExprId)> = header
            .invariants
            .iter()
            .copied()
            .filter(|&(_, cond)| {
                eval_bool_predicate(self.pt.fcu, self.body, &entry_env, cond) == Some(true)
            })
            .collect();

        if !active_header_invs.is_empty() {
            let max_rounds = active_header_invs.len() + 1;
            for _ in 0..max_rounds {
                let mut test_env = havoc_env.clone();
                for &(_, cond) in &active_header_invs {
                    refine_env_with_expr(self.pt.fcu, self.body, &mut test_env, cond, true);
                }
                let back_edges = self.probe_loop_back_edges(identity, test_env, &header.stmts);
                let prev_len = active_header_invs.len();
                active_header_invs.retain(|&(_, cond)| {
                    back_edges.iter().all(|be| {
                        eval_bool_predicate(self.pt.fcu, self.body, be, cond) == Some(true)
                    })
                });
                if active_header_invs.len() == prev_len {
                    break;
                }
            }
        }
        for &(pred_e, _) in &active_header_invs {
            self.proven_predicates.insert(pred_e);
        }

        // Body-only invariants (not already proven as header invariants, when a leading guard exists).
        let mut active_body_invs: Vec<(ExprId, ExprId)> = Vec::new();
        if let Some((guard_cond, cont_truth)) = header.leading_guard {
            let mut guarded_entry = entry_env.clone();
            refine_env_with_expr(
                self.pt.fcu,
                self.body,
                &mut guarded_entry,
                guard_cond,
                cont_truth,
            );
            active_body_invs = header
                .invariants
                .iter()
                .copied()
                .filter(|&(pe, cond)| {
                    !self.proven_predicates.contains(&pe)
                        && eval_bool_predicate(self.pt.fcu, self.body, &guarded_entry, cond)
                            == Some(true)
                })
                .collect();
            if !active_body_invs.is_empty() {
                let max_rounds = active_body_invs.len() + 1;
                for _ in 0..max_rounds {
                    let mut test_env = havoc_env.clone();
                    for &(_, cond) in &active_header_invs {
                        refine_env_with_expr(self.pt.fcu, self.body, &mut test_env, cond, true);
                    }
                    refine_env_with_expr(
                        self.pt.fcu,
                        self.body,
                        &mut test_env,
                        guard_cond,
                        cont_truth,
                    );
                    for &(_, cond) in &active_body_invs {
                        refine_env_with_expr(self.pt.fcu, self.body, &mut test_env, cond, true);
                    }
                    let back_edges = self.probe_loop_back_edges(identity, test_env, &header.stmts);
                    let prev_len = active_body_invs.len();
                    active_body_invs.retain(|&(_, cond)| {
                        back_edges.iter().all(|be| {
                            let mut be_g = be.clone();
                            refine_env_with_expr(
                                self.pt.fcu,
                                self.body,
                                &mut be_g,
                                guard_cond,
                                cont_truth,
                            );
                            eval_bool_predicate(self.pt.fcu, self.body, &be_g, cond) == Some(true)
                        })
                    });
                    if active_body_invs.len() == prev_len {
                        break;
                    }
                }
                for &(pred_e, _) in &active_body_invs {
                    self.proven_predicates.insert(pred_e);
                }
            }
        }

        // 3. Sound well-founded `decreases` termination proof across every reachable back-edge.
        let mut loop_proven_terminates = false;
        if let Some((dec_pred_e, dec_measure_e, _dec_stmt_idx)) = header.decreases {
            let mut dec_env = havoc_env.clone();
            for &(_, cond) in &active_header_invs {
                refine_env_with_expr(self.pt.fcu, self.body, &mut dec_env, cond, true);
            }
            if let Some((guard_cond, cont_truth)) = header.leading_guard {
                refine_env_with_expr(self.pt.fcu, self.body, &mut dec_env, guard_cond, cont_truth);
            }
            for &(_, cond) in &active_body_invs {
                refine_env_with_expr(self.pt.fcu, self.body, &mut dec_env, cond, true);
            }

            if let Some(after_measures) = extract_decreases_measures(
                self.pt.fcu,
                self.body,
                &dec_env,
                dec_measure_e,
                &self.address_taken_locals,
            ) {
                // Bind immutable ghost snapshots for every local mentioned in `after_measures`.
                let snap_base = LOOP_SNAP_BASE + self.loop_depth.saturating_mul(LOOP_SNAP_STRIDE);
                let mut rename: FxHashMap<LocalIdx, LocalIdx> = FxHashMap::default();
                let mut next_snap = 0u32;
                let mut snap_ok = true;
                for m in &after_measures {
                    for loc in m.used_locals() {
                        if !rename.contains_key(&loc) {
                            if next_snap >= LOOP_SNAP_STRIDE {
                                snap_ok = false;
                                break;
                            }
                            let snap = LocalIdx(snap_base + next_snap);
                            next_snap += 1;
                            dec_env.bind_snapshot(snap, loc);
                            rename.insert(loc, snap);
                        }
                    }
                }
                let before_measures: Option<Vec<LinExpr>> = if snap_ok {
                    after_measures
                        .iter()
                        .map(|m| m.rename_locals(&rename))
                        .collect()
                } else {
                    None
                };

                if let Some(before_measures) = before_measures {
                    // Probe the entire loop body starting right after the pure leading guard
                    // (never skipping prefix statements before `decreases`) so EVERY reachable
                    // back-edge to the loop header is verified against `before_measures`.
                    let body_stmts = if header.start_idx < header.stmts.len() {
                        &header.stmts[header.start_idx..]
                    } else {
                        &[]
                    };
                    let back_edges = self.probe_loop_back_edges(identity, dec_env, body_stmts);
                    // On EVERY reachable back-edge `be`:
                    //   (a) iteration-start measure `before_measures >= 0` (well-founded in `N`), AND
                    //   (b) `after_measures <_{lex} before_measures` in mathematical `Z`!
                    let all_ok = back_edges.iter().all(|be| {
                        prove_measures_well_founded(be, &before_measures)
                            && prove_lex_strict_decrease(be, &before_measures, &after_measures)
                    });
                    if all_ok {
                        loop_proven_terminates = true;
                        self.proven_predicates.insert(dec_pred_e);
                    }
                }
            }
        }

        if !loop_proven_terminates {
            self.has_unbounded_loop = true;
        }

        // 4. Real single-pass walk of `loop_body` with proven header invariants active.
        let mut body_env = havoc_env;
        for &(_, cond) in &active_header_invs {
            refine_env_with_expr(self.pt.fcu, self.body, &mut body_env, cond, true);
        }

        self.walk_loop_iteration(env, identity, loop_body, body_env)
    }

    fn walk_loop_iteration(
        &mut self,
        env: &mut ArithEnv,
        identity: LocalIdx,
        loop_body: ExprId,
        mut body_env: ArithEnv,
    ) -> WalkResult {
        let entry_text = if self.text_active {
            self.text_origins.clone()
        } else {
            Vec::new()
        };
        self.loop_depth = self.loop_depth.saturating_add(1);
        self.loop_stack.push(LoopFlowFrame::new(identity));

        self.walk_expr(&mut body_env, loop_body);

        let frame = self.loop_stack.pop();
        self.loop_depth = self.loop_depth.saturating_sub(1);

        if self.text_active {
            join_text_origin_slots(&mut self.text_origins, &entry_text);
            if let Some(ref f) = frame {
                for b_slots in &f.break_text_origins {
                    join_text_origin_slots(&mut self.text_origins, b_slots);
                }
                for c_slots in &f.continue_text_origins {
                    join_text_origin_slots(&mut self.text_origins, c_slots);
                }
            }
        }

        // 5. Post-loop environment is the sound join of all reachable `Break(identity)` paths.
        if let Some(f) = frame
            && !f.break_envs.is_empty()
        {
            let mut post_env = ArithEnv::unreachable_env();
            for be in &f.break_envs {
                post_env.join_with(be);
            }
            *env = post_env;
        } else {
            // No reachable break out of this loop -> code after loop is unreachable.
            env.mark_unreachable();
        }

        WalkResult::empty()
    }

    fn walk_bit_selections(
        &mut self,
        env: &mut ArithEnv,
        expr: ExprId,
        storage: TermId,
        selections: impl Iterator<Item = body_ir::BitSelection>,
    ) {
        let mut width = match self.pt.fcu.pool.view(storage) {
            TermData::Primitive(Primitive::BitVec(w)) => w,
            _ => 0,
        };
        let mut all_proven = true;
        for selection in selections {
            let proven = match selection {
                body_ir::BitSelection::Static { start, end } => {
                    width = end.saturating_sub(start);
                    continue;
                }
                body_ir::BitSelection::Index(idx) => {
                    let res = self.walk_expr(env, idx);
                    let val = if expr_is_pure_arith(self.body, idx) {
                        eval_expr_arith(self.pt.fcu, self.body, env, idx, EvalMode::RuntimeChecked)
                    } else {
                        res.arith
                    };
                    let ok = val.interval.lo >= Bound::Finite(0)
                        && val.interval.hi < Bound::Finite(width as i128);
                    width = 1;
                    ok
                }
                body_ir::BitSelection::Window {
                    start,
                    end,
                    width: len,
                } => {
                    let start_res = self.walk_expr(env, start);
                    let lo_snap = self.snapshot_evaluated_arg(env, start, &start_res);
                    let end_res = self.walk_expr(env, end);
                    let hi = if expr_is_pure_arith(self.body, end) {
                        eval_expr_arith(self.pt.fcu, self.body, env, end, EvalMode::RuntimeChecked)
                    } else {
                        end_res.arith
                    };
                    let lo_iv = env.interval_of(lo_snap);
                    let distance = hi
                        .lin
                        .as_ref()
                        .and_then(|h| h.sub(&LinExpr::var(lo_snap)))
                        .and_then(|d| env.eval_lin_interval(&d).as_exact())
                        .or_else(|| {
                            hi.interval
                                .as_exact()
                                .zip(lo_iv.as_exact())
                                .and_then(|(h, l)| h.checked_sub(l))
                        });
                    env.forget_snapshot(lo_snap);
                    let ok = lo_iv.lo >= Bound::Finite(0)
                        && hi.interval.hi <= Bound::Finite(width as i128)
                        && distance == Some(len as i128);
                    width = len;
                    ok
                }
            };
            all_proven &= proven;
            if !proven && !self.in_probe && !env.is_unreachable() {
                self.clears_no_trap = true;
                if self.safety_level == SafetyLevel::Verified {
                    self.emit_error(
                        expr,
                        diag_code::UNPROVEN_PREDICATE,
                        "verified bit selection requires proven bounds and width",
                    );
                }
            }
        }
        if all_proven && !self.in_probe && !env.is_unreachable() {
            self.flow_elisions.set(expr.0);
        }
    }

    fn walk_expr(&mut self, env: &mut ArithEnv, expr: ExprId) -> WalkResult {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return WalkResult::empty();
        }
        let expr_dom =
            primitive_int_domain(self.pt.fcu, self.body.ty(expr).core).unwrap_or(Interval::TOP);

        let res = match self.body.expr_view(expr) {
            ExprView::LitStr(_) => {
                let text = if self.text_active {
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
                };
                WalkResult {
                    text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::Local(l) => {
                let text = if self.text_active {
                    self.text_origins
                        .get(l.index())
                        .cloned()
                        .unwrap_or_default()
                } else {
                    TextOriginSet::default()
                };
                let arith =
                    eval_expr_arith(self.pt.fcu, self.body, env, expr, EvalMode::RuntimeChecked);
                WalkResult { text, arith }
            }

            ExprView::LitBool(_) | ExprView::LitI64(_) | ExprView::LitU64(_) => WalkResult {
                text: TextOriginSet::default(),
                arith: eval_expr_arith(self.pt.fcu, self.body, env, expr, EvalMode::RuntimeChecked),
            },

            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                for s in statements.iter() {
                    self.walk_expr(env, s);
                }
                if result.is_some() {
                    self.walk_expr(env, result)
                } else {
                    WalkResult::empty()
                }
            }

            ExprView::Let { binding, value } => {
                let res = self.walk_expr(env, value);
                env.assign_val(binding, &res.arith);
                if self.text_active {
                    if let Some(slot) = self.text_origins.get_mut(binding.index()) {
                        if !res.text.is_empty() {
                            *slot = res.text;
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
                WalkResult::empty()
            }

            ExprView::AssignLocal { root, value } => {
                if !self.in_probe
                    && let Some(slot) = self.body.locals.get(root.index())
                    && self.type_is_volatile_whole(slot.ty.core)
                {
                    self.has_volatile_access = true;
                }
                self.check_volatile_whole_expr(value);
                let res = self.walk_expr(env, value);
                env.assign_val(root, &res.arith);
                if self.text_active {
                    if let Some(slot) = self.text_origins.get_mut(root.index()) {
                        *slot = res.text;
                    }
                }
                WalkResult::empty()
            }

            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond_res = self.walk_expr(env, condition);
                let mut then_env = env.clone();
                let mut else_env = env.clone();
                let pure_cond = expr_is_pure_arith(self.body, condition);
                if cond_res.arith.bool_val == Some(false) {
                    then_env.mark_unreachable();
                } else if pure_cond {
                    refine_env_with_expr(self.pt.fcu, self.body, &mut then_env, condition, true);
                }
                if cond_res.arith.bool_val == Some(true) {
                    else_env.mark_unreachable();
                } else if pure_cond {
                    refine_env_with_expr(self.pt.fcu, self.body, &mut else_env, condition, false);
                }

                let base_text = if self.text_active {
                    self.text_origins.clone()
                } else {
                    Vec::new()
                };

                let then_res = self.walk_expr(&mut then_env, then_branch);
                let then_text = if self.text_active {
                    std::mem::replace(&mut self.text_origins, base_text.clone())
                } else {
                    Vec::new()
                };

                let else_res = if else_branch.is_some() {
                    self.walk_expr(&mut else_env, else_branch)
                } else {
                    WalkResult::empty()
                };
                if self.text_active {
                    join_text_origin_slots(&mut self.text_origins, &then_text);
                }

                let arith = match (then_env.is_unreachable(), else_env.is_unreachable()) {
                    (true, false) => else_res.arith,
                    (false, true) => then_res.arith,
                    (false, false) => join_arith_vals(&then_res.arith, &else_res.arith),
                    (true, true) => ArithVal::unknown_with_domain(expr_dom),
                };

                then_env.join_with(&else_env);
                *env = then_env;

                let mut merged_origin = then_res.text;
                merged_origin.join(&else_res.text);
                WalkResult {
                    text: merged_origin,
                    arith,
                }
            }

            ExprView::Match {
                value, arms_raw, ..
            } => {
                self.walk_expr(env, value);
                let arms: Vec<_> = ExprView::match_arms(arms_raw).collect();
                let mut fallthrough_env = env.clone();
                let mut fallthrough_text = if self.text_active {
                    self.text_origins.clone()
                } else {
                    Vec::new()
                };
                let mut merged_env = ArithEnv::unreachable_env();
                let mut merged_arith: Option<ArithVal> = None;
                let mut merged_text_slots: Option<Vec<TextOriginSet>> = None;
                let mut text_res = TextOriginSet::default();
                for arm in arms {
                    if fallthrough_env.is_unreachable() {
                        break;
                    }
                    let has_pat_expr = pattern_has_embedded_expr(self.body, arm.pattern);
                    let pat_irrefutable =
                        !has_pat_expr && pattern_is_irrefutable(self.body, arm.pattern);
                    let mut arm_env = fallthrough_env.clone();
                    if self.text_active {
                        self.text_origins = fallthrough_text.clone();
                    }
                    if has_pat_expr {
                        self.walk_pattern_exprs(&mut arm_env, arm.pattern);
                    }
                    if arm.guard.is_some() {
                        let guard_res = self.walk_expr(&mut arm_env, arm.guard);
                        let pure_guard = expr_is_pure_arith(self.body, arm.guard);
                        // Issue 0076: if `arm.guard` evaluates to `false`, every mutation and
                        // side effect performed by `arm.guard` (or embedded pattern expressions)
                        // has ALREADY occurred before arm `i + 1` is tested; propagate
                        // `guard_false_env` into `fallthrough_env`!
                        let mut guard_false_env = arm_env.clone();
                        if guard_res.arith.bool_val == Some(true) {
                            guard_false_env.mark_unreachable();
                        } else if pure_guard {
                            refine_env_with_expr(
                                self.pt.fcu,
                                self.body,
                                &mut guard_false_env,
                                arm.guard,
                                false,
                            );
                        }
                        if pat_irrefutable {
                            fallthrough_env = guard_false_env;
                            if self.text_active {
                                fallthrough_text = self.text_origins.clone();
                            }
                        } else if !guard_false_env.is_unreachable() {
                            fallthrough_env.join_with(&guard_false_env);
                            if self.text_active {
                                join_text_origin_slots(&mut fallthrough_text, &self.text_origins);
                            }
                        }
                        if guard_res.arith.bool_val == Some(false) {
                            arm_env.mark_unreachable();
                        } else if pure_guard {
                            refine_env_with_expr(
                                self.pt.fcu,
                                self.body,
                                &mut arm_env,
                                arm.guard,
                                true,
                            );
                        }
                    } else if has_pat_expr && !arm_env.is_unreachable() {
                        fallthrough_env.join_with(&arm_env);
                        if self.text_active {
                            join_text_origin_slots(&mut fallthrough_text, &self.text_origins);
                        }
                    }
                    let arm_res = self.walk_expr(&mut arm_env, arm.body);
                    text_res.join(&arm_res.text);
                    if self.text_active {
                        if let Some(ref mut acc_slots) = merged_text_slots {
                            join_text_origin_slots(acc_slots, &self.text_origins);
                        } else {
                            merged_text_slots = Some(self.text_origins.clone());
                        }
                    }
                    if !arm_env.is_unreachable() {
                        merged_arith = Some(match merged_arith {
                            Some(prev) => join_arith_vals(&prev, &arm_res.arith),
                            None => arm_res.arith,
                        });
                    }
                    merged_env.join_with(&arm_env);
                }
                if !arms_raw.is_empty() {
                    *env = merged_env;
                }
                if self.text_active
                    && let Some(ms) = merged_text_slots
                {
                    self.text_origins = ms;
                }
                WalkResult {
                    text: text_res,
                    arith: merged_arith.unwrap_or_else(|| ArithVal::unknown_with_domain(expr_dom)),
                }
            }

            ExprView::Loop { identity, body } => self.verify_loop(env, identity, body),

            ExprView::Break(label) => {
                if !env.is_unreachable() {
                    if let Some(frame) = self
                        .loop_stack
                        .iter_mut()
                        .rev()
                        .find(|f| f.identity == label)
                    {
                        frame.break_envs.push(env.clone());
                        if self.text_active {
                            frame.break_text_origins.push(self.text_origins.clone());
                        }
                    }
                }
                env.mark_unreachable();
                WalkResult::empty()
            }

            ExprView::Continue(label) => {
                if !env.is_unreachable() {
                    if let Some(frame) = self
                        .loop_stack
                        .iter_mut()
                        .rev()
                        .find(|f| f.identity == label)
                    {
                        frame.continue_envs.push(env.clone());
                        if self.text_active {
                            frame.continue_text_origins.push(self.text_origins.clone());
                        }
                    }
                }
                env.mark_unreachable();
                WalkResult::empty()
            }

            ExprView::Return(val) => {
                let res = self.walk_expr(env, val);
                if !self.in_probe {
                    self.check_text_return(&res.text, expr);
                    if !env.is_unreachable() {
                        self.return_paths.push((env.clone(), res.arith));
                    }
                }
                env.mark_unreachable();
                WalkResult::empty()
            }

            ExprView::UnsafeScope(inner) => {
                if !self.in_probe {
                    self.saw_unsafe_scope = true;
                }
                self.walk_expr(env, inner)
            }

            ExprView::Predicate {
                kind,
                role,
                condition,
            } => {
                let replayable = expr_is_pure_arith(self.body, condition);
                let assume = role == Some(PredicateRole::Assume);
                let assertion = role == Some(PredicateRole::Assert);
                let requires = matches!(kind, PredicateKind::Require) || assume;
                // Prove an assertion from the incoming facts. Walking the
                // condition still checks its subexpressions, but facts local
                // to that computation cannot leak into the continuation.
                let entry_proof = if assertion && replayable && !self.in_probe {
                    eval_bool_predicate(self.pt.fcu, self.body, env, condition)
                } else {
                    None
                };
                let result = if assertion && !replayable {
                    self.walk_expr(&mut env.clone(), condition)
                } else {
                    self.walk_expr(env, condition)
                };
                if !self.in_probe
                    && (assume || assertion)
                    && !replayable
                    && let Some(write) =
                        predicate_write(self.pt.fcu, self.body, condition, self.calls)
                {
                    let keyword = if assertion { "asserts" } else { "assumes" };
                    self.emit_error(
                        write,
                        diag_code::UNPROVEN_PREDICATE,
                        format!("`{keyword}` must be side-effect free and cannot modify surrounding state"),
                    );
                    self.clears_no_trap = true;
                    return WalkResult::empty();
                }
                if self.in_probe {
                    // During probe passes, do not emit errors or mutate `flow_elisions`;
                    // only refine replayable preconditions and assumptions.
                    if replayable && requires {
                        refine_env_with_expr(self.pt.fcu, self.body, env, condition, true);
                    }
                    return WalkResult::empty();
                }

                if role == Some(PredicateRole::LoopDecreases) {
                    // Always mark elided as a non-boolean metric so `fcu_iir` lowers it as `Discard`.
                    self.flow_elisions.set(expr.0);
                    if !self.proven_predicates.contains(&expr) {
                        self.clears_no_trap = true;
                        if self.safety_level == SafetyLevel::Verified {
                            self.emit_error(
                                expr,
                                diag_code::UNPROVEN_PREDICATE,
                                "verified function `decreases` termination measure cannot be statically proven",
                            );
                        }
                    }
                    return WalkResult::empty();
                }

                let eval = if assertion && replayable {
                    entry_proof
                } else if replayable {
                    eval_bool_predicate(self.pt.fcu, self.body, env, condition)
                } else {
                    result.arith.bool_val
                };
                if role == Some(PredicateRole::Invariant) {
                    if replayable && self.proven_predicates.contains(&expr) {
                        self.flow_elisions.set(expr.0);
                        refine_env_with_expr(self.pt.fcu, self.body, env, condition, true);
                        return WalkResult::empty();
                    }

                    if eval == Some(false) {
                        self.emit_error(
                            expr,
                            diag_code::UNPROVEN_PREDICATE,
                            "loop `invariant` predicate statically evaluates to false",
                        );
                    } else if self.safety_level == SafetyLevel::Verified {
                        self.emit_error(
                            expr,
                            diag_code::UNPROVEN_PREDICATE,
                            "verified function loop `invariant` cannot be statically proven inductively",
                        );
                    }
                    self.clears_no_trap = true;
                    return WalkResult::empty();
                }

                match (kind, role) {
                    (PredicateKind::Require, _) | (_, Some(PredicateRole::Assume)) => {
                        if replayable {
                            refine_env_with_expr(self.pt.fcu, self.body, env, condition, true);
                        }
                        if eval == Some(true) {
                            self.flow_elisions.set(expr.0);
                        } else if role == Some(PredicateRole::Assume) {
                            if self.has_unproven_assume.is_none() {
                                self.has_unproven_assume = Some(expr);
                            }
                            self.clears_no_trap = true;
                        }
                    }
                    (PredicateKind::Check | PredicateKind::Ensure, _) => match eval {
                        Some(true) => {
                            self.flow_elisions.set(expr.0);
                            if replayable {
                                refine_env_with_expr(self.pt.fcu, self.body, env, condition, true);
                            }
                        }
                        Some(false) => {
                            self.emit_error(
                                expr,
                                diag_code::UNPROVEN_PREDICATE,
                                "verification predicate statically evaluates to false",
                            );
                            self.clears_no_trap = true;
                        }
                        None => {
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
                WalkResult::empty()
            }

            ExprView::IntBinary { op, left, right } => {
                let l_res = self.walk_expr(env, left);
                let r_res = self.walk_expr(env, right);
                if !self.in_probe
                    && !env.is_unreachable()
                    && matches!(
                        op,
                        IntegerOp::DivideTrunc
                            | IntegerOp::RemainderTrunc
                            | IntegerOp::WrappingDivideTrunc
                    )
                {
                    let lv = &l_res.arith;
                    let rv = &r_res.arith;
                    let op_ty = if left.is_some() && left.index() < self.body.node_count() {
                        self.body.ty(left).core
                    } else {
                        self.body.ty(expr).core
                    };
                    let signed_min =
                        if matches!(op, IntegerOp::DivideTrunc | IntegerOp::RemainderTrunc) {
                            primitive_int_domain(self.pt.fcu, op_ty).and_then(|dom| match dom.lo {
                                Bound::Finite(min_v) if min_v < 0 => Some(min_v),
                                _ => None,
                            })
                        } else {
                            None
                        };
                    let divisor_nonzero = rv.is_nonzero || rv.interval.is_proven_nonzero();
                    let no_signed_overflow = match signed_min {
                        None => true,
                        Some(min_v) => {
                            rv.is_not_neg_one
                                || rv.interval.is_proven_not_neg_one()
                                || lv.interval.lo > Bound::Finite(min_v)
                        }
                    };
                    if rv.interval.as_exact() == Some(0) {
                        self.emit_error(
                            expr,
                            diag_code::UNPROVEN_DIV_BY_ZERO,
                            "integer division or remainder by constant zero",
                        );
                        self.clears_no_trap = true;
                    } else if !divisor_nonzero {
                        self.clears_no_trap = true;
                        if self.safety_level == SafetyLevel::Verified {
                            self.emit_error(
                                expr,
                                diag_code::UNPROVEN_DIV_BY_ZERO,
                                "verified function integer division or remainder requires a statically proven non-zero divisor",
                            );
                        }
                    } else if !no_signed_overflow {
                        self.clears_no_trap = true;
                        let constant_min_neg1 = signed_min.is_some_and(|min_v| {
                            lv.interval.as_exact() == Some(min_v)
                                && rv.interval.as_exact() == Some(-1)
                        });
                        if constant_min_neg1 {
                            self.emit_error(
                                expr,
                                diag_code::UNPROVEN_DIV_BY_ZERO,
                                "signed integer division or remainder overflows (`MIN / -1` or `MIN % -1`)",
                            );
                        } else if self.safety_level == SafetyLevel::Verified {
                            self.emit_error(
                                expr,
                                diag_code::UNPROVEN_DIV_BY_ZERO,
                                "verified function signed integer division or remainder requires proving either `dividend != MIN` or `divisor != -1`",
                            );
                        }
                    } else {
                        self.flow_elisions.set(expr.0);
                    }
                }
                let arith = if expr_is_pure_arith(self.body, expr) {
                    eval_expr_arith(self.pt.fcu, self.body, env, expr, EvalMode::RuntimeChecked)
                } else {
                    ArithVal::unknown_with_domain(expr_dom)
                };
                WalkResult {
                    text: TextOriginSet::default(),
                    arith,
                }
            }

            ExprView::IntNeg(inner) => {
                self.walk_expr(env, inner);
                let arith = if expr_is_pure_arith(self.body, expr) {
                    eval_expr_arith(self.pt.fcu, self.body, env, expr, EvalMode::RuntimeChecked)
                } else {
                    ArithVal::unknown_with_domain(expr_dom)
                };
                WalkResult {
                    text: TextOriginSet::default(),
                    arith,
                }
            }

            ExprView::Not(inner) => {
                let inner_res = self.walk_expr(env, inner);
                let arith = if expr_is_pure_arith(self.body, expr) {
                    eval_expr_arith(self.pt.fcu, self.body, env, expr, EvalMode::RuntimeChecked)
                } else {
                    ArithVal {
                        interval: Interval::TOP,
                        lin: None,
                        bool_val: inner_res.arith.bool_val.map(|b| !b),
                        is_nonzero: false,
                        is_not_neg_one: false,
                        strict_less_than: None,
                    }
                };
                WalkResult {
                    text: TextOriginSet::default(),
                    arith,
                }
            }

            ExprView::UnaryConv { operand, .. } => {
                let inner = self.walk_expr(env, operand);
                WalkResult {
                    text: inner.text,
                    arith: eval_expr_arith(
                        self.pt.fcu,
                        self.body,
                        env,
                        expr,
                        EvalMode::RuntimeChecked,
                    ),
                }
            }

            ExprView::BitIndex(val, idx) => {
                self.walk_expr(env, val);
                self.walk_expr(env, idx);
                if !self.in_probe && !env.is_unreachable() {
                    let width = match self.pt.fcu.pool.view(self.body.ty(val).core) {
                        TermData::Primitive(Primitive::BitVec(w)) => Some(w),
                        _ => None,
                    };
                    let idx_val =
                        eval_expr_arith(self.pt.fcu, self.body, env, idx, EvalMode::RuntimeChecked);
                    let in_bounds = width.is_some_and(|w| {
                        idx_val.interval.lo >= Bound::Finite(0)
                            && idx_val.interval.hi < Bound::Finite(w as i128)
                    });
                    if in_bounds {
                        self.flow_elisions.set(expr.0);
                    } else {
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
                WalkResult::empty()
            }

            ExprView::BitSlice { value, start, end } => {
                self.walk_expr(env, value);
                if !self.in_probe && !env.is_unreachable() {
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
                }
                WalkResult::empty()
            }

            ExprView::BitWindow { value, start, end } => {
                self.walk_expr(env, value);
                if let TermData::Primitive(Primitive::BitVec(width)) =
                    self.pt.fcu.pool.view(self.body.ty(expr).core)
                {
                    self.walk_bit_selections(
                        env,
                        expr,
                        self.body.ty(value).core,
                        std::iter::once(body_ir::BitSelection::Window { start, end, width }),
                    );
                } else {
                    self.walk_expr(env, start);
                    self.walk_expr(env, end);
                    self.clears_no_trap = true;
                }
                WalkResult::empty()
            }

            ExprView::CompileError(msg) => {
                self.walk_expr(env, msg);
                if !self.in_probe {
                    self.clears_no_trap = true;
                }
                WalkResult::empty()
            }

            ExprView::TextQuery { subject, .. } => {
                let res = self.walk_expr(env, subject);
                if self.text_active {
                    for &p in &res.text.params {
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
                WalkResult {
                    text: res.text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                let callee_decl = extract_direct_callee_decl(self.body, callee);
                let is_self_call = callee_decl == Some(self.body.header.decl);
                self.walk_expr(env, callee);
                let mut arg_origins = TextOriginSet::default();
                let mut arg_snaps: SmallVec<[LocalIdx; 8]> =
                    SmallVec::with_capacity(arguments.len());
                for arg in arguments.iter() {
                    let o = self.walk_expr(env, arg.value);
                    arg_origins.join(&o.text);
                    if is_self_call || callee_decl.is_some() {
                        let snap = self.snapshot_evaluated_arg(env, arg.value, &o);
                        arg_snaps.push(snap);
                    }
                }
                for e in env_arguments.iter() {
                    self.walk_expr(env, e);
                }
                if is_self_call {
                    self.check_direct_self_call(env, &arg_snaps);
                }
                if let Some(cdecl) = callee_decl {
                    self.check_callee_preconditions(env, expr, cdecl, &arg_snaps);
                }
                for snap in arg_snaps {
                    env.forget_snapshot(snap);
                }
                self.havoc_address_taken(env);
                self.havoc_active_handler_locals(env);
                let text = if self.text_active
                    && type_contains_str(self.pt.fcu, self.body.ty(expr).core)
                {
                    if arg_origins.is_empty() {
                        TextOriginSet::owned_heap()
                    } else {
                        arg_origins
                    }
                } else {
                    TextOriginSet::default()
                };
                WalkResult {
                    text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::CallSimple { callee, arguments } => {
                let callee_decl = extract_direct_callee_decl(self.body, callee);
                let is_self_call = callee_decl == Some(self.body.header.decl);
                self.walk_expr(env, callee);
                let mut arg_origins = TextOriginSet::default();
                let mut arg_snaps: SmallVec<[LocalIdx; 8]> =
                    SmallVec::with_capacity(arguments.len());
                for arg in arguments.iter() {
                    let o = self.walk_expr(env, arg);
                    arg_origins.join(&o.text);
                    if is_self_call || callee_decl.is_some() {
                        let snap = self.snapshot_evaluated_arg(env, arg, &o);
                        arg_snaps.push(snap);
                    }
                }
                if is_self_call {
                    self.check_direct_self_call(env, &arg_snaps);
                }
                if let Some(cdecl) = callee_decl {
                    self.check_callee_preconditions(env, expr, cdecl, &arg_snaps);
                }
                for snap in arg_snaps {
                    env.forget_snapshot(snap);
                }
                self.havoc_address_taken(env);
                self.havoc_active_handler_locals(env);
                let text = if self.text_active
                    && type_contains_str(self.pt.fcu, self.body.ty(expr).core)
                {
                    if arg_origins.is_empty() {
                        TextOriginSet::owned_heap()
                    } else {
                        arg_origins
                    }
                } else {
                    TextOriginSet::default()
                };
                WalkResult {
                    text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
                ..
            } => {
                let is_target_tag =
                    binding.is_some_and(|b| b.sig_kind == body_ir::IntrinsicSigKind::TargetTag);
                let is_mem_anchor = !is_target_tag
                    || self.pt.fcu.decls.builtin_anchor(family).or_else(|| {
                        binding.and_then(|b| fcu::BuiltinAttrId::from_code(b.operation_id))
                    }) == Some(fcu::BuiltinAttrId::HostIntrinsicMemory);
                if is_mem_anchor
                    && binding.is_some()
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
                self.havoc_address_taken(env);
                self.havoc_active_handler_locals(env);
                WalkResult {
                    text: TextOriginSet::default(),
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::DynCall {
                receiver,
                member,
                arguments,
                ..
            } => {
                let recv_res = self.walk_expr(env, receiver);
                let mut arg_snaps: SmallVec<[LocalIdx; 8]> = SmallVec::new();
                arg_snaps.push(self.snapshot_evaluated_arg(env, receiver, &recv_res));
                for arg in arguments.iter() {
                    let o = self.walk_expr(env, arg.value);
                    arg_snaps.push(self.snapshot_evaluated_arg(env, arg.value, &o));
                }
                self.check_callee_preconditions(env, expr, member, &arg_snaps);
                for snap in arg_snaps {
                    env.forget_snapshot(snap);
                }
                self.havoc_address_taken(env);
                self.havoc_active_handler_locals(env);
                WalkResult {
                    text: TextOriginSet::default(),
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::StaticAddress(decl) => {
                if !self.in_probe
                    && (self.pt.fcu.decls.is_static_volatile(decl)
                        || self
                            .pt
                            .fcu
                            .decls
                            .statics
                            .get(decl.0)
                            .is_some_and(|st| type_contains_volatile(self.pt.fcu, st.ty, 0)))
                {
                    self.has_volatile_access = true;
                }
                WalkResult::empty()
            }

            ExprView::ReadPtr(e) => {
                self.check_volatile_ptr_expr(e);
                self.check_volatile_whole_expr(expr);
                let r = self.walk_expr(env, e);
                WalkResult {
                    text: r.text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::Field {
                value: e,
                declaration,
                index,
            } => {
                self.check_volatile_field_access(e, declaration, index, expr);
                if !self.in_probe
                    && e.is_some()
                    && e.index() < self.body.node_count()
                    && is_nominal_volatile_ty(self.pt.fcu, self.body.ty(e).core)
                {
                    self.has_volatile_access = true;
                }
                let r = self.walk_expr(env, e);
                WalkResult {
                    text: r.text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::PtrField {
                pointer: e,
                declaration,
                index,
            } => {
                self.check_volatile_field_access(e, declaration, index, expr);
                let r = self.walk_expr(env, e);
                WalkResult {
                    text: r.text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::NamedField { value: e, name } => {
                self.check_volatile_named_field_access(e, name, expr);
                let r = self.walk_expr(env, e);
                WalkResult {
                    text: r.text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::AnonField { value: e, .. } | ExprView::PtrAnonField { pointer: e, .. } => {
                self.check_volatile_whole_expr(expr);
                let r = self.walk_expr(env, e);
                WalkResult {
                    text: r.text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::EffectResume(e) | ExprView::EffectRun { computation: e, .. } => {
                let r = self.walk_expr(env, e);
                self.havoc_address_taken(env);
                self.havoc_active_handler_locals(env);
                WalkResult {
                    text: r.text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::DynCast {
                value: e,
                env_arguments,
                ..
            } => {
                let mut r = self.walk_expr(env, e);
                for ea in env_arguments.iter() {
                    let o = self.walk_expr(env, ea);
                    r.text.join(&o.text);
                }
                WalkResult {
                    text: r.text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::Discard(e) => {
                let r = self.walk_expr(env, e);
                if e.is_some()
                    && e.index() < self.body.node_count()
                    && self.provider.needs_drop_type(self.pt, self.body.ty(e).core)
                {
                    self.havoc_address_taken(env);
                    self.havoc_active_handler_locals(env);
                }
                WalkResult {
                    text: r.text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::OptionalPresent(e)
            | ExprView::ErrorConvert { value: e, .. }
            | ExprView::EffectComputation { body: e, .. }
            | ExprView::FloatNeg(e)
            | ExprView::AddressOf(e)
            | ExprView::AssertReachability { value: e, .. }
            | ExprView::ConstAddress { value: e, .. }
            | ExprView::EmitDiagnostic(e) => {
                let r = self.walk_expr(env, e);
                WalkResult {
                    text: r.text,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::WritePtr { pointer, value } => {
                self.check_volatile_ptr_expr(pointer);
                self.check_volatile_whole_expr(value);
                self.walk_expr(env, pointer);
                self.walk_expr(env, value);
                self.havoc_address_taken(env);
                WalkResult::empty()
            }

            ExprView::And(left, right) => {
                let l_res = self.walk_expr(env, left);
                let pure_left = expr_is_pure_arith(self.body, left);
                let mut short_env = env.clone();
                let mut r_env = env.clone();
                if l_res.arith.bool_val == Some(true) {
                    short_env.mark_unreachable();
                } else if pure_left {
                    refine_env_with_expr(self.pt.fcu, self.body, &mut short_env, left, false);
                }
                if l_res.arith.bool_val == Some(false) {
                    r_env.mark_unreachable();
                } else if pure_left {
                    refine_env_with_expr(self.pt.fcu, self.body, &mut r_env, left, true);
                }
                let base_text = if self.text_active {
                    self.text_origins.clone()
                } else {
                    Vec::new()
                };
                let r_res = self.walk_expr(&mut r_env, right);
                if self.text_active {
                    join_text_origin_slots(&mut self.text_origins, &base_text);
                }
                let bool_val = match (short_env.is_unreachable(), r_env.is_unreachable()) {
                    (false, true) => Some(false),
                    (true, false) => r_res.arith.bool_val,
                    (false, false) => {
                        if r_res.arith.bool_val == Some(false) {
                            Some(false)
                        } else {
                            None
                        }
                    }
                    (true, true) => None,
                };
                short_env.join_with(&r_env);
                *env = short_env;
                WalkResult {
                    text: TextOriginSet::default(),
                    arith: ArithVal {
                        interval: Interval::TOP,
                        lin: None,
                        bool_val,
                        is_nonzero: false,
                        is_not_neg_one: false,
                        strict_less_than: None,
                    },
                }
            }

            ExprView::Or(left, right) => {
                let l_res = self.walk_expr(env, left);
                let pure_left = expr_is_pure_arith(self.body, left);
                let mut short_env = env.clone();
                let mut r_env = env.clone();
                if l_res.arith.bool_val == Some(false) {
                    short_env.mark_unreachable();
                } else if pure_left {
                    refine_env_with_expr(self.pt.fcu, self.body, &mut short_env, left, true);
                }
                if l_res.arith.bool_val == Some(true) {
                    r_env.mark_unreachable();
                } else if pure_left {
                    refine_env_with_expr(self.pt.fcu, self.body, &mut r_env, left, false);
                }
                let base_text = if self.text_active {
                    self.text_origins.clone()
                } else {
                    Vec::new()
                };
                let r_res = self.walk_expr(&mut r_env, right);
                if self.text_active {
                    join_text_origin_slots(&mut self.text_origins, &base_text);
                }
                let bool_val = match (short_env.is_unreachable(), r_env.is_unreachable()) {
                    (false, true) => Some(true),
                    (true, false) => r_res.arith.bool_val,
                    (false, false) => {
                        if r_res.arith.bool_val == Some(true) {
                            Some(true)
                        } else {
                            None
                        }
                    }
                    (true, true) => None,
                };
                short_env.join_with(&r_env);
                *env = short_env;
                WalkResult {
                    text: TextOriginSet::default(),
                    arith: ArithVal {
                        interval: Interval::TOP,
                        lin: None,
                        bool_val,
                        is_nonzero: false,
                        is_not_neg_one: false,
                        strict_less_than: None,
                    },
                }
            }

            ExprView::ScalarEq(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right) => {
                self.walk_expr(env, left);
                self.walk_expr(env, right);
                let arith = if expr_is_pure_arith(self.body, expr) {
                    eval_expr_arith(self.pt.fcu, self.body, env, expr, EvalMode::RuntimeChecked)
                } else {
                    ArithVal::unknown_with_domain(expr_dom)
                };
                WalkResult {
                    text: TextOriginSet::default(),
                    arith,
                }
            }

            ExprView::FloatBinary { left, right, .. }
            | ExprView::TemplateEq(left, right)
            | ExprView::BitEq(left, right)
            | ExprView::BitConcat(left, right) => {
                self.walk_expr(env, left);
                self.walk_expr(env, right);
                WalkResult {
                    text: TextOriginSet::default(),
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::Tuple(items)
            | ExprView::Array(items)
            | ExprView::AnonRecord(items)
            | ExprView::Record { fields: items, .. }
            | ExprView::Variant { fields: items, .. } => {
                let mut res = TextOriginSet::default();
                for it in items.iter() {
                    let o = self.walk_expr(env, it);
                    if it.is_some()
                        && it.index() < self.body.node_count()
                        && type_may_contain_str(self.pt.fcu, self.body.ty(it).core)
                    {
                        res.join(&o.text);
                    }
                }
                WalkResult {
                    text: res,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::EffectRequest {
                arguments: items, ..
            } => {
                let mut res = TextOriginSet::default();
                for it in items.iter() {
                    let o = self.walk_expr(env, it);
                    res.join(&o.text);
                }
                self.havoc_address_taken(env);
                self.havoc_active_handler_locals(env);
                WalkResult {
                    text: res,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                // Pre-scan all handler arms for locals they mutate so any `EffectRequest` or
                // call inside `computation` havocs them immediately, and pre-scan `computation`
                // so handler arms start from a sound havoc'd entry environment rather than stale
                // post-computation facts.
                let mut handler_mod_set = FxHashSet::default();
                let mut handler_addr_set = FxHashSet::default();
                let mut handler_def_set = FxHashSet::default();
                for h in handlers.iter() {
                    for arm in h.arms() {
                        let mut pat_exprs = Vec::new();
                        push_pattern_exprs(self.body, arm.pattern, &mut pat_exprs);
                        for pe in pat_exprs {
                            scan_expr_locals(
                                self.body,
                                pe,
                                &mut handler_mod_set,
                                &mut handler_addr_set,
                                &mut handler_def_set,
                            );
                        }
                        if arm.guard.is_some() {
                            scan_expr_locals(
                                self.body,
                                arm.guard,
                                &mut handler_mod_set,
                                &mut handler_addr_set,
                                &mut handler_def_set,
                            );
                        }
                        scan_expr_locals(
                            self.body,
                            arm.body,
                            &mut handler_mod_set,
                            &mut handler_addr_set,
                            &mut handler_def_set,
                        );
                    }
                }
                let mut comp_mod_set = FxHashSet::default();
                let mut comp_addr_set = FxHashSet::default();
                let mut comp_def_set = FxHashSet::default();
                scan_expr_locals(
                    self.body,
                    computation,
                    &mut comp_mod_set,
                    &mut comp_addr_set,
                    &mut comp_def_set,
                );

                let mut handler_frame: SmallVec<[LocalIdx; 4]> =
                    handler_mod_set.iter().copied().collect();
                for &loc in &handler_addr_set {
                    if !handler_frame.contains(&loc) {
                        handler_frame.push(loc);
                    }
                }

                let pre_env = env.clone();
                let pre_text = if self.text_active {
                    self.text_origins.clone()
                } else {
                    Vec::new()
                };

                self.active_handler_modified.push(handler_frame.clone());
                let mut res = self.walk_expr(env, computation).text;
                self.active_handler_modified.pop();

                let mut merged_text = if self.text_active {
                    self.text_origins.clone()
                } else {
                    Vec::new()
                };

                // Handler arms may run at any suspension point inside `computation` (and may
                // re-enter multiple times), so build a sound arm-entry env from `pre_env` with
                // computation-modified, handler-modified, and address-taken locals havoc'd.
                let mut arm_entry_env = pre_env;
                for &loc in &comp_mod_set {
                    arm_entry_env.havoc_local(loc);
                }
                for &loc in &handler_frame {
                    arm_entry_env.havoc_local(loc);
                }
                self.havoc_address_taken(&mut arm_entry_env);

                // Join computation exit env with every handler-arm exit env (covering both
                // normal completion and aborting/direct-returning arms) and havoc handler-mutated
                // locals so no stale pre-handler facts survive after `EffectHandle`.
                let mut post_env = env.clone();
                for &loc in &handler_frame {
                    post_env.havoc_local(loc);
                }
                self.havoc_address_taken(&mut post_env);

                for h in handlers.iter() {
                    for arm in h.arms() {
                        let mut arm_env = arm_entry_env.clone();
                        if self.text_active {
                            self.text_origins = pre_text.clone();
                        }
                        self.walk_pattern_exprs(&mut arm_env, arm.pattern);
                        if arm.guard.is_some() {
                            self.walk_expr(&mut arm_env, arm.guard);
                            if expr_is_pure_arith(self.body, arm.guard) {
                                refine_env_with_expr(
                                    self.pt.fcu,
                                    self.body,
                                    &mut arm_env,
                                    arm.guard,
                                    true,
                                );
                            }
                        }
                        let o = self.walk_expr(&mut arm_env, arm.body);
                        res.join(&o.text);
                        if self.text_active {
                            join_text_origin_slots(&mut merged_text, &self.text_origins);
                        }
                        post_env.join_with(&arm_env);
                    }
                }
                *env = post_env;
                if self.text_active {
                    self.text_origins = merged_text;
                }
                WalkResult {
                    text: res,
                    arith: ArithVal::unknown_with_domain(expr_dom),
                }
            }

            ExprView::Closure {
                body,
                captures,
                parameters,
            } => {
                self.walk_closure(env, expr, body, parameters, captures);
                WalkResult::empty()
            }

            ExprView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                self.walk_expr(env, value);
                if matches!(self.body.pat_view(pattern), PatView::Wild)
                    && value.is_some()
                    && value.index() < self.body.node_count()
                    && self
                        .provider
                        .needs_drop_type(self.pt, self.body.ty(value).core)
                {
                    self.havoc_address_taken(env);
                    self.havoc_active_handler_locals(env);
                }
                let pre_pat_env = env.clone();
                let irrefutable = pat_is_irrefutable_without_exprs(self.body, pattern);
                self.walk_pattern_exprs(env, pattern);
                let mut guard_false_env: Option<ArithEnv> = None;
                if guard.is_some() {
                    let pure_guard = expr_is_pure_arith(self.body, guard);
                    let guard_res = self.walk_expr(env, guard);
                    if !env.is_unreachable() {
                        let mut gf = env.clone();
                        if pure_guard {
                            refine_env_with_expr(self.pt.fcu, self.body, &mut gf, guard, false);
                            refine_env_with_expr(self.pt.fcu, self.body, env, guard, true);
                        } else if guard_res.arith.bool_val == Some(true) {
                            gf.mark_unreachable();
                        } else if guard_res.arith.bool_val == Some(false) {
                            env.mark_unreachable();
                        }
                        guard_false_env = Some(gf);
                    }
                }
                if otherwise.is_some() {
                    let mut oth_env = if irrefutable {
                        if let Some(gf) = guard_false_env {
                            gf
                        } else if guard.is_some() {
                            ArithEnv::unreachable_env()
                        } else {
                            pre_pat_env
                        }
                    } else {
                        let mut joined = pre_pat_env;
                        if let Some(gf) = guard_false_env {
                            joined.join_with(&gf);
                        } else if !env.is_unreachable() {
                            joined.join_with(env);
                        }
                        joined
                    };
                    self.walk_expr(&mut oth_env, otherwise);
                    if !oth_env.is_unreachable() {
                        env.join_with(&oth_env);
                    }
                }
                WalkResult::empty()
            }

            ExprView::AssignPlace { place, value } => {
                self.check_volatile_place(&place, value);
                self.walk_expr(env, value);
                env.havoc_local(place.root);
                WalkResult::empty()
            }

            ExprView::BitAssign { place, value, .. } => {
                self.check_volatile_place(&place, value);
                self.walk_expr(env, value);
                env.havoc_local(place.root);
                WalkResult::empty()
            }

            ExprView::BitUpdate {
                place,
                storage_type,
                selections,
                value,
            } => {
                self.check_volatile_place(&place, value);
                self.walk_expr(env, value);
                self.walk_bit_selections(env, expr, storage_type.core, selections);
                env.havoc_local(place.root);
                WalkResult::empty()
            }

            ExprView::BitWritePtr {
                pointer,
                value,
                selections,
            } => {
                self.check_volatile_ptr_expr(pointer);
                self.check_volatile_whole_expr(value);
                self.walk_expr(env, pointer);
                self.walk_expr(env, value);
                let storage = match self.pt.fcu.pool.view(self.body.ty(pointer).core) {
                    TermData::Pointer(inner) => inner,
                    _ => TermId::ANY_TYPE,
                };
                self.walk_bit_selections(env, expr, storage, selections);
                self.havoc_address_taken(env);
                WalkResult::empty()
            }

            ExprView::Object(entries) => {
                for ent in entries.iter() {
                    self.walk_expr(env, ent.value);
                }
                WalkResult::empty()
            }

            // ── Leaf literals, type/comptime/reflection/spec/CMTT nodes (explicit exhaustive) ──
            ExprView::Unit
            | ExprView::LitChar(_)
            | ExprView::LitF16(_)
            | ExprView::LitBf16(_)
            | ExprView::LitF32(_)
            | ExprView::LitF64(_)
            | ExprView::LitSym(_)
            | ExprView::LitTerm(_)
            | ExprView::LitPendingNum { .. }
            | ExprView::Function(_)
            | ExprView::TypeValue(_)
            | ExprView::ComptimeValue(_)
            | ExprView::StagedValue(_)
            | ExprView::OptionalAbsent
            | ExprView::TypeList(_)
            | ExprView::VariantUnit { .. }
            | ExprView::FunctionInstance { .. }
            | ExprView::TraitMethod { .. }
            | ExprView::AssociatedValue { .. }
            | ExprView::ComptimeFnInstance { .. }
            | ExprView::PlannedFnInstance { .. }
            | ExprView::BuildMetadata { .. }
            | ExprView::TypeUnary { .. }
            | ExprView::TraitObjectType { .. }
            | ExprView::ClosureType { .. }
            | ExprView::FunctionType { .. }
            | ExprView::FunctionResultType { .. }
            | ExprView::NominalType { .. }
            | ExprView::WithTypeInputs { .. }
            | ExprView::CheckTypeAlias { .. }
            | ExprView::NormalFormType { .. }
            | ExprView::ApplyNormalForm { .. }
            | ExprView::TypeEqual(_, _)
            | ExprView::ReflectUnary { .. }
            | ExprView::ImplicitQuery { .. }
            | ExprView::EnumStructure { .. }
            | ExprView::TypeKind { .. }
            | ExprView::TypeQualified { .. }
            | ExprView::TypeLayout { .. }
            | ExprView::ObjectEdit { .. }
            | ExprView::ObjectQuery { .. }
            | ExprView::TypeListIndex(_, _)
            | ExprView::ListConcat(_, _)
            | ExprView::TypeHasField { .. }
            | ExprView::TypeFieldType { .. }
            | ExprView::StructFieldType { .. }
            | ExprView::FieldPtr { .. }
            | ExprView::FieldValue { .. }
            | ExprView::ConstructStruct { .. }
            | ExprView::ConstructEnum { .. }
            | ExprView::VariantFieldType { .. }
            | ExprView::ComptimeFieldEntry { .. }
            | ExprView::EnumVariantFieldPtr { .. }
            | ExprView::BuildNominal { .. }
            | ExprView::PublishLocalDef { .. }
            | ExprView::MemoryViewRoot(_)
            | ExprView::MemoryViewEmpty
            | ExprView::MemSpecUnary { .. }
            | ExprView::MemRefCellView { .. }
            | ExprView::MemViewUnion(_)
            | ExprView::MemEffectAtomic { .. }
            | ExprView::MemEffectJoin(_, _)
            | ExprView::MemSeparated(_, _)
            | ExprView::MemSubView(_, _)
            | ExprView::QuoteExpr { .. }
            | ExprView::SpliceExpr { .. }
            | ExprView::Unknown(_, _) => WalkResult::empty(),
        };
        if self.drop_exprs.contains(&expr) {
            self.havoc_address_taken(env);
            self.havoc_active_handler_locals(env);
        }
        res
    }

    fn check_text_return(&mut self, origin: &TextOriginSet, ret_expr: ExprId) {
        if !self.text_active || self.in_probe {
            return;
        }
        if ret_expr.is_some()
            && ret_expr.index() < self.body.node_count()
            && !type_may_contain_str(self.pt.fcu, self.body.ty(ret_expr).core)
        {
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

    let drop_exprs: FxHashSet<ExprId> = affine
        .cleanup_sites
        .iter()
        .filter(|s| {
            matches!(
                s.action,
                crate::codec::CleanupAction::DropUnconditional
                    | crate::codec::CleanupAction::DropConditional
                    | crate::codec::CleanupAction::DropPartialField
                    | crate::codec::CleanupAction::ScopeExitDrop
                    | crate::codec::CleanupAction::DropOnRoot
            )
        })
        .map(|s| ExprId(s.expr_id))
        .collect();

    let param_count = (body.header.param_count as usize).min(body.locals.len());
    let (mut checker, mut env, body_defined_locals) = FlowBehaviorChecker::for_callable(
        pt,
        unit,
        file,
        safety_level,
        body,
        provider,
        oracle,
        &mem.callsite_behaviors,
        &drop_exprs,
        body.root,
        text_active,
        (0..param_count).map(|i| LocalIdx::new(i as u32)),
    );
    checker.text_regions = mem.callee_text_regions.clone();

    // Parse function-level `decreases` measures (for direct self-recursion termination).
    let dec_clauses: Vec<ExprId> = body.contracts.decreases_slice(body.extra).iter().collect();
    let mut self_dec_param_measures: Option<Vec<LinExpr>> = None;
    let mut self_dec_entry_measures: Option<Vec<LinExpr>> = None;

    let preconds: Vec<ExprId> = body
        .contracts
        .preconditions_slice(body.extra)
        .iter()
        .collect();
    for pre in preconds {
        checker.walk_expr(&mut env, pre);
        if expr_is_pure_arith(body, pre) {
            refine_env_with_expr(checker.pt.fcu, body, &mut env, pre, true);
        }
    }

    // Prepare function-level `decreases` measures and immutable parameter snapshots after `requires`.
    if !dec_clauses.is_empty() {
        let mut disallowed = checker.address_taken_locals.clone();
        // Function-level `decreases` may only reference parameter locals `0..param_count`.
        for idx in param_count..body.locals.len() {
            disallowed.insert(LocalIdx::new(idx as u32));
        }
        let mut all_measures = Vec::new();
        let mut all_valid = true;
        for &dec in &dec_clauses {
            if let Some(ms) =
                extract_decreases_measures(checker.pt.fcu, body, &env, dec, &disallowed)
            {
                all_measures.extend(ms);
            } else {
                all_valid = false;
                break;
            }
        }
        if all_valid && !all_measures.is_empty() {
            let mut rename: FxHashMap<LocalIdx, LocalIdx> = FxHashMap::default();
            for m in &all_measures {
                for loc in m.used_locals() {
                    if !rename.contains_key(&loc) {
                        let snap = LocalIdx(PARAM_SNAP_BASE + loc.0);
                        env.bind_snapshot(snap, loc);
                        rename.insert(loc, snap);
                    }
                }
            }
            let entry_ms: Option<Vec<LinExpr>> = all_measures
                .iter()
                .map(|m| m.rename_locals(&rename))
                .collect();
            if let Some(entry_ms) = entry_ms {
                self_dec_param_measures = Some(all_measures);
                self_dec_entry_measures = Some(entry_ms);
            }
        }
    }
    checker.self_dec_param_measures = self_dec_param_measures;
    checker.self_dec_entry_measures = self_dec_entry_measures;

    // Freeze entry facts once, before any path can mutate a parameter.
    for entry in body.contracts.entry_snapshots {
        env.bind_snapshot(entry.snapshot, entry.param);
    }
    let inherited = resolve_impl_trait_member(checker.pt.fcu, body.header.decl).map(|member| {
        let contract = checker.provider.resolve_contract(checker.pt, member);
        let has_post = contract.is_some_and(|c| !c.postconditions.is_empty());
        let trait_body = if has_post || checker.pt.fcu.decls.bodies.get(member.0).is_live() {
            checker
                .provider
                .body_for(checker.pt, VerifyKey::Decl(member))
                .ok()
                .flatten()
        } else {
            None
        };
        if let Some(tm) = &trait_body {
            for s in &tm.contracts.entry_snapshots {
                if s.param.index() < param_count {
                    env.bind_snapshot(LocalIdx(PARAM_SNAP_BASE + s.param.0), s.param);
                }
            }
        }
        (member, contract, has_post, trait_body)
    });
    let entry_env_for_dec = env.clone();

    if body.root.is_some() {
        let tail_res = checker.walk_expr(&mut env, body.root);
        checker.check_text_return(&tail_res.text, body.root);
        if !env.is_unreachable() {
            checker.return_paths.push((env.clone(), tail_res.arith));
        }
    }

    // Check postconditions (`ensures`) across EVERY reachable return path, binding any
    // named return-value local (`-> result: T`) to each return path's abstract value.
    // Skip bodyless contract-only declarations (`body.root.is_none()`, e.g. abstract trait methods).
    let postconds: Vec<ExprId> = if body.root.is_some() {
        body.contracts
            .postconditions_slice(body.extra)
            .iter()
            .collect()
    } else {
        Vec::new()
    };
    for post in postconds {
        checker.walk_expr(&mut env, post);

        // Identify any return-value binding local referenced in `post`:
        // either `body.header.result_local` or an immutable non-param local allocated for
        // `ensures` (never defined in `body.root`).
        let mut post_locals = FxHashSet::default();
        collect_referenced_locals(body, post, &mut post_locals);
        let mut ret_bind_locals: Vec<LocalIdx> = Vec::new();
        for loc in post_locals {
            let is_header_ret =
                body.header.result_local.is_some() && loc == body.header.result_local;
            let is_ensures_ret = loc.index() >= param_count
                && loc.index() < body.locals.len()
                && !body
                    .contracts
                    .entry_snapshots
                    .iter()
                    .any(|s| s.snapshot == loc)
                && !body_defined_locals.contains(&loc)
                && !body.locals[loc.index()].flags.contains(LocalFlags::MUTABLE);
            if is_header_ret || is_ensures_ret {
                ret_bind_locals.push(loc);
            }
        }

        let mut any_false = false;
        let mut all_true = true;
        if checker.return_paths.is_empty() {
            // Unreachable exit (e.g., diverges or always traps): check against `env`.
            match eval_bool_predicate(checker.pt.fcu, body, &env, post) {
                Some(true) => {}
                Some(false) => {
                    any_false = true;
                    all_true = false;
                }
                None => all_true = false,
            }
        } else {
            for (ret_env, ret_val) in &checker.return_paths {
                let mut path_env = ret_env.clone();
                for &rloc in &ret_bind_locals {
                    path_env.assign_val(rloc, ret_val);
                }
                match eval_bool_predicate(checker.pt.fcu, body, &path_env, post) {
                    Some(true) => {}
                    Some(false) => {
                        any_false = true;
                        all_true = false;
                    }
                    None => all_true = false,
                }
            }
        }

        if any_false {
            checker.emit_error(
                post,
                diag_code::UNPROVEN_PREDICATE,
                "postcondition (`ensures`) statically evaluates to false",
            );
            checker.clears_no_trap = true;
        } else if !all_true {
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

    // Issue 0161: Behavioral subtyping for trait `ensures` postconditions (Liskov dual of 0158).
    // When verifying a trait `impl` method whose corresponding trait declaration declares
    // `ensures` postconditions, ALSO prove every trait postcondition against EVERY reachable
    // return path of this `impl` body so omitting or weakening `ensures` on the `impl` can NEVER
    // allow a body violating the trait contract (`E7504`).
    if body.root.is_some()
        && let Some((trait_member, tm_contract, has_tm_post, trait_body)) = inherited
    {
        if has_tm_post || trait_body.is_some() {
            let tm_safety = tm_contract
                .map(|c| c.safety_level)
                .or_else(|| {
                    checker
                        .provider
                        .resolve_decl_sig(checker.pt, trait_member)
                        .map(|s| s.safety_level)
                })
                .unwrap_or(SafetyLevel::Safe);
            let effective_verified =
                safety_level == SafetyLevel::Verified || tm_safety == SafetyLevel::Verified;
            match trait_body {
                Some(tm_body_arc) => {
                    let tm_body = (*tm_body_arc).as_ref();
                    let tm_posts: Vec<ExprId> = tm_body
                        .contracts
                        .postconditions_slice(tm_body.extra)
                        .iter()
                        .collect();
                    if !tm_posts.is_empty() {
                        let tm_param_count =
                            (tm_body.header.param_count as usize).min(tm_body.locals.len());
                        let mut tm_mod = FxHashSet::default();
                        let mut tm_addr = FxHashSet::default();
                        let mut tm_defined = FxHashSet::default();
                        if tm_body.root.is_some() {
                            scan_expr_locals(
                                tm_body,
                                tm_body.root,
                                &mut tm_mod,
                                &mut tm_addr,
                                &mut tm_defined,
                            );
                        }
                        let shared_params = tm_param_count.min(param_count);
                        let bind_trait_entries = |env: &mut ArithEnv| {
                            for s in tm_body.contracts.entry_snapshots {
                                if s.param.index() < shared_params {
                                    env.bind_snapshot(
                                        LocalIdx(CALLEE_PARAM_BASE + s.snapshot.0),
                                        LocalIdx(PARAM_SNAP_BASE + s.param.0),
                                    );
                                }
                            }
                        };
                        for tm_post in tm_posts {
                            let mut post_locals = FxHashSet::default();
                            collect_referenced_locals(tm_body, tm_post, &mut post_locals);
                            let mut ret_bind_locals: Vec<LocalIdx> = Vec::new();
                            for loc in post_locals {
                                let is_header_ret = tm_body.header.result_local.is_some()
                                    && loc == tm_body.header.result_local;
                                let is_ensures_ret = loc.index() >= tm_param_count
                                    && loc.index() < tm_body.locals.len()
                                    && !tm_body
                                        .contracts
                                        .entry_snapshots
                                        .iter()
                                        .any(|s| s.snapshot == loc)
                                    && !tm_defined.contains(&loc)
                                    && !tm_body.locals[loc.index()]
                                        .flags
                                        .contains(LocalFlags::MUTABLE);
                                if is_header_ret || is_ensures_ret {
                                    ret_bind_locals.push(loc);
                                }
                            }

                            let mut any_false = false;
                            let mut all_true = true;
                            if checker.return_paths.is_empty() {
                                let mut path_env = env.clone();
                                bind_trait_entries(&mut path_env);
                                for i in 0..shared_params {
                                    let synth = LocalIdx(CALLEE_PARAM_BASE + i as u32);
                                    if let Some(dom) = primitive_int_domain(
                                        checker.pt.fcu,
                                        tm_body.locals[i].ty.core,
                                    ) {
                                        path_env.seed_local_type(synth, dom);
                                    }
                                    path_env.bind_snapshot(synth, LocalIdx::new(i as u32));
                                }
                                match eval_bool_predicate_mapped(
                                    checker.pt.fcu,
                                    tm_body,
                                    &path_env,
                                    tm_post,
                                    CALLEE_PARAM_BASE,
                                ) {
                                    Some(true) => {}
                                    Some(false) => {
                                        any_false = true;
                                        all_true = false;
                                    }
                                    None => all_true = false,
                                }
                            } else {
                                for (ret_env, ret_val) in &checker.return_paths {
                                    let mut path_env = ret_env.clone();
                                    bind_trait_entries(&mut path_env);
                                    for i in 0..shared_params {
                                        let synth = LocalIdx(CALLEE_PARAM_BASE + i as u32);
                                        if let Some(dom) = primitive_int_domain(
                                            checker.pt.fcu,
                                            tm_body.locals[i].ty.core,
                                        ) {
                                            path_env.seed_local_type(synth, dom);
                                        }
                                        path_env.bind_snapshot(synth, LocalIdx::new(i as u32));
                                    }
                                    for &rloc in &ret_bind_locals {
                                        let synth_ret = LocalIdx(CALLEE_PARAM_BASE + rloc.0);
                                        if let Some(dom) = primitive_int_domain(
                                            checker.pt.fcu,
                                            tm_body.locals[rloc.index()].ty.core,
                                        ) {
                                            path_env.seed_local_type(synth_ret, dom);
                                        }
                                        path_env.assign_val(synth_ret, ret_val);
                                    }
                                    match eval_bool_predicate_mapped(
                                        checker.pt.fcu,
                                        tm_body,
                                        &path_env,
                                        tm_post,
                                        CALLEE_PARAM_BASE,
                                    ) {
                                        Some(true) => {}
                                        Some(false) => {
                                            any_false = true;
                                            all_true = false;
                                        }
                                        None => all_true = false,
                                    }
                                }
                            }

                            if any_false {
                                checker.emit_error(
                                    body.root,
                                    diag_code::UNPROVEN_PREDICATE,
                                    "impl method statically violates trait postcondition (`ensures`)",
                                );
                                checker.clears_no_trap = true;
                            } else if !all_true {
                                checker.clears_no_trap = true;
                                if effective_verified {
                                    checker.emit_error(
                                        body.root,
                                        diag_code::UNPROVEN_PREDICATE,
                                        "verified impl method cannot statically prove trait postcondition (`ensures`)",
                                    );
                                }
                            }
                        }
                    }
                }
                None => {
                    if has_tm_post {
                        checker.clears_no_trap = true;
                        if effective_verified && body.contracts.postconditions.is_empty() {
                            checker.emit_error(
                                body.root,
                                diag_code::UNPROVEN_PREDICATE,
                                "verified impl method cannot statically prove trait postcondition (`ensures`)",
                            );
                        }
                    }
                }
            }
        }
    }

    // Check function-level `decreases` termination clauses.
    let self_dec_proven = if dec_clauses.is_empty() {
        !checker.has_self_recursion
    } else if checker.has_self_recursion {
        !checker.has_unproven_self_recursion && checker.self_dec_entry_measures.is_some()
    } else {
        // Non-recursive function with `decreases`: proven iff measure is valid and non-negative at entry.
        checker
            .self_dec_entry_measures
            .as_ref()
            .is_some_and(|ms| prove_measures_well_founded(&entry_env_for_dec, ms))
    };
    if body.root.is_some() {
        for dec in dec_clauses {
            checker.walk_expr(&mut env, dec);
            if !self_dec_proven && safety_level == SafetyLevel::Verified {
                checker.emit_error(
                    dec,
                    diag_code::UNPROVEN_PREDICATE,
                    "verified function `decreases` termination clause cannot be statically proven",
                );
            }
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
    let in_mutual_scc = checker.oracle.is_mutual_cyclic_scc();
    let (stack_bytes, stack_bound_kind) =
        if in_cyclic_scc || checker.has_self_recursion || mem.has_dynamic_call {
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
    // Soundness (`SND-05-01` / `CMP-05-01`): `TERMINATES` is granted ONLY when:
    // - not in a mutually recursive SCC (`|SCC| > 1`),
    // - every loop has a soundly proven well-founded `decreases` measure (`!has_unbounded_loop`),
    // - every direct self-recursive call has a soundly proven well-founded `decreases` measure
    //   (`!has_unproven_self_recursion`), and
    // - no called function, dynamic call, or implicit destructor clears termination.
    let terminates = !in_mutual_scc
        && !checker.has_unbounded_loop
        && !checker.has_unproven_self_recursion
        && !mem.clears_terminates
        && !mem.has_dynamic_call
        && !affine.drop_clears_terminates;
    let no_trap = !checker.clears_no_trap
        && !mem.clears_no_trap
        && !mem.may_abort_oom
        && !affine.drop_clears_no_trap;
    let no_free = !mem.clears_no_free && affine.free_drop.is_none();
    let no_sync = !mem.clears_no_sync && affine.sync_drop.is_none() && !checker.has_volatile_access;

    let mut purity_tier = mem.purity_tier;
    let mut memory_effect = mem.memory_effect;
    if !no_sync || checker.has_volatile_access || effect_row != TermId::EMPTY_ROW {
        purity_tier = PurityTier::P0;
        memory_effect = MemoryEffect::Unknown;
    }
    if !terminates && (purity_tier as u8) > (PurityTier::P4 as u8) {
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

    // DR-0015 / explicit `outcomes` & `TraitEffect` soundness: whenever a signature certifies
    // `NO_SYNC` / `NO_FREE` (empty or read-only explicit `outcomes`, or non-`system()`
    // `TraitEffect` contract), enforce that the body performs NO volatile accesses, NO
    // synchronization/atomic operations (`non_delegated_clears_no_sync`), and (for read-only /
    // empty contracts) NO deallocations (`non_delegated_clears_no_free`).
    let has_explicit_outcomes = body.contracts.outcomes.is_some();
    let (
        sig_declares_empty,
        has_any_read_guarantee,
        declared_allows_volatile,
        declared_allows_sync,
        declared_allows_free,
    ) = if let Some(s) = decl_sig {
        let mut is_empty = false;
        let mut has_read = false;
        let mut allows_volatile = false;
        let mut allows_sync = false;
        let mut allows_write_or_kill = false;
        for g in fcu::decl_table::SignatureGuarantee::decode(
            checker.pt.fcu.pool.extra_slice(s.result_guarantees),
        ) {
            match g {
                fcu::decl_table::SignatureGuarantee::Empty => {
                    is_empty = true;
                }
                fcu::decl_table::SignatureGuarantee::Read(..)
                | fcu::decl_table::SignatureGuarantee::ReadView(..)
                | fcu::decl_table::SignatureGuarantee::ReadEnv(_)
                | fcu::decl_table::SignatureGuarantee::ReadRegion(_) => {
                    has_read = true;
                }
                fcu::decl_table::SignatureGuarantee::System
                | fcu::decl_table::SignatureGuarantee::TraitEffect(_)
                | fcu::decl_table::SignatureGuarantee::CallOutcomesParam(..)
                | fcu::decl_table::SignatureGuarantee::DropOutcomesParam(..) => {
                    allows_volatile = true;
                    allows_sync = true;
                    allows_write_or_kill = true;
                }
                fcu::decl_table::SignatureGuarantee::Write(..)
                | fcu::decl_table::SignatureGuarantee::WriteView(..)
                | fcu::decl_table::SignatureGuarantee::WriteEnv(_)
                | fcu::decl_table::SignatureGuarantee::WriteRegion(_)
                | fcu::decl_table::SignatureGuarantee::Kill(..)
                | fcu::decl_table::SignatureGuarantee::KillAllocation(..)
                | fcu::decl_table::SignatureGuarantee::KillInterior(..)
                | fcu::decl_table::SignatureGuarantee::KillAllocationPath(..)
                | fcu::decl_table::SignatureGuarantee::KillInteriorPath(..)
                | fcu::decl_table::SignatureGuarantee::KillRegion(..)
                | fcu::decl_table::SignatureGuarantee::Connect(..)
                | fcu::decl_table::SignatureGuarantee::ConnectDeref(..) => {
                    allows_sync = true;
                    allows_write_or_kill = true;
                }
                _ => {}
            }
        }
        (
            is_empty,
            has_read,
            allows_volatile || mem.declared_outcomes_has_system,
            allows_sync || mem.declared_outcomes_has_system,
            allows_write_or_kill || mem.declared_outcomes_has_system,
        )
    } else {
        (
            false,
            false,
            mem.declared_outcomes_has_system,
            mem.declared_outcomes_has_system,
            mem.declared_outcomes_has_system,
        )
    };
    let sig_certifies_readonly_or_empty = has_explicit_outcomes
        && (sig_declares_empty || (has_any_read_guarantee && !declared_allows_sync));
    let forbids_volatile =
        (has_explicit_outcomes && !declared_allows_volatile) || mem.trait_effect_forbids_sync;
    let forbids_sync = sig_certifies_readonly_or_empty || mem.trait_effect_forbids_sync;
    let forbids_free =
        (sig_certifies_readonly_or_empty && !declared_allows_free) || mem.trait_effect_forbids_free;
    if ((forbids_volatile && checker.has_volatile_access)
        || (forbids_sync && (mem.non_delegated_clears_no_sync || affine.sync_drop.is_some())))
        && mem.first_error.is_none()
        && checker.first_error.is_none()
    {
        let code = if mem.trait_effect_forbids_sync
            || body.header.boundary() == Some(body_ir::ContractBoundary::TraitMethod)
        {
            diag_code::TRAIT_CONTRACT_VIOLATION
        } else {
            diag_code::OUTCOME_FOOTPRINT_EXCEEDED
        };
        if let Some(origin) = affine.sync_drop {
            checker.emit_drop_effect_error(
                code,
                origin,
                "requires `system()` in declared `outcomes`",
            );
        } else {
            checker.emit_error(body.root, code, "volatile or synchronization memory access requires `system()` in declared `outcomes`");
        }
    }
    if forbids_free
        && (mem.non_delegated_clears_no_free || affine.free_drop.is_some())
        && mem.first_error.is_none()
        && checker.first_error.is_none()
    {
        let code = if mem.trait_effect_forbids_free
            || body.header.boundary() == Some(body_ir::ContractBoundary::TraitMethod)
        {
            diag_code::TRAIT_CONTRACT_VIOLATION
        } else {
            diag_code::OUTCOME_FOOTPRINT_EXCEEDED
        };
        if let Some(origin) = affine.free_drop {
            checker.emit_drop_effect_error(
                code,
                origin,
                "may free memory outside the declared `outcomes`",
            );
        } else {
            checker.emit_error(
                body.root,
                code,
                "memory deallocation exceeds declared read-only/empty `outcomes`",
            );
        }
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

    let proven_recursion =
        first_err.is_none() && checker.has_self_recursion && self_dec_proven && terminates;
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
    if proven_recursion {
        for site in &mut draft.callsite_behaviors {
            if site.target_id == body.header.decl.0 {
                site.flags
                    .insert(crate::codec::CallsiteBehaviorFlags::PROVEN_SELF_DECREASE);
            }
        }
    }
    draft.canonicalize();

    (draft, first_err)
}

fn pattern_has_embedded_expr(body: BodyIrRef<'_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.pat_view(pat) {
        PatView::Guard { .. } | PatView::Then { .. } => true,
        PatView::Binding { inner, .. } | PatView::Observe { inner, .. } => {
            inner.is_some() && pattern_has_embedded_expr(body, inner)
        }
        PatView::OptionalPresent(inner)
        | PatView::ErrorResult { inner, .. }
        | PatView::Remap { pattern: inner, .. } => pattern_has_embedded_expr(body, inner),
        PatView::Variant { fields, .. }
        | PatView::Record { fields, .. }
        | PatView::Tuple(fields)
        | PatView::TypeTuple(fields)
        | PatView::NominalType { fields, .. }
        | PatView::NormalForm {
            arguments: fields, ..
        }
        | PatView::Or(fields) => fields.iter().any(|f| pattern_has_embedded_expr(body, f)),
        PatView::AnonRecord(fields) => fields
            .iter()
            .any(|(_, p)| pattern_has_embedded_expr(body, p)),
        _ => false,
    }
}

fn type_may_contain_str(fcu: &fcu::Fcu, ty: TermId) -> bool {
    let mut visited = SmallVec::<[TermId; 16]>::new();
    type_may_contain_str_inner(fcu, ty, 0, &mut visited, None)
}

fn type_may_contain_str_inner(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: u32,
    visited: &mut SmallVec<[TermId; 16]>,
    env_args: Option<&[TermId]>,
) -> bool {
    use semantic_pool::{Primitive, Sort, TermData};
    if depth > 16 {
        return true;
    }
    if ty == TermId::STR || ty == TermId::ANY_TYPE {
        return true;
    }
    if env_args.is_none() {
        if visited.contains(&ty) {
            return false;
        }
        visited.push(ty);
    }
    let res = match fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Str) => true,
        TermData::Primitive(_) => false,
        TermData::Bound { index, sort, .. } => {
            if sort != Sort::Type {
                false
            } else if let Some(ea) = env_args
                && let Some(&resolved) = ea.get(index as usize)
                && resolved != ty
            {
                type_may_contain_str_inner(fcu, resolved, depth + 1, visited, None)
            } else {
                true
            }
        }
        TermData::Rigid { sort, .. } | TermData::Hole { sort, .. } => sort == Sort::Type,
        TermData::Optional(inner) | TermData::Pointer(inner) | TermData::Lift(inner) => {
            type_may_contain_str_inner(fcu, inner, depth + 1, visited, env_args)
        }
        TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| type_may_contain_str_inner(fcu, e, depth + 1, visited, env_args)),
        TermData::Record(fields) => fields
            .iter()
            .any(|&(_, fty)| type_may_contain_str_inner(fcu, fty, depth + 1, visited, env_args)),
        TermData::ErrorResult { errors, result } => {
            type_may_contain_str_inner(fcu, result, depth + 1, visited, env_args)
                || errors
                    .iter()
                    .any(|&e| type_may_contain_str_inner(fcu, e, depth + 1, visited, env_args))
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_may_contain_str_inner(fcu, result, depth + 1, visited, env_args)
                || type_may_contain_str_inner(fcu, errors, depth + 1, visited, env_args)
        }
        TermData::Computation { result, .. } => {
            type_may_contain_str_inner(fcu, result, depth + 1, visited, env_args)
        }
        TermData::NormalForm { args, .. } => args
            .iter()
            .any(|&a| type_may_contain_str_inner(fcu, a, depth + 1, visited, env_args)),
        TermData::Nominal { decl, args } => {
            if args
                .iter()
                .any(|&a| type_may_contain_str_inner(fcu, a, depth + 1, visited, env_args))
            {
                true
            } else if let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                let resolved_args: SmallVec<[TermId; 8]> = args
                    .iter()
                    .map(|&a| match (fcu.pool.view(a), env_args) {
                        (TermData::Bound { index, .. }, Some(ea)) => {
                            ea.get(index as usize).copied().unwrap_or(a)
                        }
                        _ => a,
                    })
                    .collect();
                let field_env = if resolved_args.is_empty() {
                    None
                } else {
                    Some(resolved_args.as_slice())
                };
                let mut found = false;
                if !hdr.fields.is_empty() {
                    for pair in fcu.pool.extra_slice(hdr.fields).chunks_exact(2) {
                        if type_may_contain_str_inner(
                            fcu,
                            TermId(pair[1]),
                            depth + 1,
                            visited,
                            field_env,
                        ) {
                            found = true;
                            break;
                        }
                    }
                }
                if !found && !hdr.variants.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.variants);
                    let mut i = 1usize;
                    'variants: while i + 2 < words.len() {
                        let fcount = words[i + 2] as usize;
                        i += 3;
                        for _ in 0..fcount {
                            if i + 1 < words.len() {
                                if type_may_contain_str_inner(
                                    fcu,
                                    TermId(words[i + 1]),
                                    depth + 1,
                                    visited,
                                    field_env,
                                ) {
                                    found = true;
                                    break 'variants;
                                }
                            }
                            i += 2;
                        }
                    }
                }
                found
            } else {
                false
            }
        }
        TermData::TraitObject { .. }
        | TermData::Closure { .. }
        | TermData::ContextualClosure { .. } => true,
        _ => false,
    };
    if env_args.is_none() {
        visited.pop();
    }
    res
}

fn pattern_is_irrefutable(body: BodyIrRef<'_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.pat_view(pat) {
        PatView::Wild | PatView::Unit => true,
        PatView::Binding { inner, .. } | PatView::Observe { inner, .. } => {
            inner.is_none() || pattern_is_irrefutable(body, inner)
        }
        PatView::Tuple(fields) => fields.iter().all(|f| pattern_is_irrefutable(body, f)),
        _ => false,
    }
}

/// If `impl_method` is a method inside a trait `impl`, resolve the corresponding trait member
/// `DeclId` (matching by member name) so trait-declared `ensures` postconditions are verified
/// against the `impl` body (Issue 0161).
pub(crate) fn resolve_impl_trait_member(fcu: &fcu::Fcu, impl_method: DeclId) -> Option<DeclId> {
    let meta = fcu.decls.meta(impl_method)?;
    let parent_decl = meta.parent.get()?;
    let impl_hdr = fcu.decls.impls.get(parent_decl.0)?;
    let trait_hdr = fcu.decls.traits.get(impl_hdr.trait_decl.0)?;
    for &raw_m in fcu.pool.extra_slice(trait_hdr.members) {
        let tm = DeclId(raw_m);
        if fcu.decls.meta(tm).is_some_and(|m| m.name == meta.name) {
            return Some(tm);
        }
    }
    None
}
