//! Sub-Verifier 2 — Two-Graph Memory Effects, Reachability `&r T`, Contract Boundaries &
//! `separated(param_i, param_j)` Alias-Disjointness (`04-downstream-no-package.md` §2.3,
//! `docs/resource-management/memory-effects.md`, `docs/resource-management/reachability.md`).

use body_ir::{
    AtomicMemoryEffectKind, BodyFlags, BodyIrRef, CompactOutcomesRef, EffectAbi, ExprId, ExprView,
    LocalIdx, MemSpecUnaryOp, MemoryRootKind, PatId, PatView,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, DeclFlags, DeclId, DiagId, DiagNote, FileId, MemoryEffect,
    ModuleId, PerThread, PurityTier, Severity, SourceSpan, StackBoundKind, TermId, VerifyFlags,
    VerifyKey,
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::affine_cleanup::{AffineCleanupOutput, DropEnvFootprint};
use crate::codec::{
    CallsiteBehaviorEntry, CallsiteBehaviorFlags, CleanupAction, DepStrength, FootprintEntry,
    FootprintKind, FootprintRootKind, ParamContractEntry, PointerParamAttrs, Projection,
    ReachSourceKind, ReachabilityEdge, SeparatedPair, TextRegionEntry, diag_code,
    join_memory_effect, join_purity_tier, join_stack_bound_kind,
};
use crate::ho_dosl::{
    CallEffectItem, CallMode, CallSpec, CapKind, CapStore, FIELD_CALL_IMMORTAL_REACH,
    FIELD_CALL_NONESCAPING, FIELD_CALL_REPEATABLE, SubContractViolation, ViewRelationSolver,
    ViewSlot, ViewTerm, check_sub_contract,
};
use crate::provider::{
    CalleeOracle, VerifyBodyProvider, extract_direct_callee_decl, type_contains_volatile,
    type_is_enum, type_is_pointer,
};

#[derive(Clone, Copy)]
enum ViewRoot<T> {
    Input(T),
    Env(u32),
    GlobalStatic(DeclId),
    RootRegion(MemoryRootKind),
}

type ViewInputs = Vec<(ViewRoot<usize>, Projection)>;

type ViewMemo = FxHashMap<DeclId, Option<ViewInputs>>;

fn view_call_args(body: BodyIrRef<'_>, expr: ExprId) -> Vec<(usize, ExprId)> {
    match body.expr_view(expr) {
        ExprView::CallSimple { arguments, .. } => arguments.iter().enumerate().collect(),
        ExprView::Call { arguments, .. } => arguments
            .iter()
            .map(|a| (a.parameter as usize, a.value))
            .collect(),
        _ => unreachable!(),
    }
}

fn footprint_subsumed(actual: &FootprintEntry, allowed: &[FootprintEntry]) -> bool {
    allowed.iter().any(|a| {
        a.kind == actual.kind
            && ((a.root_kind == actual.root_kind
                && a.slot == actual.slot
                && a.field_or_target.covers(&actual.field_or_target))
                || (a.root_kind == FootprintRootKind::RootRegion
                    && (a.slot == MemoryRootKind::External as u32
                        || (a.slot == MemoryRootKind::Global as u32
                            && actual.root_kind == FootprintRootKind::GlobalStatic
                            && a.field_or_target == Projection::Whole))))
    })
}

/// Output produced by Sub-Verifier 2 (`memory_effects`).
#[derive(Clone, Debug)]
pub struct MemoryEffectOutput {
    pub memory_effect: MemoryEffect,
    pub purity_tier: PurityTier,
    pub footprint: Vec<FootprintEntry>,
    pub reachability: Vec<ReachabilityEdge>,
    pub param_contracts: Vec<ParamContractEntry>,
    pub separated_pairs: Vec<SeparatedPair>,
    pub callsite_behaviors: Vec<CallsiteBehaviorEntry>,
    pub callee_text_regions: Vec<TextRegionEntry>,
    pub callee_max_stack_bytes: u32,
    pub callee_stack_bound: StackBoundKind,
    pub clears_terminates: bool,
    pub clears_no_trap: bool,
    pub clears_no_free: bool,
    pub clears_no_sync: bool,
    pub may_abort_oom: bool,
    pub has_non_direct_effect: bool,
    pub has_dynamic_call: bool,
    pub has_callee_text_provenance: bool,
    pub observed_effects: Vec<DeclId>,
    pub first_error: Option<DiagId>,
}

impl Default for MemoryEffectOutput {
    fn default() -> Self {
        Self {
            memory_effect: MemoryEffect::None,
            purity_tier: PurityTier::P5,
            footprint: Vec::new(),
            reachability: Vec::new(),
            param_contracts: Vec::new(),
            separated_pairs: Vec::new(),
            callsite_behaviors: Vec::new(),
            callee_text_regions: Vec::new(),
            callee_max_stack_bytes: 0,
            callee_stack_bound: StackBoundKind::ExactBounded,
            clears_terminates: false,
            clears_no_trap: false,
            clears_no_free: false,
            clears_no_sync: false,
            may_abort_oom: false,
            has_non_direct_effect: false,
            has_dynamic_call: false,
            has_callee_text_provenance: false,
            observed_effects: Vec::new(),
            first_error: None,
        }
    }
}

impl std::fmt::Display for MemoryEffectOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(memory-effect-output :mem {:?} :purity {:?} :fp {} :reach {} :err {})",
            self.memory_effect,
            self.purity_tier,
            self.footprint.len(),
            self.reachability.len(),
            self.first_error.is_some()
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ResourceNodeId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ResourceOrigin {
    Param(u32),
    EnvParam(u32),
    Local(LocalIdx),
    Temporary(ExprId),
    HeapAlloc(ExprId),
    GlobalStatic(DeclId),
    Constant,
    RootRegion(MemoryRootKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KillReason {
    ScopeExit,
    ExplicitKill,
    TemporaryEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AliveState {
    Alive,
    Dead {
        kill_expr: ExprId,
        reason: KillReason,
    },
}

/// Sentinel `FootprintEntry::field_or_target` indicating an interior sub-view projection
/// (such as `kill(self.buffer())` on container reallocation) that invalidates views derived
/// via `&self...` reachability without invalidating the container handle pointer `*self` itself.
pub(crate) const INTERIOR_SUBVIEW_FIELD: Projection = Projection::Interior;

/// Sentinel `ReachabilityEdge::field_index` indicating `&param.*` (dereferenced value provenance),
/// e.g. `Slice.as_ptr(*self) -> &self.* *T`: when the caller passes `local.ref`, the returned view
/// reaches the provenance carried BY `local`'s value (`state.local_deps[local]`), not the stack
/// slot of `local` itself.
pub(crate) const DEREF_VALUE_PROVENANCE_FIELD: Projection = Projection::DerefValue;

/// Sentinel `ReachabilityEdge::field_index` for parametric element provenance:
/// a generic callee taking `*Container<T>` / `*T` and returning a type containing `T`
/// propagates `local_deps[container]` (or `adep` for a param) ONLY when the instantiated
/// return type can hold a pointer or view (`type_can_hold_pointer_or_view(call_ret_ty)`).
pub(crate) const PARAMETRIC_ELEM_PROVENANCE_FIELD: Projection = Projection::ParametricElement;

/// Sentinel `ReachabilityEdge::field_index` for parametric value provenance:
/// a generic callee taking a value containing `T` (e.g. `?T`, `T`) and returning a type
/// containing `T` propagates `arg_deps[slot]` ONLY when the instantiated return type can
/// hold a pointer or view (`type_can_hold_pointer_or_view(call_ret_ty)`).
pub(crate) const PARAMETRIC_VALUE_PROVENANCE_FIELD: Projection = Projection::ParametricValue;

/// Collect all polymorphic type parameters (`Bound` / `Rigid`) appearing in value positions of `ty`
/// (excluding targets of `TermData::Pointer(_)`, since returning `*T` / `?*T` borrows storage
/// rather than copying out a `T` value).
fn collect_value_type_params(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: u32,
    out: &mut SmallVec<[TermId; 4]>,
) {
    use semantic_pool::TermData;
    if depth > 8 {
        return;
    }
    match fcu.pool.view(ty) {
        TermData::Bound { .. } | TermData::Rigid { .. } => {
            if !out.contains(&ty) {
                out.push(ty);
            }
        }
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => {
            collect_value_type_params(fcu, inner, depth + 1, out);
        }
        TermData::ErrorResult { errors, result } => {
            collect_value_type_params(fcu, result, depth + 1, out);
            for e in errors {
                collect_value_type_params(fcu, e, depth + 1, out);
            }
        }
        TermData::DeferredErrorResult { errors, result } => {
            collect_value_type_params(fcu, result, depth + 1, out);
            collect_value_type_params(fcu, errors, depth + 1, out);
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => {
            for e in elems {
                collect_value_type_params(fcu, e, depth + 1, out);
            }
        }
        TermData::ValListConcat { parts, .. } => {
            for p in parts {
                collect_value_type_params(fcu, p, depth + 1, out);
            }
        }
        TermData::Record(fields) | TermData::ValRecord(fields) => {
            for (_, fty) in fields {
                collect_value_type_params(fcu, fty, depth + 1, out);
            }
        }
        TermData::Closure { environment, .. } => {
            for e in environment {
                collect_value_type_params(fcu, e, depth + 1, out);
            }
        }
        TermData::ContextualClosure { context, .. } => {
            collect_value_type_params(fcu, context, depth + 1, out);
        }
        TermData::ClosureContextValue(elems) => {
            for e in elems {
                collect_value_type_params(fcu, e, depth + 1, out);
            }
        }
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => {
            for a in args {
                collect_value_type_params(fcu, a, depth + 1, out);
            }
        }
        TermData::ComptimeCall {
            type_args, args, ..
        } => {
            for a in type_args {
                collect_value_type_params(fcu, a, depth + 1, out);
            }
            for a in args {
                collect_value_type_params(fcu, a, depth + 1, out);
            }
        }
        TermData::AssociatedType { subject, args, .. } => {
            collect_value_type_params(fcu, subject, depth + 1, out);
            for a in args {
                collect_value_type_params(fcu, a, depth + 1, out);
            }
        }
        TermData::AssociatedTypeCall {
            subject,
            args,
            call_args,
            ..
        } => {
            collect_value_type_params(fcu, subject, depth + 1, out);
            for a in args {
                collect_value_type_params(fcu, a, depth + 1, out);
            }
            for a in call_args {
                collect_value_type_params(fcu, a, depth + 1, out);
            }
        }
        TermData::FieldType { subject, .. } | TermData::VariantFieldType { subject, .. } => {
            collect_value_type_params(fcu, subject, depth + 1, out);
        }
        TermData::TupleAppend { tuple, element } => {
            collect_value_type_params(fcu, tuple, depth + 1, out);
            collect_value_type_params(fcu, element, depth + 1, out);
        }
        // Do NOT descend into `TermData::Pointer(_)` in return position: returning `*T` / `?*T`
        // creates a storage borrow that must be explicitly declared via `&self.buffer()`.
        _ => {}
    }
}

fn term_contains_any_tparam(fcu: &fcu::Fcu, ty: TermId, tparams: &[TermId], depth: u32) -> bool {
    term_contains_any_tparam_shifted(fcu, ty, tparams, 0, depth)
}

fn term_contains_any_tparam_shifted(
    fcu: &fcu::Fcu,
    ty: TermId,
    tparams: &[TermId],
    binder_shift: u32,
    depth: u32,
) -> bool {
    use semantic_pool::TermData;
    if depth > 8 {
        return false;
    }
    if binder_shift == 0 {
        if tparams.contains(&ty) {
            return true;
        }
    } else {
        match fcu.pool.view(ty) {
            TermData::Rigid { .. } => {
                if tparams.contains(&ty) {
                    return true;
                }
            }
            TermData::Bound {
                depth: d,
                index,
                sort,
            } => {
                if d >= binder_shift
                    && tparams.iter().any(|&tp| {
                        matches!(
                            fcu.pool.view(tp),
                            TermData::Bound {
                                depth: outer_d,
                                index: outer_idx,
                                sort: outer_sort,
                            } if outer_d == d - binder_shift
                                && outer_idx == index
                                && outer_sort == sort
                        )
                    })
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    match fcu.pool.view(ty) {
        TermData::Pointer(inner)
        | TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. }
        | TermData::PureFunction(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::ComptimeFunction(inner)
        | TermData::AbiFunction { inner, .. }
        | TermData::NormalFormFunction { inner, .. } => {
            term_contains_any_tparam_shifted(fcu, inner, tparams, binder_shift, depth + 1)
        }
        TermData::Function { params, result } => {
            let next_shift = binder_shift.saturating_add(1);
            term_contains_any_tparam_shifted(fcu, result, tparams, next_shift, depth + 1)
                || params.into_iter().any(|p| {
                    term_contains_any_tparam_shifted(fcu, p.ty, tparams, next_shift, depth + 1)
                })
        }
        TermData::ErrorResult { errors, result } => {
            term_contains_any_tparam_shifted(fcu, result, tparams, binder_shift, depth + 1)
                || errors.into_iter().any(|e| {
                    term_contains_any_tparam_shifted(fcu, e, tparams, binder_shift, depth + 1)
                })
        }
        TermData::DeferredErrorResult { errors, result } => {
            term_contains_any_tparam_shifted(fcu, result, tparams, binder_shift, depth + 1)
                || term_contains_any_tparam_shifted(fcu, errors, tparams, binder_shift, depth + 1)
        }
        TermData::Tuple(elems)
        | TermData::ValTuple(elems)
        | TermData::ClosureContextValue(elems) => elems
            .into_iter()
            .any(|e| term_contains_any_tparam_shifted(fcu, e, tparams, binder_shift, depth + 1)),
        TermData::ValListConcat { parts, .. } => parts
            .into_iter()
            .any(|p| term_contains_any_tparam_shifted(fcu, p, tparams, binder_shift, depth + 1)),
        TermData::Record(fields) | TermData::ValRecord(fields) => {
            fields.into_iter().any(|(_, fty)| {
                term_contains_any_tparam_shifted(fcu, fty, tparams, binder_shift, depth + 1)
            })
        }
        TermData::Closure { environment, .. } => environment
            .into_iter()
            .any(|e| term_contains_any_tparam_shifted(fcu, e, tparams, binder_shift, depth + 1)),
        TermData::ContextualClosure { context, .. } => {
            term_contains_any_tparam_shifted(fcu, context, tparams, binder_shift, depth + 1)
        }
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => args
            .into_iter()
            .any(|a| term_contains_any_tparam_shifted(fcu, a, tparams, binder_shift, depth + 1)),
        TermData::ComptimeCall {
            type_args, args, ..
        } => {
            type_args
                .into_iter()
                .any(|a| term_contains_any_tparam_shifted(fcu, a, tparams, binder_shift, depth + 1))
                || args.into_iter().any(|a| {
                    term_contains_any_tparam_shifted(fcu, a, tparams, binder_shift, depth + 1)
                })
        }
        TermData::AssociatedType { subject, args, .. } => {
            term_contains_any_tparam_shifted(fcu, subject, tparams, binder_shift, depth + 1)
                || args.into_iter().any(|a| {
                    term_contains_any_tparam_shifted(fcu, a, tparams, binder_shift, depth + 1)
                })
        }
        TermData::AssociatedTypeCall {
            subject,
            args,
            call_args,
            ..
        } => {
            term_contains_any_tparam_shifted(fcu, subject, tparams, binder_shift, depth + 1)
                || args.into_iter().any(|a| {
                    term_contains_any_tparam_shifted(fcu, a, tparams, binder_shift, depth + 1)
                })
                || call_args.into_iter().any(|a| {
                    term_contains_any_tparam_shifted(fcu, a, tparams, binder_shift, depth + 1)
                })
        }
        TermData::FieldType { subject, .. } | TermData::VariantFieldType { subject, .. } => {
            term_contains_any_tparam_shifted(fcu, subject, tparams, binder_shift, depth + 1)
        }
        TermData::TupleAppend { tuple, element } => {
            term_contains_any_tparam_shifted(fcu, tuple, tparams, binder_shift, depth + 1)
                || term_contains_any_tparam_shifted(fcu, element, tparams, binder_shift, depth + 1)
        }
        _ => false,
    }
}

/// Returns `true` iff `ty` is a callable type (`fn`, `%c fn`, closure) whose return type mentions
/// any opaque type parameter in `tparams` (e.g. `f: %c fn(*i32) -> R` or `f: %c fn(T) -> ?U`).
fn callable_param_returns_any_tparam(
    fcu: &fcu::Fcu,
    ty: TermId,
    tparams: &[TermId],
    depth: u32,
) -> bool {
    use semantic_pool::TermData;
    if depth > 12 {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Lift(inner)
        | TermData::Optional(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::RefinedCallback { base: inner, .. }
        | TermData::PureFunction(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::ComptimeFunction(inner)
        | TermData::AbiFunction { inner, .. }
        | TermData::NormalFormFunction { inner, .. } => {
            callable_param_returns_any_tparam(fcu, inner, tparams, depth + 1)
        }
        TermData::ContextualClosure { signature, .. } | TermData::Closure { signature, .. } => {
            callable_param_returns_any_tparam(fcu, signature, tparams, depth + 1)
        }
        TermData::Function { result, .. } => {
            // Entering a nested `TermData::Function` shifts outer `Bound` De Bruijn depths by +1
            // (matching `TypeEvalScope::shifted_by(1)` in `fcu_elab/src/sigs.rs`).
            term_contains_any_tparam_shifted(fcu, result, tparams, 1, 0)
        }
        _ => false,
    }
}

/// Synthesize parametric element/value provenance edges for generic signatures whose return type
/// contains an opaque type parameter `T` (`Bound`/`Rigid`) shared with one or more input parameters
/// (or produced via a higher-order callback parameter returning `T`, Issue 0103).
pub(crate) fn append_parametric_reachability(
    fcu: &fcu::Fcu,
    sig_term: TermId,
    reachability: &mut Vec<ReachabilityEdge>,
) {
    use semantic_pool::{Primitive, TermData};
    let has_explicit_param_reach = reachability
        .iter()
        .any(|e| e.source_kind == ReachSourceKind::Param);
    let mut cur = sig_term;
    let (params, result) = loop {
        match fcu.pool.view(cur) {
            TermData::Function { params, result } => break (params, result),
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::NormalFormFunction { inner, .. } => cur = inner,
            _ => return,
        }
    };
    let mut ret_tparams: SmallVec<[TermId; 4]> = SmallVec::new();
    collect_value_type_params(fcu, result, 0, &mut ret_tparams);
    // Issue 0211: a generic function returning `*T` / `?*T` / `!E *T` (such as
    // `Box.into_raw(self) -> *T` or `Box.leak(self) -> *T`) gives the caller dereference access
    // to any views stored inside `T` (`T = *i32`, `T = str`). Collect pointer-target type params
    // separately so by-value parameters carrying `T` propagate `PARAMETRIC_VALUE_PROVENANCE_FIELD`
    // without polluting `collect_value_type_params` (which `classify_container_store` uses to
    // distinguish `*T` comparisons like `Ord.cmp(*T, *T)` from container stores).
    let mut all_ret_tparams: SmallVec<[TermId; 4]> = SmallVec::new();
    collect_all_type_params(fcu, result, 0, &mut all_ret_tparams);
    let ptr_ret_tparams: SmallVec<[TermId; 4]> = all_ret_tparams
        .into_iter()
        .filter(|tp| !ret_tparams.contains(tp))
        .collect();
    if ret_tparams.is_empty() && ptr_ret_tparams.is_empty() {
        return;
    }
    let param_vec: SmallVec<[semantic_pool::ParamSpec; 8]> = params.into_iter().collect();
    let has_ret_producing_callback = param_vec
        .iter()
        .any(|p| callable_param_returns_any_tparam(fcu, p.ty, &ret_tparams, 0));

    for (slot_idx, param) in param_vec.iter().enumerate() {
        let is_ret_callback = callable_param_returns_any_tparam(fcu, param.ty, &ret_tparams, 0);
        if has_explicit_param_reach {
            // When explicit `&param` reachability is already declared (e.g. `Box.with_ref(*self, f) -> &self.pointee() R`),
            // only add parametric reachability for callbacks returning `R` whose captures the caller owns.
            if !is_ret_callback
                || reachability.iter().any(|e| {
                    e.source_kind == ReachSourceKind::Param && e.param_slot == slot_idx as u32
                })
            {
                continue;
            }
            let edge = ReachabilityEdge {
                source_kind: ReachSourceKind::Param,
                param_slot: slot_idx as u32,
                field_index: PARAMETRIC_VALUE_PROVENANCE_FIELD,
                strength: DepStrength::Alive,
            };
            if !reachability.contains(&edge) {
                reachability.push(edge);
            }
            continue;
        }

        let field_index = match fcu.pool.view(param.ty) {
            TermData::Pointer(inner) => {
                if term_contains_any_tparam(fcu, inner, &ret_tparams, 0) {
                    PARAMETRIC_ELEM_PROVENANCE_FIELD
                } else if has_ret_producing_callback {
                    // Issue 0103: a HOF like `pass_through(x: *i32, f: %c fn(*i32) -> R) -> R`
                    // or `peek_with(*self, f: %c fn(*T) -> R) -> ?R` can return a pointer/view
                    // derived directly from `x`/`self` through `f`.
                    PARAMETRIC_VALUE_PROVENANCE_FIELD
                } else {
                    continue;
                }
            }
            _ => {
                let is_plain_scalar = matches!(
                    fcu.pool.view(param.ty),
                    TermData::Primitive(
                        Primitive::Bool
                            | Primitive::Char
                            | Primitive::Symbol
                            | Primitive::Integer
                            | Primitive::Float
                            | Primitive::Unit
                            | Primitive::Void
                            | Primitive::Never
                            | Primitive::Type
                            | Primitive::MemoryEffect
                            | Primitive::I8
                            | Primitive::I16
                            | Primitive::I32
                            | Primitive::I64
                            | Primitive::I128
                            | Primitive::U8
                            | Primitive::U16
                            | Primitive::U32
                            | Primitive::U64
                            | Primitive::U128
                            | Primitive::SizedInt { .. }
                            | Primitive::Isize
                            | Primitive::Usize
                            | Primitive::F16
                            | Primitive::Bf16
                            | Primitive::F32
                            | Primitive::F64
                            | Primitive::BitVec(_)
                    )
                );
                if term_contains_any_tparam(fcu, param.ty, &ret_tparams, 0)
                    || term_contains_any_tparam(fcu, param.ty, &ptr_ret_tparams, 0)
                    || is_ret_callback
                    || (has_ret_producing_callback && !is_plain_scalar)
                {
                    PARAMETRIC_VALUE_PROVENANCE_FIELD
                } else {
                    continue;
                }
            }
        };
        let edge = ReachabilityEdge {
            source_kind: ReachSourceKind::Param,
            param_slot: slot_idx as u32,
            field_index,
            strength: DepStrength::Alive,
        };
        if !reachability.contains(&edge) {
            reachability.push(edge);
        }
    }
}

#[derive(Clone, Debug)]
struct ResourceNode {
    origin: ResourceOrigin,
    alive: AliveState,
    generation: u32,
    gen_bump_expr: ExprId,
    interior_generation: u32,
    nested_generation: u32,
    interior_gen_bump_expr: ExprId,
    interior_kills: Vec<(Projection, u32, u8, u8, ExprId)>,
    /// Whole-value overwrite/rebind epoch (bumped on `AssignLocal`/`AssignPlace`/`WritePtr`
    /// overwriting a `Drop`-owning resource or whole-slot `kill`, NOT on interior buffer
    /// reallocations like `ArenaAllocator.allocate` during `String.push_str`; Issue 0089).
    rebind_generation: u32,
    rebind_bump_expr: ExprId,
    reallocated: bool,
    layout_epoch: u32,
    layout_writes: Vec<(Projection, u32, ExprId)>,
    decl_expr: ExprId,
    is_enum: bool,
    /// When `Some(depth)`, this node represents a lexical-block/loop-iteration-scoped stack
    /// backing slot (e.g., by-value `x.dyn(Trait)` `dyn_box`) that cannot escape into any
    /// destination at a shallower scope depth (`< depth`).
    scoped_stack_depth: Option<u32>,
    contains: SmallVec<[ResourceNodeId; 4]>,
}

impl ResourceNode {
    fn view_generation(&self, dep: &ViewDep) -> u32 {
        if dep.nested || dep.buffer_depth >= 2 {
            self.nested_generation
        } else {
            self.interior_generation
        }
    }

    // Track interior buffer kills per projected field and allocation depth range
    // `[min_depth..=max_depth]` so:
    // - reallocating one sibling inline field (`self.items.push(...)`) does not invalidate
    //   views of a disjoint inline field (`self.gate.lock()` / `self.gates[i].lock()`, #0385/#0389);
    // - reallocating an inner container buffer (`guard.as_ptr().push(...)` at depth 2) does not
    //   invalidate an outer-buffer guard at depth 1 (#0390), while still invalidating depth-2
    //   views into that inner buffer (`guard.as_ptr().as_slice()`).
    fn record_interior_kill(
        &mut self,
        field: &Projection,
        epoch: u32,
        min_depth: u8,
        max_depth: u8,
        site: ExprId,
    ) {
        self.interior_generation = self.interior_generation.max(epoch);
        if max_depth >= 2 {
            self.nested_generation = self.nested_generation.max(epoch);
        }
        self.interior_gen_bump_expr = site;
        self.reallocated = true;
        if let Some((_, previous, _, _, cause)) = self
            .interior_kills
            .iter_mut()
            .find(|(f, _, lo, hi, _)| f == field && *lo == min_depth && *hi == max_depth)
        {
            if epoch > *previous {
                *previous = epoch;
                *cause = site;
            }
        } else {
            self.interior_kills
                .push((field.clone(), epoch, min_depth, max_depth, site));
        }
    }

    fn interior_invalidation(&self, dep: &ViewDep) -> Option<ExprId> {
        let ig = dep.interior_generation?;
        if ig == self.view_generation(dep) {
            return None;
        }
        let can_use_field = !dep.field_aliased
            && !dep.from_connect
            && !matches!(dep.field, Projection::DerefPath(_));
        let dep_depth = dep.effective_buffer_depth();
        let matched = self
            .interior_kills
            .iter()
            .filter(|(field, epoch, min_depth, max_depth, _)| {
                *epoch > ig
                    && dep_depth >= *min_depth
                    && dep_depth <= *max_depth
                    && (!can_use_field || !field.disjoint(&dep.field))
            })
            .max_by_key(|(_, epoch, _, _, _)| *epoch)
            .map(|(_, _, _, _, site)| *site);
        if matched.is_some() {
            return matched;
        }
        if self.interior_kills.is_empty() {
            Some(self.interior_gen_bump_expr)
        } else {
            None
        }
    }

    // Keep the latest write per storage projection. An epoch alone loses
    // which sibling was replaced, especially after a branch join.
    fn record_layout_write(&mut self, field: &Projection, epoch: u32, site: ExprId) {
        self.layout_epoch = self.layout_epoch.max(epoch);
        if let Some((_, previous, cause)) =
            self.layout_writes.iter_mut().find(|(f, _, _)| f == field)
        {
            if epoch > *previous {
                *previous = epoch;
                *cause = site;
            }
        } else {
            self.layout_writes.push((field.clone(), epoch, site));
        }
    }

    fn layout_invalidation(&self, dep: &ViewDep) -> Option<ExprId> {
        if dep.strength != DepStrength::LayoutStable || dep.layout_epoch == self.layout_epoch {
            return None;
        }
        self.layout_writes
            .iter()
            .filter(|(field, epoch, _)| *epoch > dep.layout_epoch && !field.disjoint(&dep.field))
            .max_by_key(|(_, epoch, _)| *epoch)
            .map(|(_, _, site)| *site)
    }
}

/// Dependency edge in $G_D$ carried by a pointer, view, or aggregate value.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ViewDep {
    node: ResourceNodeId,
    generation: u32,
    interior_generation: Option<u32>,
    nested: bool,
    /// Anchored `ResourceNode::rebind_generation` for runtime-dependent environment handles
    /// (`ArenaAllocator`, etc., Issue 0089): invalidated on rebind/overwrite/kill of the env
    /// local, NOT on ordinary allocator calls (`push_str` -> `arena.allocate`).
    rebind_generation: Option<u32>,
    layout_epoch: u32,
    field: Projection,
    strength: DepStrength,
    origin_expr: ExprId,
    /// `true` iff this pointer/view was loaded through an indirect memory dereference
    /// (e.g. `pp.*`, `self.log.*`, `env.out.*`). Dereferencing an indirect pointer
    /// accesses memory outside LLVM's direct `memory(argmem: ...)` parameter region (Issue 0032).
    indirect_deref: bool,
    /// `true` iff this dependency was stored into a container as an element-level borrowed view
    /// via `connect(value, container)` / container-store propagation (e.g. `v.push(s.as_str())`),
    /// rather than representing the container's own backing storage (`v.as_slice()`). Overwriting
    /// or reallocating the container's interior buffer never kills element-connected views' own
    /// backing allocations (Issue 0163).
    from_connect: bool,
    /// `true` for a loaded or opaque target, including a pointer/view stored inside a by-value
    /// struct/tuple field (e.g. `pr.a` on `pr: Pair { a: *i32, b: *i32 }`), rather than taking a
    /// direct sub-field address (`pt.x.ref` or `p.x` on `p: *Point`). Disjoint container fields
    /// do NOT imply disjoint target pointees in `verify_separated` (Issue 0178).
    loaded_ptr: bool,
    /// `true` iff this dependency was loaded from a stored pointer/view field or opaque
    /// call whose provenance may alias a disjoint sibling inline field of `node`.
    /// Unlike `loaded_ptr` (which also guards `verify_separated` against same-container
    /// index aliasing such as `v.get_ref(i).unwrap()` vs `v.get_ref(j).unwrap()`), passing
    /// an already-derived container interior view through `.unwrap()` or `.lock()` does
    /// NOT introduce cross-field aliasing with disjoint sibling inline fields.
    field_aliased: bool,
    /// Allocation nesting depth of this interior view relative to `node` (`0` for inline
    /// storage, `1` for direct owned buffer elements such as `self.lanes[i]` or its inline
    /// lock guard, `2` for buffers owned by depth-1 elements such as `guard.as_ptr().as_slice()`).
    buffer_depth: u8,
    /// Abstract symbolic trait `spec fn` view `(trait_decl, member_ordinal)` when this
    /// dependency originated from a generic trait call (`T.as(Trait).method(...)`) whose
    /// signature promised `&Self.as(Trait).view(self)` (Issue #0414).
    abstract_view: Option<(DeclId, u32)>,
    /// `true` iff this dependency tracks an explicitly-annotated `&param`/`&env` non-pointer
    /// descriptor handle (such as `StackPool.acquire_stack -> &self !StackPoolErr StackSlot`,
    /// DR-0018 / Issue 0330) whose concrete nominal type has no raw `*T` fields.
    explicit_handle: bool,
}

impl ViewDep {
    #[inline]
    fn alive(node: ResourceNodeId, origin_expr: ExprId) -> Self {
        Self {
            node,
            generation: 0,
            interior_generation: None,
            nested: false,
            rebind_generation: None,
            layout_epoch: 0,
            field: Projection::Whole,
            strength: DepStrength::Alive,
            origin_expr,
            indirect_deref: false,
            from_connect: false,
            loaded_ptr: false,
            field_aliased: false,
            buffer_depth: 0,
            abstract_view: None,
            explicit_handle: false,
        }
    }

    #[inline]
    fn effective_buffer_depth(&self) -> u8 {
        if self.nested {
            self.buffer_depth.max(2)
        } else {
            self.buffer_depth.max(1)
        }
    }
}

type DepSet = SmallVec<[ViewDep; 4]>;

/// Collect writes before invalidating any actual argument. A single call
/// may also read the same place. Interior buffers are tracked per owner,
/// while a layout dependency belongs to a particular projected slot.
#[derive(Default)]
struct CallWrites {
    owners: SmallVec<[ResourceNodeId; 8]>,
    opaque_paths: SmallVec<[(ResourceNodeId, Projection); 4]>,
    layouts: SmallVec<[(ResourceNodeId, Projection); 4]>,
}

impl CallWrites {
    fn layout(&mut self, node: ResourceNodeId, path: Projection) {
        if !self.layouts.iter().any(|(n, p)| *n == node && *p == path) {
            self.layouts.push((node, path));
        }
    }

    fn write(&mut self, dep: &ViewDep, path: &Projection) {
        if dep.strength != DepStrength::LayoutStable && !dep.from_connect {
            self.layout(dep.node, path.clone());
        }
    }

    fn opaque_arg(&mut self, dep: &ViewDep) {
        if !self.owners.contains(&dep.node) {
            self.owners.push(dep.node);
        }
        self.opaque_paths.push((dep.node, dep.field.clone()));
        self.write(dep, &dep.field);
    }

    fn unknown_alias(&mut self, node: ResourceNodeId) {
        if !self.owners.contains(&node) {
            self.owners.push(node);
        }
        self.opaque_paths.push((node, Projection::Whole));
        self.layout(node, Projection::Whole);
    }

    fn apply_layouts(&self, state: &mut TwoGraphState, site: ExprId) {
        for (node, path) in &self.layouts {
            state.invalidate_layout_at(*node, path, site);
        }
    }
}

fn insert_dep(set: &mut DepSet, dep: ViewDep) {
    if let Some(existing) = set.iter_mut().find(|d| {
        d.node == dep.node
            && d.field == dep.field
            && d.strength == dep.strength
            && d.nested == dep.nested
            && d.buffer_depth == dep.buffer_depth
            && d.origin_expr == dep.origin_expr
    }) {
        // Keep the earliest (stalest) generation/epoch when merging across loop iterations
        // so loop-carried invalidations are never masked, without accumulating duplicates.
        existing.generation = existing.generation.min(dep.generation);
        existing.interior_generation = match (existing.interior_generation, dep.interior_generation)
        {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        existing.rebind_generation = match (existing.rebind_generation, dep.rebind_generation) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        existing.layout_epoch = existing.layout_epoch.min(dep.layout_epoch);
        existing.indirect_deref |= dep.indirect_deref;
        existing.from_connect &= dep.from_connect;
        existing.loaded_ptr |= dep.loaded_ptr;
        existing.field_aliased |= dep.field_aliased;
        existing.explicit_handle |= dep.explicit_handle;
        return;
    }
    set.push(dep);
}

fn union_deps(dst: &mut DepSet, src: &[ViewDep]) {
    for d in src {
        insert_dep(dst, d.clone());
    }
}

/// Snapshot `(gen_valid, interior_valid, layout_valid)` for each `ViewDep` in `deps`
/// relative to its branch-local `TwoGraphState` before a CFG join (`if` / `match`).
fn snapshot_dep_validity(
    branch_state: &TwoGraphState,
    deps: &DepSet,
) -> SmallVec<[(bool, bool, bool); 4]> {
    deps.iter()
        .map(|d| {
            let Some(node) = branch_state.nodes.get(d.node.0 as usize) else {
                return (false, false, false);
            };
            let gen_ok = node.alive == AliveState::Alive && d.generation == node.generation;
            let int_ok = node.interior_invalidation(d).is_none()
                && d.rebind_generation
                    .is_none_or(|rg| rg == node.rebind_generation);
            let lay_ok = node.layout_invalidation(d).is_none();
            (gen_ok, int_ok, lay_ok)
        })
        .collect()
}

/// Re-anchor `ViewDep`s that were valid at the end of a branch to the post-join `merged_state`
/// generations/epochs so a kill in one branch does not falsely invalidate a valid view returned
/// from a sibling branch (while preserving any view that was already invalid inside its own branch).
fn reanchor_valid_deps(
    merged_state: &TwoGraphState,
    mut deps: DepSet,
    valid_flags: &[(bool, bool, bool)],
) -> DepSet {
    for (d, &(gen_ok, int_ok, lay_ok)) in deps.iter_mut().zip(valid_flags.iter()) {
        if let Some(node) = merged_state.nodes.get(d.node.0 as usize) {
            if gen_ok && node.alive == AliveState::Alive {
                d.generation = node.generation;
            }
            if int_ok && d.interior_generation.is_some() {
                d.interior_generation = Some(node.view_generation(d));
            }
            if int_ok && d.rebind_generation.is_some() {
                d.rebind_generation = Some(node.rebind_generation);
            }
            if lay_ok && d.strength == DepStrength::LayoutStable {
                d.layout_epoch = node.layout_epoch;
            }
        }
    }
    deps
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PathFact {
    Local(LocalIdx),
    Entry(ExprId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ArmInvalidationKind {
    Whole,
    Interior,
    Layout,
}

#[derive(Clone, Debug)]
struct MemLoopFrame {
    identity: LocalIdx,
    entry_scope_depth: usize,
    break_states: Vec<TwoGraphState>,
    continue_states: Vec<TwoGraphState>,
}

#[derive(Clone, Debug)]
struct TwoGraphState {
    env_param_nodes: Vec<ResourceNodeId>,
    nodes: Vec<ResourceNode>,
    /// Per-local dependency sets in $G_D$ carried by the local's value.
    local_deps: Vec<DepSet>,
    /// Per-local `LayoutStable` dependencies for taking the in-place address (`local.ref`) of a
    /// pattern binding inside an enum variant payload, kept strictly separate from `local_deps` so
    /// moving/copying a payload value out of an enum (`self match { .occupied(e) => e }`) never
    /// attaches the enclosing enum slot's `LayoutStable` dependency to the moved-out value.
    local_slot_layout_deps: Vec<DepSet>,
    /// Per-local set of callable parameter indices whose borrowed pointer/view parameter flows
    /// into the callable's return value (Option (a) non-borrowing callable contract, Issue 0103).
    local_callable_borrows: Vec<SmallVec<[u32; 4]>>,
    /// Per-local known closure captured-resource invalidations (`Some([])` = analyzed read-only
    /// local closure; `None` = unknown/opaque callable; Issue 0282).
    local_closure_invalidations: Vec<Option<SmallVec<[(ResourceNodeId, ArmInvalidationKind); 4]>>>,
    /// Per-local flag indicating the local holds a callable proven to satisfy `nonescaping_args` (Issue #0412).
    local_nonescaping_args: Vec<bool>,
    /// Lexical scope stack tracking locals declared in each block (for scope-exit kills).
    scopes: Vec<SmallVec<[LocalIdx; 8]>>,
    prep_scopes: SmallVec<[usize; 4]>,
    /// Parallel scope stack tracking block/loop-iteration-scoped synthetic stack nodes
    /// (e.g., by-value `x.dyn(Trait)` backing slots) killed at scope exit after local dropck.
    scoped_nodes: Vec<SmallVec<[ResourceNodeId; 4]>>,
    /// Maps `LocalIdx` -> its own `ResourceNodeId` in $G_R$.
    local_nodes: Vec<ResourceNodeId>,
    /// Maps static `DeclId` -> its `ResourceNodeId`.
    static_nodes: FxHashMap<DeclId, ResourceNodeId>,
    /// Statics initialized along all paths reaching this point in the current function.
    initialized_statics: FxHashSet<DeclId>,
    /// Statement-scoped rvalue temporary nodes killed at the end of the enclosing statement.
    stmt_temps: Vec<ResourceNodeId>,
    /// Fixed root region nodes (`MemoryRootKind`).
    root_region_nodes: [ResourceNodeId; 7],
    constant_node: ResourceNodeId,
    /// Path-sensitive boolean facts established by dominating `if` conditions (and surviving
    /// early-return guards), invalidated on reassignment of the tracked local.
    path_facts: SmallVec<[(PathFact, bool); 4]>,
    diverged: bool,
}

impl TwoGraphState {
    fn new(fcu: &fcu::Fcu, body: BodyIrRef<'_>, view_traits: &[DeclId]) -> Self {
        let mut nodes = Vec::new();
        let alloc_node = |nodes: &mut Vec<ResourceNode>, origin: ResourceOrigin, is_enum: bool| {
            let id = ResourceNodeId(nodes.len() as u32);
            nodes.push(ResourceNode {
                origin,
                alive: AliveState::Alive,
                generation: 0,
                gen_bump_expr: ExprId::NONE,
                interior_generation: 0,
                nested_generation: 0,
                interior_gen_bump_expr: ExprId::NONE,
                interior_kills: Vec::new(),
                rebind_generation: 0,
                rebind_bump_expr: ExprId::NONE,
                reallocated: false,
                layout_epoch: 0,
                layout_writes: Vec::new(),
                decl_expr: ExprId::NONE,
                is_enum,
                scoped_stack_depth: None,
                contains: SmallVec::new(),
            });
            id
        };

        let constant_node = alloc_node(&mut nodes, ResourceOrigin::Constant, false);
        let root_region_nodes = [
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Constant),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Heap),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Local),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Global),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Tls),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::External),
                false,
            ),
            alloc_node(
                &mut nodes,
                ResourceOrigin::RootRegion(MemoryRootKind::Immortal),
                false,
            ),
        ];

        let param_count = (body.header.param_count as usize).min(body.locals.len());
        let env_count = body.header.env_param_count as usize;

        let mut param_nodes = Vec::with_capacity(param_count);
        for i in 0..param_count {
            let is_enum = type_is_enum(fcu, body.locals[i].ty.core);
            param_nodes.push(alloc_node(
                &mut nodes,
                ResourceOrigin::Param(i as u32),
                is_enum,
            ));
        }

        // Open quote parameters may have rigid terms but no physical
        // locals. Keep their resource identities across branch snapshots.
        let logical_count = fcu
            .decls
            .sigs
            .get(body.header.decl.0)
            .map(|sig| {
                fcu_tyres::decode_param_decls(&fcu.pool, sig.type_params)
                    .iter()
                    .filter(|p| p.sort == fcu::Sort::Runtime)
                    .count()
            })
            .unwrap_or(0);
        let mut env_param_nodes = Vec::with_capacity(env_count.max(logical_count));
        for i in 0..env_count.max(logical_count) {
            env_param_nodes.push(alloc_node(
                &mut nodes,
                ResourceOrigin::EnvParam(i as u32),
                false,
            ));
        }

        let mut local_nodes = Vec::with_capacity(body.locals.len());
        let mut local_deps = vec![DepSet::new(); body.locals.len()];
        let local_slot_layout_deps = vec![DepSet::new(); body.locals.len()];
        for (i, meta) in body.locals.iter().enumerate() {
            let is_enum = type_is_enum(fcu, meta.ty.core);
            let nid = alloc_node(
                &mut nodes,
                ResourceOrigin::Local(LocalIdx::new(i as u32)),
                is_enum,
            );
            local_nodes.push(nid);
            // Explicit parameters carry a dependency edge to their external `Param(i)` resource
            // iff their type can carry a memory view (pointer, `str`, `MemoryView`, or aggregate
            // containing one; plain scalars like `u64`/`i32`/`bool` never carry memory views!).
            if i < param_count {
                if type_may_carry_view(fcu, meta.ty.core, view_traits) {
                    let pnode = param_nodes[i];
                    insert_dep(
                        &mut local_deps[i],
                        ViewDep {
                            node: pnode,
                            generation: 0,
                            interior_generation: None,
                            nested: false,
                            rebind_generation: None,
                            layout_epoch: 0,
                            field: FootprintEntry::WHOLE_SLOT,
                            strength: DepStrength::Alive,
                            origin_expr: body.root,
                            indirect_deref: false,
                            from_connect: false,
                            loaded_ptr: false,
                            field_aliased: false,
                            buffer_depth: 0,
                            abstract_view: None,
                            explicit_handle: false,
                        },
                    );
                }
            } else if i < param_count + env_count {
                let enode = env_param_nodes[i - param_count];
                insert_dep(
                    &mut local_deps[i],
                    ViewDep {
                        node: enode,
                        generation: 0,
                        interior_generation: None,
                        nested: false,
                        rebind_generation: None,
                        layout_epoch: 0,
                        field: FootprintEntry::WHOLE_SLOT,
                        strength: DepStrength::Alive,
                        origin_expr: body.root,
                        indirect_deref: false,
                        from_connect: false,
                        loaded_ptr: false,
                        field_aliased: false,
                        buffer_depth: 0,
                        abstract_view: None,
                        explicit_handle: false,
                    },
                );
            }
        }

        Self {
            nodes,
            env_param_nodes,
            local_deps,
            local_slot_layout_deps,
            local_callable_borrows: vec![SmallVec::new(); body.locals.len()],
            local_closure_invalidations: vec![None; body.locals.len()],
            local_nonescaping_args: vec![false; body.locals.len()],
            prep_scopes: SmallVec::new(),
            scopes: vec![SmallVec::new()],
            scoped_nodes: vec![SmallVec::new()],
            local_nodes,
            static_nodes: FxHashMap::default(),
            initialized_statics: FxHashSet::default(),
            stmt_temps: Vec::new(),
            root_region_nodes,
            constant_node,
            path_facts: SmallVec::new(),
            diverged: false,
        }
    }

    fn alloc_temp_node(&mut self, expr: ExprId) -> ResourceNodeId {
        let id = ResourceNodeId(self.nodes.len() as u32);
        self.nodes.push(ResourceNode {
            origin: ResourceOrigin::Temporary(expr),
            alive: AliveState::Alive,
            generation: 0,
            gen_bump_expr: ExprId::NONE,
            interior_generation: 0,
            nested_generation: 0,
            interior_gen_bump_expr: ExprId::NONE,
            interior_kills: Vec::new(),
            rebind_generation: 0,
            rebind_bump_expr: ExprId::NONE,
            reallocated: false,
            layout_epoch: 0,
            layout_writes: Vec::new(),
            decl_expr: expr,
            is_enum: false,
            scoped_stack_depth: None,
            contains: SmallVec::new(),
        });
        self.stmt_temps.push(id);
        id
    }

    /// Allocate a lexical-block/loop-iteration-scoped synthetic stack node (e.g. for by-value
    /// `x.dyn(Trait)` `dyn_box` storage) tied to the current top scope frame rather than the
    /// current statement alone.
    fn alloc_scoped_stack_node(&mut self, expr: ExprId) -> ResourceNodeId {
        let depth = self.scopes.len() as u32;
        let id = ResourceNodeId(self.nodes.len() as u32);
        self.nodes.push(ResourceNode {
            origin: ResourceOrigin::Temporary(expr),
            alive: AliveState::Alive,
            generation: 0,
            gen_bump_expr: ExprId::NONE,
            interior_generation: 0,
            nested_generation: 0,
            interior_gen_bump_expr: ExprId::NONE,
            interior_kills: Vec::new(),
            rebind_generation: 0,
            rebind_bump_expr: ExprId::NONE,
            reallocated: false,
            layout_epoch: 0,
            layout_writes: Vec::new(),
            decl_expr: expr,
            is_enum: false,
            scoped_stack_depth: Some(depth),
            contains: SmallVec::new(),
        });
        if let Some(top) = self.scoped_nodes.last_mut() {
            top.push(id);
        }
        id
    }

    /// Allocate a synthetic handler-frame node whose lifetime spans strictly its enclosing
    /// `EffectHandle` expression (killed explicitly when that `EffectHandle` exits; Issue 0095).
    fn alloc_handler_frame_node(&mut self, expr: ExprId) -> ResourceNodeId {
        let id = ResourceNodeId(self.nodes.len() as u32);
        self.nodes.push(ResourceNode {
            origin: ResourceOrigin::Temporary(expr),
            alive: AliveState::Alive,
            generation: 0,
            gen_bump_expr: ExprId::NONE,
            interior_generation: 0,
            nested_generation: 0,
            interior_gen_bump_expr: ExprId::NONE,
            interior_kills: Vec::new(),
            rebind_generation: 0,
            rebind_bump_expr: ExprId::NONE,
            reallocated: false,
            layout_epoch: 0,
            layout_writes: Vec::new(),
            decl_expr: expr,
            is_enum: false,
            scoped_stack_depth: None,
            contains: SmallVec::new(),
        });
        id
    }

    fn kill_stmt_temps(&mut self, kill_expr: ExprId) {
        let temps = std::mem::take(&mut self.stmt_temps);
        for nid in temps {
            self.kill_node(nid, kill_expr, KillReason::TemporaryEnd);
        }
    }

    fn alloc_heap_node(&mut self, expr: ExprId) -> ResourceNodeId {
        let id = ResourceNodeId(self.nodes.len() as u32);
        self.nodes.push(ResourceNode {
            origin: ResourceOrigin::HeapAlloc(expr),
            alive: AliveState::Alive,
            generation: 0,
            gen_bump_expr: ExprId::NONE,
            interior_generation: 0,
            nested_generation: 0,
            interior_gen_bump_expr: ExprId::NONE,
            interior_kills: Vec::new(),
            rebind_generation: 0,
            rebind_bump_expr: ExprId::NONE,
            reallocated: false,
            layout_epoch: 0,
            layout_writes: Vec::new(),
            decl_expr: expr,
            is_enum: false,
            scoped_stack_depth: None,
            contains: SmallVec::new(),
        });
        id
    }

    fn get_or_alloc_static(&mut self, decl: DeclId) -> ResourceNodeId {
        if let Some(&id) = self.static_nodes.get(&decl) {
            return id;
        }
        let id = ResourceNodeId(self.nodes.len() as u32);
        self.nodes.push(ResourceNode {
            origin: ResourceOrigin::GlobalStatic(decl),
            alive: AliveState::Alive,
            generation: 0,
            gen_bump_expr: ExprId::NONE,
            interior_generation: 0,
            nested_generation: 0,
            interior_gen_bump_expr: ExprId::NONE,
            interior_kills: Vec::new(),
            rebind_generation: 0,
            rebind_bump_expr: ExprId::NONE,
            reallocated: false,
            layout_epoch: 0,
            layout_writes: Vec::new(),
            decl_expr: ExprId::NONE,
            is_enum: false,
            scoped_stack_depth: None,
            contains: SmallVec::new(),
        });
        self.static_nodes.insert(decl, id);
        id
    }

    fn bump_generation(&mut self, id: ResourceNodeId, cause_expr: ExprId) {
        let mut worklist = SmallVec::<[ResourceNodeId; 8]>::new();
        worklist.push(id);
        let mut visited = FxHashSet::default();
        while let Some(cur) = worklist.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(node) = self.nodes.get_mut(cur.0 as usize) {
                node.generation = node.generation.wrapping_add(1);
                node.gen_bump_expr = cause_expr;
                let next_int = node
                    .interior_generation
                    .max(node.nested_generation)
                    .wrapping_add(1);
                node.record_interior_kill(&Projection::Whole, next_int, 1, u8::MAX, cause_expr);
                node.rebind_generation = node.rebind_generation.wrapping_add(1);
                node.rebind_bump_expr = cause_expr;
                node.reallocated = true;
                for &child in &node.contains {
                    worklist.push(child);
                }
            }
        }
    }

    fn bump_rebind_generation(&mut self, id: ResourceNodeId, cause_expr: ExprId) {
        let mut worklist = SmallVec::<[ResourceNodeId; 8]>::new();
        worklist.push(id);
        let mut visited = FxHashSet::default();
        while let Some(cur) = worklist.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(node) = self.nodes.get_mut(cur.0 as usize) {
                node.rebind_generation = node.rebind_generation.wrapping_add(1);
                node.rebind_bump_expr = cause_expr;
                node.reallocated = true;
                for &child in &node.contains {
                    worklist.push(child);
                }
            }
        }
    }

    fn bump_interior_generation(&mut self, id: ResourceNodeId, cause_expr: ExprId) {
        self.bump_interior_generation_at(id, &Projection::Whole, 1, u8::MAX, cause_expr);
    }

    fn bump_interior_generation_at(
        &mut self,
        id: ResourceNodeId,
        field: &Projection,
        min_depth: u8,
        max_depth: u8,
        cause_expr: ExprId,
    ) {
        let mut worklist = SmallVec::<[(ResourceNodeId, bool); 8]>::new();
        worklist.push((id, true));
        let mut visited = FxHashSet::default();
        while let Some((cur, is_root)) = worklist.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(node) = self.nodes.get_mut(cur.0 as usize) {
                let next_int = node
                    .interior_generation
                    .max(node.nested_generation)
                    .wrapping_add(1);
                let proj = if is_root { field } else { &Projection::Whole };
                let (lo_d, hi_d) = if is_root {
                    (min_depth, max_depth)
                } else {
                    (1, u8::MAX)
                };
                node.record_interior_kill(proj, next_int, lo_d, hi_d, cause_expr);
                if max_depth >= 2 {
                    for &child in &node.contains {
                        worklist.push((child, false));
                    }
                }
            }
        }
    }

    fn kill_node(&mut self, id: ResourceNodeId, kill_expr: ExprId, reason: KillReason) {
        let mut worklist = SmallVec::<[ResourceNodeId; 8]>::new();
        worklist.push(id);
        let mut visited = FxHashSet::default();
        while let Some(cur) = worklist.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(node) = self.nodes.get_mut(cur.0 as usize) {
                node.alive = AliveState::Dead { kill_expr, reason };
                node.generation = node.generation.wrapping_add(1);
                node.gen_bump_expr = kill_expr;
                let next_int = node
                    .interior_generation
                    .max(node.nested_generation)
                    .wrapping_add(1);
                node.record_interior_kill(&Projection::Whole, next_int, 1, u8::MAX, kill_expr);
                for &child in &node.contains {
                    worklist.push(child);
                }
            }
        }
    }

    fn invalidate_layout(&mut self, id: ResourceNodeId, cause_expr: ExprId) {
        self.invalidate_layout_at(id, &Projection::Whole, cause_expr);
    }

    fn invalidate_layout_at(&mut self, id: ResourceNodeId, field: &Projection, cause_expr: ExprId) {
        if let Some(node) = self.nodes.get_mut(id.0 as usize) {
            node.record_layout_write(field, node.layout_epoch.wrapping_add(1), cause_expr);
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(SmallVec::new());
        self.scoped_nodes.push(SmallVec::new());
    }

    fn declare_local(&mut self, local: LocalIdx, decl_expr: ExprId) {
        self.declare_at(local, decl_expr, false);
    }

    fn declare_at(&mut self, local: LocalIdx, decl_expr: ExprId, lexical: bool) {
        let mut depth = self.scopes.len();
        while lexical && depth > 1 && self.prep_scopes.contains(&depth) {
            depth -= 1;
        }
        if let Some(top) = self.scopes[..depth].last_mut() {
            if !top.contains(&local) {
                top.push(local);
            }
        }
        if let Some(&nid) = self.local_nodes.get(local.index()) {
            if let Some(node) = self.nodes.get_mut(nid.0 as usize) {
                node.alive = AliveState::Alive;
                if decl_expr.is_some() {
                    node.decl_expr = decl_expr;
                }
            }
        }
    }

    fn join_from(&mut self, other: &Self) {
        // Grow nodes if `other` allocated additional nodes (e.g. branch-local heap/static).
        if other.nodes.len() > self.nodes.len() {
            for node in &other.nodes[self.nodes.len()..] {
                self.nodes.push(node.clone());
            }
        }
        let n = self.nodes.len().min(other.nodes.len());
        for i in 0..n {
            if matches!(other.nodes[i].alive, AliveState::Dead { .. })
                && matches!(self.nodes[i].alive, AliveState::Alive)
            {
                self.nodes[i].alive = other.nodes[i].alive;
            }
            if other.nodes[i].generation > self.nodes[i].generation {
                self.nodes[i].generation = other.nodes[i].generation;
                self.nodes[i].gen_bump_expr = other.nodes[i].gen_bump_expr;
                self.nodes[i].reallocated |= other.nodes[i].reallocated;
            }
            self.nodes[i].nested_generation = self.nodes[i]
                .nested_generation
                .max(other.nodes[i].nested_generation);
            if other.nodes[i].interior_generation > self.nodes[i].interior_generation {
                self.nodes[i].interior_generation = other.nodes[i].interior_generation;
                self.nodes[i].interior_gen_bump_expr = other.nodes[i].interior_gen_bump_expr;
                self.nodes[i].reallocated |= other.nodes[i].reallocated;
            }
            if other.nodes[i].rebind_generation > self.nodes[i].rebind_generation {
                self.nodes[i].rebind_generation = other.nodes[i].rebind_generation;
                self.nodes[i].rebind_bump_expr = other.nodes[i].rebind_bump_expr;
                self.nodes[i].reallocated |= other.nodes[i].reallocated;
            }
            for (field, epoch, min_depth, max_depth, site) in &other.nodes[i].interior_kills {
                self.nodes[i].record_interior_kill(field, *epoch, *min_depth, *max_depth, *site);
            }
            for (field, epoch, site) in &other.nodes[i].layout_writes {
                self.nodes[i].record_layout_write(field, *epoch, *site);
            }
            if self.nodes[i].decl_expr.is_none() && other.nodes[i].decl_expr.is_some() {
                self.nodes[i].decl_expr = other.nodes[i].decl_expr;
            }
        }
        let l = self.local_deps.len().min(other.local_deps.len());
        for i in 0..l {
            union_deps(&mut self.local_deps[i], &other.local_deps[i]);
        }
        let sl = self
            .local_slot_layout_deps
            .len()
            .min(other.local_slot_layout_deps.len());
        for i in 0..sl {
            union_deps(
                &mut self.local_slot_layout_deps[i],
                &other.local_slot_layout_deps[i],
            );
        }
        let min_ne = self
            .local_nonescaping_args
            .len()
            .min(other.local_nonescaping_args.len());
        for i in 0..min_ne {
            self.local_nonescaping_args[i] &= other.local_nonescaping_args[i];
        }
        let cb = self
            .local_callable_borrows
            .len()
            .min(other.local_callable_borrows.len());
        for i in 0..cb {
            for &pi in &other.local_callable_borrows[i] {
                if !self.local_callable_borrows[i].contains(&pi) {
                    self.local_callable_borrows[i].push(pi);
                }
            }
        }
        let ci = self
            .local_closure_invalidations
            .len()
            .min(other.local_closure_invalidations.len());
        for i in 0..ci {
            match (
                &mut self.local_closure_invalidations[i],
                &other.local_closure_invalidations[i],
            ) {
                (Some(dst), Some(src)) => {
                    for &entry in src {
                        if !dst.contains(&entry) {
                            dst.push(entry);
                        }
                    }
                }
                (dst, None) => {
                    *dst = None;
                }
                (None, Some(_)) => {}
            }
        }
        self.initialized_statics
            .retain(|d| other.initialized_statics.contains(d));
        self.path_facts.retain(|f| other.path_facts.contains(f));
    }

    fn set_path_fact(&mut self, local: PathFact, value: bool) {
        if let Some(slot) = self.path_facts.iter_mut().find(|(l, _)| *l == local) {
            slot.1 = value;
        } else {
            self.path_facts.push((local, value));
        }
    }

    fn clear_path_fact(&mut self, local: LocalIdx) {
        self.path_facts
            .retain(|(l, _)| *l != PathFact::Local(local));
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct FootprintSite {
    expr: ExprId,
    callee: Option<DeclId>,
    drop_local: Option<LocalIdx>,
    drop_ty: Option<TermId>,
}

#[derive(Clone, Copy, Debug)]
struct SeparatedCallContext {
    callee: DeclId,
    param_a: u16,
    param_b: u16,
    arg_a_expr: ExprId,
    arg_b_expr: ExprId,
    carried_a: bool,
    carried_b: bool,
}

#[derive(Default)]
struct ReachFacts {
    writable: FxHashSet<u32>,
    read_only: FxHashSet<u32>,
    alignment: FxHashMap<u32, u32>,
    static_params: FxHashSet<u32>,
    subset: FxHashSet<(u32, u32)>,
}

struct MemoryVerifier<'a, 'fcu> {
    pt: &'a mut PerThread<'fcu>,
    unit: AnalUnit,
    file: FileId,
    caller_module: ModuleId,
    boundary: ContractBoundary,
    body: BodyIrRef<'a>,
    provider: &'a dyn VerifyBodyProvider,
    oracle: &'a mut dyn CalleeOracle,
    output: MemoryEffectOutput,
    reach_facts: ReachFacts,
    assumed_separated: FxHashSet<SeparatedPair>,
    value_receiver: bool,
    param_read: Vec<bool>,
    param_written: Vec<bool>,
    param_indirect: Vec<PointerParamAttrs>,
    drop_receivers: &'a FxHashMap<TermId, PointerParamAttrs>,
    drop_env_footprints: &'a [DropEnvFootprint],
    relocated_drop_envs: FxHashSet<(TermId, semantic_pool::RuntimeEnvId)>,
    param_captured: Vec<bool>,
    /// Parameters required to satisfy `nonescaping_args` (Issue #0412).
    param_nonescaping_args: Vec<bool>,
    /// Parameters appearing as `carried_view(param)` in a `separated(...)` clause (Issue #0413).
    param_carried_separated: Vec<bool>,
    /// Expressions statically proven to satisfy `nonescaping_args` (e.g. non-escaping closures).
    expr_nonescaping_args: FxHashSet<ExprId>,
    /// Tracks whether the currently evaluated closure body escaped any of its arguments.
    closure_escaped_arg: Option<bool>,
    /// Parameter return dependencies with their abstract symbolic trait view tags (Issue #0414):
    /// `(param_slot, field_projection, abstract_view, loaded_ptr, return_expr)`.
    returned_abstract_views: Vec<(u32, Projection, Option<(DeclId, u32)>, bool, ExprId)>,
    /// Set of `(exit_expr, local)` pairs where Sub-Verifier 1 scheduled a drop cleanup.
    scheduled_drops: FxHashMap<(ExprId, LocalIdx), SmallVec<[PointerParamAttrs; 2]>>,
    scheduled_drops_by_expr: FxHashMap<ExprId, SmallVec<[LocalIdx; 4]>>,
    /// Canonical memory-view protocol traits (`AsCell`, `MemoryView`, `AsRange`) cached for this pass.
    proven_copy_rigids: SmallVec<[TermId; 4]>,
    view_protocol_traits: SmallVec<[DeclId; 4]>,
    /// Footprints paired with the active boolean `path_facts` at the point they occurred,
    /// used to verify conditional `outcomes case <cond> => ...` contracts path-sensitively.
    guarded_footprints: Vec<(FootprintEntry, SmallVec<[(PathFact, bool); 4]>)>,
    /// First source expression / drop / callee provenance for each recorded `FootprintEntry`.
    matched_conditions: FxHashSet<ExprId>,
    footprint_sites: FxHashMap<FootprintEntry, FootprintSite>,
    /// First `(return_expr, dep_origin_expr)` recorded for each `ReachabilityEdge`.
    reach_sites: FxHashMap<ReachabilityEdge, (ExprId, ExprId)>,
    /// First impure call expression (for `E7501` pinpointing when purity drops below P4).
    impure_call_site: Option<(ExprId, Option<DeclId>)>,
    /// First impure implicit `Drop` site from Sub-Verifier 1 (for `E7501`).
    impure_drop_site: Option<(TermId, Option<(LocalIdx, ExprId)>)>,
    /// Deduplication key `(code, expr, target_key)` preventing duplicate diagnostics across
    /// loop widening passes and multi-stage callsite checks.
    reported_diags: FxHashSet<(u32, ExprId, u32)>,
    /// Span-start deduplication key `(code, span.start, target_key)` preventing cascading
    /// duplicate `E7302`/`E7303` diagnostics on nested subexpressions (`b.get()` + `b.get().len()`).
    reported_diag_spans: FxHashSet<(u32, u32, u32)>,
    /// Active enclosing `EffectHandle` arm kills/layout invalidations keyed by handled effect op.
    active_handler_kills: FxHashMap<DeclId, SmallVec<[(ResourceNodeId, ArmInvalidationKind); 4]>>,
    /// Active enclosing loop frames for `Break`/`Continue` state propagation (Issue 0265).
    loop_stack: Vec<MemLoopFrame>,
    /// Stack of `(node, diagnostic_message)` entries protected from mutation while evaluating
    /// a `match` / `let` / pattern guard (Issues 0192 & 0255).
    guard_protected_nodes: Vec<(ResourceNodeId, &'static str)>,
    /// Pointer expressions directly consumed by `ReadPtr`/`WritePtr`/`BitWritePtr`, used to
    /// distinguish immediate volatile field access (`r.mmio.*` / `r.mmio.* = v`) from safe
    /// escaping non-volatile `*T` pointers derived from `^attrs.mem.volatile` fields (DR-0015).
    direct_ptr_access_exprs: FxHashSet<ExprId>,
    /// Stack of resource nodes borrowed/passed into active `EffectHandle` computations,
    /// used to detect reentrant handler `kill`/`realloc` conflicts (`E7302`).
    effect_comp_borrowed: Vec<FxHashSet<ResourceNodeId>>,
    /// Stack of `(deps, may_have_suspended)` pairs captured/borrowed by active `EffectHandle`
    /// computations, propagated onto `catch k: builtin.Continuation` (Issue 0043 Defect C &
    /// Issue 0155). Once `may_have_suspended` becomes `true`, any subsequent read or write of an
    /// outer stack local records that local's `ResourceNodeId` because the outlined continuation
    /// accesses outer locals via raw pointers into the enclosing function's stack frame.
    effect_comp_dep_sets: Vec<(DepSet, bool)>,
    /// Stack of active `async` `EffectHandle` structured concurrency scopes:
    /// `(handled_async_ops, pinned_request_arg_deps)`. Unawaited `async effect` requests pin
    /// their argument dependencies until the enclosing handler scope drains (Issue 0049 Defect A).
    active_async_scopes: Vec<(FxHashSet<DeclId>, Vec<(ExprId, ViewDep)>)>,
    /// Stack of active `EffectHandle` arm return-reachability contexts
    /// `(op_decl, [(param_node, param_slot)], declared_reach_slots, arm_pre_node_count)` for
    /// `E7304` and arm-local stack escape (`E7306`) checking on arm return values and
    /// `EffectResume(val)` (Issue 0022 E22-B, Issue 0049 Defect B).
    active_handler_arms: Vec<(
        DeclId,
        SmallVec<[(ResourceNodeId, u32); 4]>,
        SmallVec<[u32; 4]>,
        u32,
    )>,
    /// Nesting depth of `unsafe { ... }` blocks.
    unsafe_depth: u32,
    /// Suppress diagnostic emission during intermediate monotone loop fixed-point rounds.
    suppress_loop_diags: bool,
    /// Per-expression callable parameter indices whose borrowed pointer/view parameter flows
    /// into that callable's return value (Option (a), Issue 0103).
    expr_callable_borrows: FxHashMap<ExprId, SmallVec<[u32; 4]>>,
    /// Per-closure-expression exact captured-resource invalidations recorded from the closure
    /// body (`Whole`/`Interior`/`Layout`), empty when a local closure performs none (Issue 0282).
    expr_closure_invalidations:
        FxHashMap<ExprId, SmallVec<[(ResourceNodeId, ArmInvalidationKind); 4]>>,
    /// Active closure body `return` dependency accumulator (for early `return` inside closures).
    closure_return_sink: Option<DepSet>,
    /// Resource nodes of pointer/view parameters of the currently evaluated closure body.
    active_closure_param_nodes: SmallVec<[ResourceNodeId; 8]>,
    /// Parameter interior-kill entries produced by indirect `WritePtr` overwriting a `Drop`-owning
    /// or `enum` value (`pb.* = Box.new(...)`, `p.* = v`), enforced on unannotated `pub fn` (Issue 0126).
    write_ptr_param_kills: SmallVec<[FootprintEntry; 4]>,
    /// Stack of active enclosing `EffectHandle` frame nodes (Issue 0095): any captured
    /// `builtin.Continuation` depends on every enclosing handler frame currently installed.
    active_handler_frames: Vec<ResourceNodeId>,
    /// Canonical `std.sync.Sync` trait declaration discovered once per function (if loaded),
    /// used to reject `!Sync` shared pointer captures in `EffectAbi::Async` handler arms (Issue 0087).
    sync_trait: Option<DeclId>,
    /// While evaluating an async arm, records (entry node count, entry scope depth, operation)
    /// so unsynchronized writes/kills to captured outer storage are rejected (Issue 0087).
    async_arm_outer_write_limit: Option<(u32, usize, DeclId)>,
    /// HO-DOSL Core 1: unified polynomial-time `sub_view` + `separated` relation closure solver.
    view_rel: ViewRelationSolver,
    /// HO-DOSL Core 2: discrete capability lattice (`ReadOnly`/`Writable`/`Align(N)`) with
    /// downward inheritance along `sub_view`.
    cap_store: CapStore,
    /// HO-DOSL Core 3: extracted `CallSpec` per closure expression.
    closure_call_specs: FxHashMap<ExprId, CallSpec>,
    /// Captured outer `ViewDep`s returned by each closure expression (for `'call_view` instantiation).
    closure_ret_outer_deps: FxHashMap<ExprId, DepSet>,
    /// HO-DOSL Core 3: `CallSpec` tracked per local variable / parameter slot.
    local_call_specs: Vec<Option<CallSpec>>,
    /// Captured outer `ViewDep`s returned by a callable stored in a local variable.
    local_closure_ret_outer_deps: Vec<DepSet>,
    /// Active closure body `(param_idx, param_node)` + recorded effects during closure evaluation.
    active_closure_param_nodes_indexed: SmallVec<[(u32, ResourceNodeId); 4]>,
    active_closure_effects: Option<Vec<CallEffectItem>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StaticReadKind {
    /// Initialized immutable `static` whose type contains no volatile or interior-mutable storage
    /// (DR-0016, Issue 0182). Safe to read in P4 `pure fn`; any write/kill/move is rejected.
    Immutable,
    /// Immutable `static` holding `Sync` interior-mutable synchronization state (`Atomic*`,
    /// `Mutex`, `RwLock`, `OnceLock`, etc.). Interior mutation is allowed; reading is at most P3
    /// and rejected in `pure fn` (`E7501`).
    InteriorMutable,
    /// Explicitly mutable `static var`, uninitialized `static`, or extern/C-ABI `static`.
    Mutable,
    /// `^attrs.mem.volatile` static or static containing a volatile field (DR-0015).
    Volatile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LoopFixpointSnapshot {
    node_flags: Vec<(ResourceOrigin, bool, bool)>,
    local_deps: Vec<
        Vec<(
            ResourceOrigin,
            Projection,
            DepStrength,
            bool,
            bool,
            bool,
            bool,
            bool,
            bool,
            bool,
        )>,
    >,
    local_slot_layout_deps: Vec<
        Vec<(
            ResourceOrigin,
            Projection,
            DepStrength,
            bool,
            bool,
            bool,
            bool,
            bool,
            bool,
            bool,
        )>,
    >,
    initialized_statics: Vec<DeclId>,
    path_facts: Vec<(PathFact, bool)>,
}

impl LoopFixpointSnapshot {
    fn capture(state: &TwoGraphState) -> Self {
        let mut node_flags: Vec<(ResourceOrigin, bool, bool)> = state
            .nodes
            .iter()
            .map(|n| {
                (
                    n.origin,
                    matches!(n.alive, AliveState::Dead { .. }),
                    n.reallocated,
                )
            })
            .collect();
        node_flags.sort();
        node_flags.dedup();

        let snap_deps = |sets: &[DepSet]| {
            sets.iter()
                .map(|deps| {
                    let mut out: Vec<_> = deps
                        .iter()
                        .filter_map(|d| {
                            let node = state.nodes.get(d.node.0 as usize)?;
                            let is_dead = matches!(node.alive, AliveState::Dead { .. });
                            let gen_stale = d.generation != node.generation;
                            let int_stale = node.interior_invalidation(d).is_some()
                                || d.rebind_generation
                                    .is_some_and(|rg| rg != node.rebind_generation);
                            let lay_stale = node.layout_invalidation(d).is_some();
                            Some((
                                node.origin,
                                d.field.clone(),
                                d.strength,
                                is_dead,
                                gen_stale,
                                int_stale,
                                lay_stale,
                                d.indirect_deref,
                                d.loaded_ptr,
                                d.field_aliased,
                            ))
                        })
                        .collect();
                    out.sort();
                    out.dedup();
                    out
                })
                .collect()
        };

        let mut initialized_statics: Vec<DeclId> =
            state.initialized_statics.iter().copied().collect();
        initialized_statics.sort();
        let mut path_facts: Vec<(PathFact, bool)> = state.path_facts.iter().copied().collect();
        path_facts.sort();

        Self {
            node_flags,
            local_deps: snap_deps(&state.local_deps),
            local_slot_layout_deps: snap_deps(&state.local_slot_layout_deps),
            initialized_statics,
            path_facts,
        }
    }
}

impl<'a, 'fcu> MemoryVerifier<'a, 'fcu> {
    /// Returns the parameter indices whose borrowed pointer/view flows into the return value of
    /// callable expression `expr` (closure literal, local holding a closure/fn-ptr, or named
    /// function / function instance; Option (a) non-borrowing callable contract, Issue 0103).
    fn closure_invalidations_of_expr(
        &self,
        state: &TwoGraphState,
        expr: ExprId,
    ) -> Option<SmallVec<[(ResourceNodeId, ArmInvalidationKind); 4]>> {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return None;
        }
        if let Some(known) = self.expr_closure_invalidations.get(&expr) {
            return Some(known.clone());
        }
        match self.body.expr_view(expr) {
            ExprView::Local(loc) => state
                .local_closure_invalidations
                .get(loc.index())
                .cloned()
                .flatten(),
            ExprView::Block { result, .. } | ExprView::CallPrep { result, .. }
                if result.is_some() =>
            {
                self.closure_invalidations_of_expr(state, result)
            }
            ExprView::Function(_) | ExprView::FunctionInstance { .. } => Some(SmallVec::new()),
            _ => None,
        }
    }

    fn callable_borrows_of_expr(
        &mut self,
        state: &TwoGraphState,
        expr: ExprId,
    ) -> SmallVec<[u32; 4]> {
        let mut out: SmallVec<[u32; 4]> = SmallVec::new();
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return out;
        }
        if let Some(known) = self.expr_callable_borrows.get(&expr) {
            return known.clone();
        }
        match self.body.expr_view(expr) {
            ExprView::Local(loc) => {
                if let Some(known) = state.local_callable_borrows.get(loc.index()) {
                    out.extend(known.iter().copied());
                }
            }
            ExprView::Function(decl)
            | ExprView::FunctionInstance {
                declaration: decl, ..
            } => {
                if let Ok(contract) = self
                    .oracle
                    .resolve_callee(self.pt, self.caller_module, decl)
                {
                    let fn_ret_ty = extract_callable_ret_ty(self.pt.fcu, self.body.ty(expr).core)
                        .unwrap_or(TermId::ANY_TYPE);
                    let ret_holds_concrete_view = type_can_hold_concrete_pointer_or_view(
                        self.pt.fcu,
                        fn_ret_ty,
                        0,
                        &self.view_protocol_traits,
                    );
                    for edge in &contract.reachability {
                        if edge.source_kind != ReachSourceKind::Param {
                            continue;
                        }
                        if edge.field_index == PARAMETRIC_ELEM_PROVENANCE_FIELD {
                            continue;
                        }
                        if edge.field_index == PARAMETRIC_VALUE_PROVENANCE_FIELD
                            && !ret_holds_concrete_view
                        {
                            continue;
                        }
                        if !out.contains(&edge.param_slot) {
                            out.push(edge.param_slot);
                        }
                    }
                }
            }
            ExprView::Block { result, .. } | ExprView::CallPrep { result, .. } => {
                return self.callable_borrows_of_expr(state, result);
            }
            ExprView::UnsafeScope(inner)
            | ExprView::UnaryConv { operand: inner, .. }
            | ExprView::EffectComputation { body: inner, .. }
            | ExprView::EffectRun {
                computation: inner, ..
            }
            | ExprView::EffectResume(inner)
            | ExprView::OptionalPresent(inner)
            | ExprView::ErrorConvert { value: inner, .. }
            | ExprView::AssertReachability { value: inner, .. } => {
                return self.callable_borrows_of_expr(state, inner);
            }
            ExprView::If {
                then_branch,
                else_branch,
                ..
            } => {
                out.extend(self.callable_borrows_of_expr(state, then_branch));
                for pi in self.callable_borrows_of_expr(state, else_branch) {
                    if !out.contains(&pi) {
                        out.push(pi);
                    }
                }
            }
            ExprView::Match { arms_raw, .. } => {
                for arm in ExprView::match_arms(arms_raw) {
                    for pi in self.callable_borrows_of_expr(state, arm.body) {
                        if !out.contains(&pi) {
                            out.push(pi);
                        }
                    }
                }
            }
            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                out.extend(self.callable_borrows_of_expr(state, computation));
                for h in handlers.iter() {
                    if h.abi == EffectAbi::Capturing {
                        for arm in h.arms() {
                            for pi in self.callable_borrows_of_expr(state, arm.body) {
                                if !out.contains(&pi) {
                                    out.push(pi);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        out
    }

    /// Issue 0127: enforce the Option (a) non-borrowing callable contract at every value-formation
    /// / coercion boundary (struct/enum/tuple/array fields, optional/error wrappers, return values,
    /// pointer/field stores, closure captures, and effect arguments), rejecting any callable whose
    /// return value borrows a concrete pointer/view parameter (`E7304`).
    fn check_no_borrowing_callable_escape(
        &mut self,
        state: &TwoGraphState,
        val_expr: ExprId,
        context: &str,
    ) {
        if val_expr.is_none() || val_expr.index() >= self.body.node_count() {
            return;
        }
        let borrowed = self.callable_borrows_of_expr(state, val_expr);
        if borrowed.is_empty() {
            return;
        }
        let val_ty = self.body.ty(val_expr).core;
        let Some(cb_param_tys) = extract_callable_param_tys(self.pt.fcu, val_ty) else {
            return;
        };
        for cb_pi in borrowed {
            let Some(&cb_pty) = cb_param_tys.get(cb_pi as usize) else {
                continue;
            };
            if type_can_hold_concrete_pointer_or_view(
                self.pt.fcu,
                cb_pty,
                0,
                &self.view_protocol_traits,
            ) && self.try_mark_reported(
                diag_code::UNDECLARED_RETURN_REACHABILITY,
                val_expr,
                cb_pi,
            ) {
                self.emit_error_with_notes(
                    val_expr,
                    None,
                    diag_code::UNDECLARED_RETURN_REACHABILITY,
                    format!(
                        "cannot store, return, or coerce callable borrowing parameter #{cb_pi} into {context}: unannotated callable value type does not preserve parameter return reachability"
                    ),
                    Vec::new(),
                );
            }
        }
    }

    #[allow(dead_code)]
    fn effect_decl_is_memory_pure(&self, op_decl: DeclId) -> bool {
        if let Some(meta) = self.pt.fcu.decls.meta(op_decl)
            && meta.flags.contains(fcu::DeclFlags::IS_PURE)
        {
            return true;
        }
        self.pt.fcu.decls.sigs.get(op_decl.0).is_some_and(|sig| {
            SignatureGuarantee::decode(self.pt.fcu.pool.extra_slice(sig.result_guarantees))
                .any(|g| g == SignatureGuarantee::Empty)
        })
    }

    /// Collect `ViewDep`s from any local `RuntimeAtomKind::Local` entries inside a
    /// `TypeRef`'s `RuntimeEnvId` (Issue 0023). Global atoms (such as `DefaultAllocator.default`)
    /// carry `HAS_GLOBAL` only and produce zero dependencies.
    fn collect_runtime_env_deps(
        &self,
        state: &TwoGraphState,
        env_id: semantic_pool::RuntimeEnvId,
        origin_expr: ExprId,
        out: &mut DepSet,
    ) {
        if env_id == semantic_pool::RuntimeEnvId::EMPTY
            || !self
                .pt
                .fcu
                .pool
                .env_flags(env_id)
                .contains(semantic_pool::RuntimeEnvFlags::HAS_LOCAL)
        {
            return;
        }
        let param_count = (self.body.header.param_count as usize).min(self.body.locals.len());
        let atoms = self.pt.fcu.pool.env_atoms(env_id);
        for atom in atoms {
            if let semantic_pool::RuntimeAtomKind::Local { slot, .. } = atom.as_entry() {
                let idx = slot as usize;
                if idx >= self.body.locals.len() {
                    continue;
                }
                // If `slot` itself already carries view deps (e.g., `let ep = e.ref; Res<ep>`
                // or a pointer parameter `p: *Env`), propagate those deps with rebind-generation
                // tracking so rebinding `var arena = ArenaAllocator.new()` invalidates live
                // handles allocated from the old arena (Issue 0089 Defect B), while ordinary
                // allocator calls (`s.push_str` -> `arena.allocate`) do NOT invalidate `arena`.
                if let Some(carried) = state.local_deps.get(idx)
                    && !carried.is_empty()
                {
                    for cdep in carried {
                        let mut dep = cdep.clone();
                        if dep.rebind_generation.is_none()
                            && let Some(cnode) = state.nodes.get(cdep.node.0 as usize)
                        {
                            dep.rebind_generation = Some(cnode.rebind_generation);
                        }
                        insert_dep(out, dep);
                    }
                    // For a pointer parameter `p: *Env`, `local_deps[slot]` already tracks `Param(slot)`.
                    if idx < param_count {
                        continue;
                    }
                }
                // Otherwise (e.g., `let e = Env { ... }; Res<e.ref>`), the runtime-dependent
                // type references `local_nodes[slot]` directly! Anchor `rebind_generation` so
                // overwriting a `Drop`-owning allocator (`arena = ArenaAllocator.new()`) invalidates
                // every container bound to the old allocator instance (Issue 0089 Defect B), without
                // falsely firing on normal `arena.allocate()` calls during `push_str`!
                if let Some(&nid) = state.local_nodes.get(idx)
                    && let Some(node) = state.nodes.get(nid.0 as usize)
                {
                    insert_dep(
                        out,
                        ViewDep {
                            node: nid,
                            generation: node.generation,
                            interior_generation: None,
                            nested: false,
                            rebind_generation: Some(node.rebind_generation),
                            layout_epoch: node.layout_epoch,
                            field: FootprintEntry::WHOLE_SLOT,
                            strength: DepStrength::Alive,
                            origin_expr,
                            indirect_deref: false,
                            from_connect: false,
                            loaded_ptr: false,
                            field_aliased: false,
                            buffer_depth: 0,
                            abstract_view: None,
                            explicit_handle: false,
                        },
                    );
                }
            }
        }
    }

    fn collect_pat_binding_locals(&self, pat: PatId, out: &mut SmallVec<[LocalIdx; 4]>) {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return;
        }
        match self.body.pat_view(pat) {
            PatView::Binding { local, inner } | PatView::Observe { local, inner } => {
                if !out.contains(&local) {
                    out.push(local);
                }
                self.collect_pat_binding_locals(inner, out);
            }
            PatView::OptionalPresent(inner)
            | PatView::ErrorResult { inner, .. }
            | PatView::Guard { pattern: inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                self.collect_pat_binding_locals(inner, out);
            }
            PatView::Tuple(items)
            | PatView::Record { fields: items, .. }
            | PatView::Variant { fields: items, .. }
            | PatView::NominalType { fields: items, .. }
            | PatView::Or(items) => {
                for p in items.iter() {
                    self.collect_pat_binding_locals(p, out);
                }
            }
            PatView::AnonRecord(items) => {
                for (_, p) in items.iter() {
                    self.collect_pat_binding_locals(p, out);
                }
            }
            PatView::Then { first, next, .. } => {
                self.collect_pat_binding_locals(first, out);
                self.collect_pat_binding_locals(next, out);
            }
            _ => {}
        }
    }

    fn collect_handler_arm_param_bindings(
        &self,
        pat: PatId,
        out: &mut SmallVec<[(LocalIdx, u32); 4]>,
    ) {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return;
        }
        match self.body.pat_view(pat) {
            PatView::Tuple(items) | PatView::Variant { fields: items, .. } => {
                for (slot, p) in items.iter().enumerate() {
                    let mut locals = SmallVec::<[LocalIdx; 4]>::new();
                    self.collect_pat_binding_locals(p, &mut locals);
                    for l in locals {
                        out.push((l, slot as u32));
                    }
                }
            }
            _ => {
                let mut locals = SmallVec::<[LocalIdx; 4]>::new();
                self.collect_pat_binding_locals(pat, &mut locals);
                for l in locals {
                    out.push((l, 0));
                }
            }
        }
    }

    fn effect_declared_reach_edges(&self, op_decl: DeclId) -> SmallVec<[ReachabilityEdge; 4]> {
        let mut edges: SmallVec<[ReachabilityEdge; 4]> = SmallVec::new();
        if let Some(sig) = self.pt.fcu.decls.sigs.get(op_decl.0) {
            let words = self.pt.fcu.pool.extra_slice(sig.result_guarantees);
            for g in SignatureGuarantee::decode(words) {
                if let Some(edge) = ReachabilityEdge::from_guarantee(g)
                    && !edges.contains(&edge)
                {
                    edges.push(edge);
                }
            }
            let mut param_edges = Vec::new();
            append_parametric_reachability(self.pt.fcu, sig.sig, &mut param_edges);
            for pe in param_edges {
                if !edges.contains(&pe) {
                    edges.push(pe);
                }
            }
        }
        edges
    }

    fn may_store_in(&self, storage: TermId, destination: TermId, value: TermId) -> bool {
        let fcu = self.pt.fcu;
        storage == TermId::ANY_TYPE
            || is_opaque_type_param(fcu, storage)
            || is_opaque_type_param(fcu, destination)
            || container_can_contain_value_type(fcu, storage, value, &self.view_protocol_traits)
            || container_can_contain_value_type_inner(
                fcu,
                storage,
                destination,
                0,
                &mut ContainmentSearch {
                    exclusion_budget: Some(4096),
                    ..Default::default()
                },
                None,
            )
    }

    /// Issue 0050: expand the transitive closure of target resource nodes reachable from `seeds`
    /// through `state.local_deps` (with cycle protection via `visited`), stopping at non-view
    /// locals so `Connect(src, dst)` relocation updates every transitively reachable local slot
    /// and catches escapes into transitively reachable external `Param`/`GlobalStatic`/`RootRegion`
    /// targets across arbitrary pointer indirection depths.
    fn expand_transitive_connect_targets(
        &self,
        state: &TwoGraphState,
        seeds: &[ViewDep],
    ) -> SmallVec<[ResourceNodeId; 8]> {
        let mut out: SmallVec<[ResourceNodeId; 8]> = SmallVec::new();
        let mut visited: SmallVec<[ResourceNodeId; 16]> = SmallVec::new();
        let mut worklist: SmallVec<[ResourceNodeId; 16]> = seeds.iter().map(|d| d.node).collect();
        while let Some(nid) = worklist.pop() {
            if visited.contains(&nid) {
                continue;
            }
            visited.push(nid);
            out.push(nid);
            if let Some(node) = state.nodes.get(nid.0 as usize)
                && let ResourceOrigin::Local(loc) = node.origin
            {
                let loc_ty = self
                    .body
                    .locals
                    .get(loc.index())
                    .map_or(TermId::VOID, |m| m.ty.core);
                if (type_may_carry_view(self.pt.fcu, loc_ty, &self.view_protocol_traits)
                    || type_may_contain_closure(self.pt.fcu, loc_ty, 0))
                    && let Some(slot_deps) = state.local_deps.get(loc.index())
                {
                    for inner in slot_deps {
                        if !visited.contains(&inner.node) {
                            worklist.push(inner.node);
                        }
                    }
                }
            }
        }
        out
    }

    fn record_comp_deps(&mut self, deps: &[ViewDep]) {
        if self.effect_comp_dep_sets.is_empty() || deps.is_empty() {
            return;
        }
        for (set, _) in &mut self.effect_comp_dep_sets {
            union_deps(set, deps);
        }
    }

    fn mark_comp_may_suspend(&mut self) {
        for (_, suspended) in &mut self.effect_comp_dep_sets {
            *suspended = true;
        }
    }

    /// Issue 0155: after a `Capturing` `EffectHandle` computation may have suspended, any
    /// direct read or mutation of an outer local accesses the enclosing function's stack slot
    /// through `env_frame`. Record a `DepStrength::Alive` dependency on `local_nodes[local]`
    /// so returning or outliving that stack frame via `catch k: builtin.Continuation` is
    /// rejected with `E7306` / `E7302`.
    fn record_comp_local_node(&mut self, state: &TwoGraphState, local: LocalIdx, expr: ExprId) {
        if self.effect_comp_dep_sets.is_empty()
            || !self.effect_comp_dep_sets.iter().any(|(_, s)| *s)
        {
            return;
        }
        let Some(&nid) = state.local_nodes.get(local.index()) else {
            return;
        };
        let Some(node) = state.nodes.get(nid.0 as usize) else {
            return;
        };
        let dep = ViewDep {
            node: nid,
            generation: node.generation,
            interior_generation: None,
            nested: false,
            rebind_generation: None,
            layout_epoch: node.layout_epoch,
            field: FootprintEntry::WHOLE_SLOT,
            strength: DepStrength::Alive,
            origin_expr: expr,
            indirect_deref: false,
            from_connect: false,
            loaded_ptr: false,
            field_aliased: false,
            buffer_depth: 0,
            abstract_view: None,
            explicit_handle: false,
        };
        for (set, suspended) in &mut self.effect_comp_dep_sets {
            if *suspended {
                insert_dep(set, dep.clone());
            }
        }
    }

    fn check_handler_return_deps(
        &mut self,
        state: &TwoGraphState,
        ret_deps: &[ViewDep],
        ret_expr: ExprId,
    ) {
        let Some((op_decl, param_nodes, declared_slots, arm_pre_node_count)) =
            self.active_handler_arms.last().cloned()
        else {
            return;
        };
        if ret_expr.is_none() || ret_expr.index() >= self.body.tys.cores.len() {
            return;
        }
        let ret_ty = self.body.tys.cores[ret_expr.index()];
        let any_explicit_handle = ret_deps.iter().any(|d| d.explicit_handle);
        if !any_explicit_handle
            && !type_may_carry_view(self.pt.fcu, ret_ty, &self.view_protocol_traits)
            && !type_may_contain_closure(self.pt.fcu, ret_ty, 0)
        {
            return;
        }
        for dep in ret_deps {
            if let Some(&(_, slot)) = param_nodes.iter().find(|&&(nid, _)| nid == dep.node) {
                if !declared_slots.contains(&slot) {
                    if !self.try_mark_reported(
                        diag_code::UNDECLARED_RETURN_REACHABILITY,
                        ret_expr,
                        dep.node.0,
                    ) {
                        continue;
                    }
                    let op_name = self.decl_short_name(op_decl);
                    let target_desc = state
                        .nodes
                        .get(dep.node.0 as usize)
                        .map(|n| self.describe_resource(n.origin))
                        .unwrap_or_else(|| format!("parameter #{slot}"));
                    let mut notes = Vec::new();
                    self.push_help(
                        &mut notes,
                        format!(
                            "help: declare return reachability (`-> &param ...`) on `effect {op_name}`, or return an owned value instead of a view derived from {target_desc}"
                        ),
                    );
                    self.emit_error_with_notes(
                        ret_expr,
                        None,
                        diag_code::UNDECLARED_RETURN_REACHABILITY,
                        format!(
                            "effect handler for `{op_name}` returns view depending on request {target_desc} without declaring `&...` reachability on the effect signature"
                        ),
                        notes,
                    );
                }
            } else {
                // Issue 0049 Defect B / arm-local stack escape: returning or resuming a pointer
                // to storage allocated inside the handler arm itself escapes a dead stack frame.
                let is_arm_local = dep.node.0 >= arm_pre_node_count
                    || state
                        .nodes
                        .get(dep.node.0 as usize)
                        .is_some_and(|n| matches!(n.alive, AliveState::Dead { .. }));
                if is_arm_local
                    && state.nodes.get(dep.node.0 as usize).is_some_and(|n| {
                        matches!(
                            n.origin,
                            ResourceOrigin::Local(_) | ResourceOrigin::Temporary(_)
                        )
                    })
                    && self.try_mark_reported(diag_code::LOCAL_ADDRESS_ESCAPE, ret_expr, dep.node.0)
                {
                    let op_name = self.decl_short_name(op_decl);
                    let target_desc = state
                        .nodes
                        .get(dep.node.0 as usize)
                        .map(|n| self.describe_resource(n.origin))
                        .unwrap_or_else(|| "handler-local storage".to_string());
                    self.emit_error_with_notes(
                        ret_expr,
                        None,
                        diag_code::LOCAL_ADDRESS_ESCAPE,
                        format!(
                            "cannot return pointer or view to {target_desc} declared inside `{op_name}` handler arm: arm stack frame does not outlive the handler"
                        ),
                        Vec::new(),
                    );
                }
            }
        }
    }

    // The destructor receives a pointer to private storage. Only accesses via
    // pointers loaded from that storage reach the value's carried dependencies.
    fn apply_drop_effects(
        &mut self,
        state: &mut TwoGraphState,
        ty: TermId,
        deps: &DepSet,
        site: ExprId,
    ) {
        let Some(&attrs) = self.drop_receivers.get(&ty) else {
            return;
        };
        self.apply_receiver_effects(state, attrs, deps, site);
    }

    fn apply_receiver_effects(
        &mut self,
        state: &mut TwoGraphState,
        attrs: PointerParamAttrs,
        deps: &DepSet,
        site: ExprId,
    ) {
        for dep in deps {
            if dep.from_connect {
                continue;
            }
            if !attrs.contains(PointerParamAttrs::NOCAPTURE)
                && let Some(ResourceOrigin::Param(i)) =
                    state.nodes.get(dep.node.0 as usize).map(|n| n.origin)
                && let Some(cap) = self.param_captured.get_mut(i as usize)
            {
                *cap = true;
            }
            if attrs.contains(PointerParamAttrs::INDIRECT_READ) {
                self.record_access_for_dep(state, dep, FootprintKind::Read, site);
            }
            if attrs.contains(PointerParamAttrs::INDIRECT_WRITE) {
                self.record_access_for_dep(state, dep, FootprintKind::Write, site);
            }
            // A receiver can replace the tagged slot through a stored pointer,
            // including one rooted in an aggregate. Only LayoutStable views
            // observe this epoch. Writing through the payload view itself
            // cannot replace its enclosing tag.
            if attrs
                .intersects(PointerParamAttrs::INDIRECT_WRITE | PointerParamAttrs::INDIRECT_KILL)
                && dep.strength != DepStrength::LayoutStable
            {
                state.invalidate_layout_at(dep.node, &dep.field, site);
            }
            if attrs.contains(PointerParamAttrs::INDIRECT_KILL) {
                self.record_access_for_dep_with_field(
                    state,
                    dep,
                    FootprintKind::Kill,
                    INTERIOR_SUBVIEW_FIELD,
                    site,
                    None,
                );
                state.bump_interior_generation(dep.node, site);
            }
        }
    }

    /// Run dropck (`docs/resource-management/drop-elaboration.md`, Issue 0023, Issue 0125 Part 2)
    /// for a single local being dropped at `site_expr`, verifying that stored pointers dereferenced
    /// by `Drop.drop(*self)` AND every local `RuntimeAtom` referenced in `local`'s `TypeRef.env`
    /// still target live storage (`E7302`).
    fn check_dropck_for_local(
        &mut self,
        state: &mut TwoGraphState,
        local: LocalIdx,
        site_expr: ExprId,
    ) {
        let idx = local.index();
        let Some(meta) = self.body.locals.get(idx) else {
            return;
        };
        let ty = meta.ty.core;
        let env_id = meta.ty.env;
        let is_cont = type_contains_continuation(self.pt.fcu, ty, 0);
        let has_local_env = env_id != semantic_pool::RuntimeEnvId::EMPTY
            && self
                .pt
                .fcu
                .pool
                .env_flags(env_id)
                .contains(semantic_pool::RuntimeEnvFlags::HAS_LOCAL);
        if is_cont || has_local_env || self.type_drop_derefs_stored_pointer(ty, 0) {
            let own_node = state.local_nodes.get(idx).copied();
            if let Some(deps) = state.local_deps.get(idx) {
                for dep in deps {
                    if Some(dep.node) != own_node {
                        self.check_dep_valid(state, dep, site_expr);
                    }
                }
            }
            if has_local_env {
                let mut env_deps = DepSet::new();
                self.collect_runtime_env_deps(state, env_id, site_expr, &mut env_deps);
                for dep in &env_deps {
                    if Some(dep.node) != own_node {
                        self.check_dep_valid(state, dep, site_expr);
                    }
                }
            }
        }
        if let Some(receivers) = self.scheduled_drops.get(&(site_expr, local)).cloned() {
            let deps = state.local_deps[idx].clone();
            for attrs in receivers {
                self.apply_receiver_effects(state, attrs, &deps, site_expr);
            }
        } else if self.drop_receivers.contains_key(&ty) {
            let deps = state.local_deps[idx].clone();
            self.apply_drop_effects(state, ty, &deps, site_expr);
        }
        if !self.drop_env_footprints.is_empty() {
            self.apply_drop_env_footprints_for(state, ty, env_id, site_expr, Some(local));
        }
    }

    fn relocate_drop_env_global(
        &mut self,
        state: &TwoGraphState,
        gid: fcu::GlobalRuntimeId,
        fp: &FootprintEntry,
        site: FootprintSite,
    ) {
        match self.pt.fcu.runtime_origins.origin(gid) {
            Some(fcu::GlobalRuntimeOrigin::DefaultAllocator) => {}
            Some(fcu::GlobalRuntimeOrigin::ConstAddr { .. }) => {
                self.check_constant_access(fp.kind, site.expr);
            }
            Some(fcu::GlobalRuntimeOrigin::StaticAddr(decl)) => {
                if self.classify_static_read(decl) == StaticReadKind::Immutable {
                    self.check_immutable_static_access(decl, fp.kind, site.expr);
                }
                let mut relocated = fp.clone();
                relocated.root_kind = FootprintRootKind::GlobalStatic;
                relocated.slot = decl.0;
                self.record_footprint_guarded(relocated, &state.path_facts, site);
            }
            None => {
                if let Some(info) = self.pt.fcu.pool.global_runtime_info(gid) {
                    let mut relocated = fp.clone();
                    relocated.root_kind = FootprintRootKind::GlobalStatic;
                    relocated.slot = info.owner.0;
                    self.record_footprint_guarded(relocated, &state.path_facts, site);
                }
            }
        }
    }

    fn relocate_drop_env_atom(
        &mut self,
        state: &TwoGraphState,
        env_id: semantic_pool::RuntimeEnvId,
        atom_idx: u32,
        fp: &FootprintEntry,
        field: Projection,
        site: FootprintSite,
        depth: u32,
    ) {
        if depth > 16 || env_id == semantic_pool::RuntimeEnvId::EMPTY {
            return;
        }
        let atoms = self.pt.fcu.pool.env_atoms(env_id);
        let Some(&atom) = atoms.get(atom_idx as usize) else {
            return;
        };
        match atom.as_entry() {
            semantic_pool::RuntimeAtomKind::Global(gid) => {
                let mut adj = fp.clone();
                adj.field_or_target = field;
                self.relocate_drop_env_global(state, gid, &adj, site);
            }
            semantic_pool::RuntimeAtomKind::Rigid(decl) => {
                if let Some(caller_slot) = self.rigid_env_slot(decl) {
                    let mut relocated = fp.clone();
                    relocated.root_kind = FootprintRootKind::EnvParam;
                    relocated.slot = caller_slot;
                    relocated.field_or_target = field;
                    self.record_footprint_guarded(relocated, &state.path_facts, site);
                }
            }
            semantic_pool::RuntimeAtomKind::Local { slot, .. } => {
                let idx = slot as usize;
                let param_count =
                    (self.body.header.param_count as usize).min(self.body.locals.len());
                if let Some(carried) = state.local_deps.get(idx).cloned()
                    && !carried.is_empty()
                {
                    for dep in &carried {
                        let eff_field = dep.field.project(&field);
                        self.record_access_for_dep_at(state, dep, fp.kind, eff_field, site.clone());
                    }
                    if idx < param_count {
                        return;
                    }
                }
                if let Some(&nid) = state.local_nodes.get(idx)
                    && let Some(node) = state.nodes.get(nid.0 as usize)
                {
                    let dep = ViewDep {
                        node: nid,
                        generation: node.generation,
                        interior_generation: None,
                        nested: false,
                        rebind_generation: Some(node.rebind_generation),
                        layout_epoch: node.layout_epoch,
                        field: FootprintEntry::WHOLE_SLOT,
                        strength: DepStrength::Alive,
                        origin_expr: site.expr,
                        indirect_deref: false,
                        from_connect: false,
                        loaded_ptr: false,
                        field_aliased: false,
                        buffer_depth: 0,
                        abstract_view: None,
                        explicit_handle: false,
                    };
                    self.record_access_for_dep_at(state, &dep, fp.kind, field, site);
                }
            }
            semantic_pool::RuntimeAtomKind::Field {
                base_index,
                field_index,
            } => {
                let projected = Projection::Field(field_index).project(&field);
                self.relocate_drop_env_atom(
                    state,
                    env_id,
                    base_index,
                    fp,
                    projected,
                    site,
                    depth + 1,
                );
            }
            semantic_pool::RuntimeAtomKind::Bound { .. } => {}
        }
    }

    fn apply_drop_env_footprints_for(
        &mut self,
        state: &TwoGraphState,
        root_ty: TermId,
        env_id: semantic_pool::RuntimeEnvId,
        site_expr: ExprId,
        drop_local: Option<LocalIdx>,
    ) {
        self.relocated_drop_envs.insert((root_ty, env_id));
        let matching: SmallVec<[DropEnvFootprint; 4]> = self
            .drop_env_footprints
            .iter()
            .filter(|d| d.root_ty == root_ty)
            .cloned()
            .collect();
        for defp in matching {
            let site = FootprintSite {
                expr: site_expr,
                callee: None,
                drop_local,
                drop_ty: Some(root_ty),
            };
            let Some(actual) = crate::provider::drop_env_param_term(
                self.pt.fcu,
                defp.component_ty,
                defp.footprint.slot,
            ) else {
                continue;
            };
            match self.pt.fcu.pool.view(actual) {
                semantic_pool::TermData::RuntimeGlobal(gid) => {
                    self.relocate_drop_env_global(state, gid, &defp.footprint, site);
                }
                semantic_pool::TermData::Rigid {
                    decl,
                    sort: fcu::Sort::Runtime,
                } => {
                    if let Some(caller_slot) = self.rigid_env_slot(decl) {
                        let mut relocated = defp.footprint.clone();
                        relocated.root_kind = FootprintRootKind::EnvParam;
                        relocated.slot = caller_slot;
                        self.record_footprint_guarded(relocated, &state.path_facts, site);
                    }
                }
                semantic_pool::TermData::Hole {
                    index: hole,
                    sort: fcu::Sort::Runtime,
                } => {
                    self.relocate_drop_env_atom(
                        state,
                        env_id,
                        hole as u32,
                        &defp.footprint,
                        defp.footprint.field_or_target.clone(),
                        site,
                        0,
                    );
                }
                _ => {}
            }
        }
    }

    fn flush_remaining_drop_env_footprints(
        &mut self,
        state: &TwoGraphState,
        affine: &AffineCleanupOutput,
    ) {
        if self.drop_env_footprints.is_empty() {
            return;
        }
        let entries: Vec<DropEnvFootprint> = self.drop_env_footprints.to_vec();
        for defp in &entries {
            let (fallback_expr, fallback_local) = match defp.drop_site {
                Some((loc, expr)) => (expr, Some(loc)),
                None => (self.body.root, None),
            };
            let Some(actual) = crate::provider::drop_env_param_term(
                self.pt.fcu,
                defp.component_ty,
                defp.footprint.slot,
            ) else {
                continue;
            };
            match self.pt.fcu.pool.view(actual) {
                semantic_pool::TermData::RuntimeGlobal(_)
                | semantic_pool::TermData::Rigid { .. } => {
                    let already_covered = self
                        .relocated_drop_envs
                        .iter()
                        .any(|(rt, _)| *rt == defp.root_ty);
                    if !already_covered {
                        self.apply_drop_env_footprints_for(
                            state,
                            defp.root_ty,
                            semantic_pool::RuntimeEnvId::EMPTY,
                            fallback_expr,
                            fallback_local,
                        );
                    }
                }
                semantic_pool::TermData::Hole { .. } => {
                    // Cover partial field drops whose `site.drop_ty == defp.root_ty`.
                    for site in &affine.cleanup_sites {
                        if site.drop_ty == defp.root_ty
                            && let Some(meta) = self.body.locals.get(site.local.index())
                            && meta.ty.env != semantic_pool::RuntimeEnvId::EMPTY
                            && !self
                                .relocated_drop_envs
                                .contains(&(defp.root_ty, meta.ty.env))
                        {
                            self.apply_drop_env_footprints_for(
                                state,
                                defp.root_ty,
                                meta.ty.env,
                                ExprId(site.expr_id),
                                Some(site.local),
                            );
                        }
                    }
                    // Cover discarded temporaries and pointer-overwrite targets whose
                    // `TypeRef.env` was never attached to a scheduled local drop.
                    for i in 0..self.body.node_count() {
                        let eid = ExprId::new(i as u32);
                        let tref = self.body.ty(eid);
                        if tref.env == semantic_pool::RuntimeEnvId::EMPTY {
                            continue;
                        }
                        let matches_root = tref.core == defp.root_ty
                            || matches!(
                                self.pt.fcu.pool.view(tref.core),
                                semantic_pool::TermData::Pointer(inner) if inner == defp.root_ty
                            );
                        if matches_root
                            && !self.relocated_drop_envs.contains(&(defp.root_ty, tref.env))
                        {
                            self.apply_drop_env_footprints_for(
                                state,
                                defp.root_ty,
                                tref.env,
                                eid,
                                None,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Issue 0125 Part 2: validate all locals scheduled to drop at `site_expr` (e.g. `let _ = b1;`,
    /// `b1 = b2;`, early `return`, `break`, `continue`), catching dangling runtime-env allocators
    /// or pointers dereferenced by hidden `Drop` calls (`E7302`).
    fn check_scheduled_drops_at_expr(&mut self, state: &mut TwoGraphState, site_expr: ExprId) {
        let Some(locals) = self.scheduled_drops_by_expr.get(&site_expr).cloned() else {
            return;
        };
        for local in locals {
            self.check_dropck_for_local(state, local, site_expr);
        }
    }

    /// Exit the top lexical scope in reverse declaration order: for each local scheduled to be
    /// dropped at `exit_expr`, run dropck (`docs/resource-management/drop-elaboration.md`) to
    /// verify that any stored pointers dereferenced by user `Drop.drop(*self)` (or any local
    /// `RuntimeAtom` referenced in the local's `TypeRef.env`; Issue 0023) still target live
    /// storage, then kill the local's resource node.
    fn exit_top_scope_with_dropck(&mut self, state: &mut TwoGraphState, exit_expr: ExprId) {
        if state.prep_scopes.last() == Some(&state.scopes.len()) {
            state.prep_scopes.pop();
        }
        let Some(frame) = state.scopes.pop() else {
            return;
        };
        let scoped_frame = state.scoped_nodes.pop().unwrap_or_default();
        for &local in frame.iter().rev() {
            let idx = local.index();
            if self.scheduled_drops.contains_key(&(exit_expr, local)) {
                self.check_dropck_for_local(state, local, exit_expr);
            }
            if let Some(&nid) = state.local_nodes.get(idx) {
                state.kill_node(nid, exit_expr, KillReason::ScopeExit);
            }
        }
        for nid in scoped_frame.into_iter().rev() {
            state.kill_node(nid, exit_expr, KillReason::ScopeExit);
        }
    }

    fn is_outer_resource(
        state: &TwoGraphState,
        id: ResourceNodeId,
        limit: u32,
        depth: usize,
    ) -> bool {
        let Some(node) = state.nodes.get(id.0 as usize) else {
            return false;
        };
        // A static's node is allocated on first use, even inside the arm.
        // Conversely, arm-local bindings can have preallocated nodes.
        match node.origin {
            ResourceOrigin::GlobalStatic(_)
            | ResourceOrigin::RootRegion(_)
            | ResourceOrigin::Param(_)
            | ResourceOrigin::EnvParam(_) => true,
            ResourceOrigin::Local(loc) => {
                id.0 < limit && Self::local_scope_depth(state, loc) as usize <= depth
            }
            ResourceOrigin::Temporary(_)
            | ResourceOrigin::HeapAlloc(_)
            | ResourceOrigin::Constant => id.0 < limit,
        }
    }

    fn local_scope_depth(state: &TwoGraphState, local: LocalIdx) -> u32 {
        for (i, frame) in state.scopes.iter().enumerate() {
            if frame.contains(&local) {
                return (i + 1) as u32;
            }
        }
        0
    }

    /// Reject storing a lexical-block/loop-iteration-scoped synthetic stack backing slot
    /// (such as by-value `x.dyn(Trait)`) into a destination at a shallower scope depth (`E7306`).
    fn check_scoped_stack_escape(
        &mut self,
        state: &TwoGraphState,
        deps: &DepSet,
        dst_scope_depth: u32,
        assign_expr: ExprId,
        dst_desc: &str,
    ) {
        let assign_span = self.expr_span(assign_expr);
        for dep in deps {
            let Some(node) = state.nodes.get(dep.node.0 as usize) else {
                continue;
            };
            let Some(node_depth) = node.scoped_stack_depth else {
                continue;
            };
            if node_depth > dst_scope_depth
                && self.try_mark_reported(diag_code::LOCAL_ADDRESS_ESCAPE, assign_expr, dep.node.0)
            {
                let mut notes = Vec::new();
                if let Some(dsp) = self.valid_expr_span(node.decl_expr)
                    && dsp != assign_span
                {
                    self.push_note_span(
                        &mut notes,
                        dsp,
                        "stack-backed `dyn` trait object created here does not outlive its enclosing block or loop iteration"
                            .to_string(),
                    );
                }
                self.push_help(
                    &mut notes,
                    format!(
                        "help: keep by-value `.dyn(...)` within its enclosing block/iteration, or store the value in an allocator-backed container before assigning into {dst_desc}"
                    ),
                );
                self.emit_error_with_notes(
                    assign_expr,
                    None,
                    diag_code::LOCAL_ADDRESS_ESCAPE,
                    format!(
                        "cannot store stack-backed `dyn` trait object into outer {dst_desc}: backing stack slot does not outlive its enclosing block or loop iteration"
                    ),
                    notes,
                );
            }
        }
    }

    /// Returns `true` iff `ty` (or any field/element inside `ty`) has an explicit user `impl Drop`
    /// whose `drop(*self)` dereferences a pointer stored inside `self` (or passes `self` to a call).
    fn type_drop_derefs_stored_pointer(&mut self, ty: TermId, depth: usize) -> bool {
        let mut visited = SmallVec::<[TermId; 16]>::new();
        self.type_drop_derefs_stored_pointer_rec(ty, depth, &mut visited)
    }

    fn type_drop_derefs_stored_pointer_rec(
        &mut self,
        ty: TermId,
        depth: usize,
        visited: &mut SmallVec<[TermId; 16]>,
    ) -> bool {
        use semantic_pool::TermData;
        if depth > 12 || ty == TermId::ANY_TYPE || ty == TermId::VOID {
            return false;
        }
        if visited.contains(&ty) {
            return false;
        }
        visited.push(ty);
        let res = match self.pt.fcu.pool.view(ty) {
            TermData::Optional(inner)
            | TermData::Lift(inner)
            | TermData::Computation { result: inner, .. }
            | TermData::TypeCore { body: inner, .. }
            | TermData::RefinedTrait { base: inner, .. }
            | TermData::RefinedCallback { base: inner, .. } => {
                self.type_drop_derefs_stored_pointer_rec(inner, depth + 1, visited)
            }
            TermData::ErrorResult { errors, result } => {
                self.type_drop_derefs_stored_pointer_rec(result, depth + 1, visited)
                    || errors
                        .iter()
                        .any(|&e| self.type_drop_derefs_stored_pointer_rec(e, depth + 1, visited))
            }
            TermData::DeferredErrorResult { errors, result } => {
                self.type_drop_derefs_stored_pointer_rec(result, depth + 1, visited)
                    || self.type_drop_derefs_stored_pointer_rec(errors, depth + 1, visited)
            }
            TermData::Tuple(elems)
            | TermData::ValTuple(elems)
            | TermData::ClosureContextValue(elems) => elems
                .iter()
                .any(|&e| self.type_drop_derefs_stored_pointer_rec(e, depth + 1, visited)),
            TermData::ValListConcat { parts, .. } => parts
                .iter()
                .any(|&p| self.type_drop_derefs_stored_pointer_rec(p, depth + 1, visited)),
            TermData::Record(fields) | TermData::ValRecord(fields) => fields
                .iter()
                .any(|&(_, fty)| self.type_drop_derefs_stored_pointer_rec(fty, depth + 1, visited)),
            TermData::TraitObject { .. } => true,
            TermData::Closure { environment, .. } => environment
                .iter()
                .any(|&e| self.type_drop_derefs_stored_pointer_rec(e, depth + 1, visited)),
            TermData::ContextualClosure { signature, context } => {
                matches!(
                    self.pt.fcu.pool.view(signature),
                    TermData::TraitObject { .. }
                ) || self.type_drop_derefs_stored_pointer_rec(context, depth + 1, visited)
            }
            TermData::NormalForm { head, args, .. } => {
                crate::provider::owned_nf_elements(self.pt.fcu, head, &args, None)
                    .0
                    .into_iter()
                    .any(|a| self.type_drop_derefs_stored_pointer_rec(a, depth + 1, visited))
            }
            TermData::Nominal { decl, args } => {
                let mut found = false;
                if let Some(drop_trait) = self.pt.fcu.protocols.drop_trait
                    && let Some(imp_decl) =
                        self.pt
                            .fcu
                            .find_matching_trait_impl(drop_trait, ty, &[], &[])
                {
                    let mut drop_method_decl = None;
                    if let Some(hdr) = self.pt.fcu.decls.impls.get(imp_decl.0) {
                        for &raw_m in self.pt.fcu.pool.extra_slice(hdr.methods) {
                            let m_decl = DeclId(raw_m);
                            if self
                                .pt
                                .fcu
                                .decls
                                .meta(m_decl)
                                .is_some_and(|m| self.pt.fcu.pool.sym_str(m.name) == "drop")
                            {
                                drop_method_decl = Some(m_decl);
                                break;
                            }
                        }
                    }
                    if let Some(drop_fn) = drop_method_decl {
                        if let Ok(Some(drop_body)) =
                            self.provider.body_for(self.pt, VerifyKey::Decl(drop_fn))
                        {
                            let b = drop_body.as_ref();
                            let is_direct_self_slot = |e: ExprId| -> bool {
                                match b.expr_view(e) {
                                    ExprView::Local(l) => l.0 == 0,
                                    ExprView::PtrField { pointer, .. }
                                    | ExprView::PtrAnonField { pointer, .. } => {
                                        matches!(b.expr_view(pointer), ExprView::Local(l) if l.0 == 0)
                                    }
                                    _ => false,
                                }
                            };
                            let drop_mem = self
                                .pt
                                .fcu
                                .decls
                                .verify_summaries
                                .get(drop_fn.0)
                                .and_then(|sid| self.pt.fcu.summaries.get(*sid))
                                .and_then(|s| MemoryEffect::from_u8(s.memory_effect));
                            let carries_view =
                                type_may_carry_view(self.pt.fcu, ty, &self.view_protocol_traits);
                            for i in 0..b.node_count() {
                                let eid = ExprId(i as u32);
                                match b.expr_view(eid) {
                                    ExprView::ReadPtr(ptr)
                                    | ExprView::WritePtr { pointer: ptr, .. } => {
                                        if !is_direct_self_slot(ptr) {
                                            found = true;
                                            break;
                                        }
                                    }
                                    ExprView::Call { .. }
                                    | ExprView::CallSimple { .. }
                                    | ExprView::DynCall { .. }
                                    | ExprView::Intrinsic { .. }
                                        if carries_view
                                            && !matches!(drop_mem, Some(MemoryEffect::None)) =>
                                    {
                                        found = true;
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        } else if type_may_carry_view(self.pt.fcu, ty, &self.view_protocol_traits) {
                            // `drop_fn` body was already verified and freed (`BodyIrHandle::DROPPED`)
                            // or lives in a mounted `.flimg`. Dereferencing a stored pointer field
                            // records `ArgMemRead`/`ArgMemReadWrite`/`ReadOnly`/`Unknown` in its
                            // published `FnVerificationSummary` (unlike an empty `Drop` which has
                            // `MemoryEffect::None`).
                            let drop_mem = self
                                .pt
                                .fcu
                                .decls
                                .verify_summaries
                                .get(drop_fn.0)
                                .and_then(|sid| self.pt.fcu.summaries.get(*sid))
                                .and_then(|s| MemoryEffect::from_u8(s.memory_effect));
                            if !matches!(drop_mem, Some(MemoryEffect::None)) {
                                found = true;
                            }
                        }
                    }
                }
                if !found {
                    found = args
                        .iter()
                        .any(|&a| self.type_drop_derefs_stored_pointer_rec(a, depth + 1, visited));
                }
                if !found && let Some(hdr) = self.pt.fcu.decls.nominals.get(decl.0) {
                    if !hdr.fields.is_empty() {
                        let field_tys: SmallVec<[TermId; 8]> = self
                            .pt
                            .fcu
                            .pool
                            .extra_slice(hdr.fields)
                            .chunks_exact(2)
                            .map(|pair| TermId(pair[1]))
                            .collect();
                        for fty in field_tys {
                            if self.type_drop_derefs_stored_pointer_rec(fty, depth + 1, visited) {
                                found = true;
                                break;
                            }
                        }
                    }
                    if !found && !hdr.variants.is_empty() {
                        let words = self.pt.fcu.pool.extra_slice(hdr.variants).to_vec();
                        let mut i = 1usize;
                        'variants: while i + 2 < words.len() {
                            let fcount = words[i + 2] as usize;
                            i += 3;
                            for _ in 0..fcount {
                                if i + 1 < words.len()
                                    && self.type_drop_derefs_stored_pointer_rec(
                                        TermId(words[i + 1]),
                                        depth + 1,
                                        visited,
                                    )
                                {
                                    found = true;
                                    break 'variants;
                                }
                                i += 2;
                            }
                        }
                    }
                }
                found
            }
            _ => false,
        };
        visited.pop();
        res
    }

    fn emit_error_with_notes(
        &mut self,
        expr: ExprId,
        span_override: Option<SourceSpan>,
        code: u32,
        msg: impl Into<String>,
        notes: Vec<DiagNote>,
    ) -> DiagId {
        let span = span_override.unwrap_or_else(|| self.expr_span(expr));
        let id = if self.suppress_loop_diags || self.oracle.suppress_diagnostics() {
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
        if !self.suppress_loop_diags && self.output.first_error.is_none() {
            self.output.first_error = Some(id);
        }
        id
    }

    fn try_mark_reported(&mut self, code: u32, expr: ExprId, target_key: u32) -> bool {
        if !self.reported_diags.insert((code, expr, target_key)) {
            return false;
        }
        if matches!(
            code,
            diag_code::USE_AFTER_KILL | diag_code::LAYOUT_INVALIDATED
        ) {
            let span = self.expr_span(expr);
            if span.start > 0
                && !self
                    .reported_diag_spans
                    .insert((code, span.start, target_key))
            {
                return false;
            }
        }
        true
    }

    fn expr_span(&self, expr: ExprId) -> SourceSpan {
        if expr.is_some() && expr.index() < self.body.spans.len() {
            let r = self.body.span(expr);
            if r.start > 0 || r.end > 0 {
                return SourceSpan::new(r.start, r.end);
            }
        }
        SourceSpan::new(
            self.body.header.body_span.start,
            self.body.header.body_span.end,
        )
    }

    fn valid_expr_span(&self, expr: ExprId) -> Option<SourceSpan> {
        if expr.is_some() && expr.index() < self.body.spans.len() {
            let r = self.body.span(expr);
            if r.start < r.end {
                return Some(SourceSpan::new(r.start, r.end));
            }
        }
        None
    }

    fn valid_range_span(&self, range: body_ir::SourceRange) -> Option<SourceSpan> {
        if range.start < range.end {
            Some(SourceSpan::new(range.start, range.end))
        } else {
            None
        }
    }

    /// For a block whose closing brace ends a lexical scope, point cleanly to the closing `}`
    /// rather than underlining the entire multi-line block.
    fn scope_exit_span(&self, expr: ExprId) -> Option<SourceSpan> {
        let sp = self.valid_expr_span(expr)?;
        if matches!(
            self.body.expr_view(expr),
            ExprView::Block { .. } | ExprView::CallPrep { .. } | ExprView::Loop { .. }
        ) && sp.end > sp.start
        {
            Some(SourceSpan::new(sp.end.saturating_sub(1), sp.end))
        } else {
            Some(sp)
        }
    }

    /// Unwrap outer `Block` / `CallPrep` / `OptionalPresent` / `ErrorConvert` wrappers to locate
    /// the actual tail return expression so return diagnostics underline `local.ref` or
    /// `if ... { a } else { b }` instead of `{ ... }`.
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

    fn local_name(&self, local: LocalIdx) -> Option<&str> {
        self.body
            .locals
            .get(local.index())
            .and_then(|meta| meta.name.get())
            .map(|sym| self.pt.fcu.pool.sym_str(sym))
            .filter(|name| !name.is_empty() && !name.starts_with("__"))
    }

    fn param_name(&self, slot: u32) -> String {
        if let Some(name) = self.local_name(LocalIdx::new(slot)) {
            return name.to_string();
        }
        let param_count = self.body.header.param_count as u32;
        if slot >= param_count
            && let Some(sig) = self.pt.fcu.decls.sigs.get(self.body.header.decl.0)
            && let Some(param) = fcu_tyres::decode_param_decls(&self.pt.fcu.pool, sig.type_params)
                .into_iter()
                .filter(|p| p.sort == fcu::Sort::Runtime)
                .nth((slot - param_count) as usize)
            && let Some(sym) = param.name.get()
        {
            let name = self.pt.fcu.pool.sym_str(sym);
            if !name.is_empty() {
                return name.to_string();
            }
        }
        format!("param #{slot}")
    }

    fn decl_short_name(&self, decl: DeclId) -> String {
        if let Some(meta) = self.pt.fcu.decls.meta(decl) {
            let name = self.pt.fcu.pool.sym_str(meta.name);
            if !name.is_empty() {
                return name.to_string();
            }
        }
        if let Some(path) = self.pt.fcu.cold_meta.decl_path(decl) {
            if let Some(last) = path.rsplit('.').next() {
                if !last.is_empty() {
                    return last.to_string();
                }
            }
        }
        "<unknown>".to_string()
    }

    fn callee_param_name(&self, callee: DeclId, param_idx: u16) -> String {
        if callee == self.body.header.decl {
            return self.param_name(u32::from(param_idx));
        }
        // Only code generators encode ParamDecl records in normal_params.
        // Ordinary signatures store one domain TermId per parameter, with
        // no names. A domain is never a symbol, even for long signatures.
        let fcu = self.pt.fcu;
        if let Some(sig) = fcu.decls.sigs.get(callee.0) {
            let normal_count = crate::provider::inspect_fn_signature(fcu, sig.sig).0.len();
            if usize::from(param_idx) >= normal_count
                && let Some(param) = fcu_tyres::decode_param_decls(&fcu.pool, sig.type_params)
                    .into_iter()
                    .filter(|p| p.sort == fcu::Sort::Runtime)
                    .nth(usize::from(param_idx) - normal_count)
                && let Some(sym) = param.name.get()
            {
                let name = fcu.pool.sym_str(sym);
                if !name.is_empty() {
                    return name.to_string();
                }
            }
            if fcu
                .decls
                .meta(callee)
                .is_some_and(|m| m.kind == fcu::DeclKind::CodeGenerator)
                && let Some(sym) = fcu_tyres::decode_param_decls(&fcu.pool, sig.normal_params)
                    .get(usize::from(param_idx))
                    .and_then(|param| param.name.get())
            {
                let name = fcu.pool.sym_str(sym);
                if !name.is_empty() {
                    return name.to_string();
                }
            }
        }
        format!("param #{}", param_idx)
    }

    fn format_root_region(slot: u32) -> &'static str {
        match slot {
            0 => ".constant",
            1 => ".heap",
            2 => ".local",
            3 => ".global",
            4 => ".tls",
            5 => ".external",
            _ => ".external",
        }
    }

    fn describe_resource(&self, origin: ResourceOrigin) -> String {
        match origin {
            ResourceOrigin::Local(l) => match self.local_name(l) {
                Some(name) => format!("local `{name}`"),
                None => "local variable".to_string(),
            },
            ResourceOrigin::Param(idx) => match self.local_name(LocalIdx::new(idx)) {
                Some(name) => format!("parameter `{name}`"),
                None => format!("parameter #{idx}"),
            },
            ResourceOrigin::EnvParam(idx) => {
                let local = LocalIdx::new(self.body.header.param_count as u32 + idx);
                match self.local_name(local) {
                    Some(name) => format!("environment parameter `{name}`"),
                    None => format!("environment parameter #{idx}"),
                }
            }
            ResourceOrigin::Temporary(_) => "temporary value".to_string(),
            ResourceOrigin::HeapAlloc(_) => "heap allocation".to_string(),
            ResourceOrigin::GlobalStatic(decl) => {
                format!("static `{}`", self.decl_short_name(decl))
            }
            ResourceOrigin::Constant => "constant storage".to_string(),
            ResourceOrigin::RootRegion(root) => {
                format!("`{}`", Self::format_root_region(root as u32))
            }
        }
    }

    fn resource_short_ident(&self, origin: ResourceOrigin) -> Option<String> {
        match origin {
            ResourceOrigin::Local(l) => self.local_name(l).map(str::to_string),
            ResourceOrigin::Param(idx) => self.local_name(LocalIdx::new(idx)).map(str::to_string),
            ResourceOrigin::EnvParam(idx) => self
                .local_name(LocalIdx::new(self.body.header.param_count as u32 + idx))
                .map(str::to_string),
            ResourceOrigin::GlobalStatic(decl) => Some(self.decl_short_name(decl)),
            ResourceOrigin::RootRegion(root) => {
                Some(Self::format_root_region(root as u32).to_string())
            }
            ResourceOrigin::Constant => Some(".constant".to_string()),
            ResourceOrigin::Temporary(_) | ResourceOrigin::HeapAlloc(_) => None,
        }
    }

    fn format_param_view(&self, slot: u32, path: &Projection) -> String {
        use semantic_pool::TermData;
        let mut text = self.param_name(slot);
        let mut ty = self
            .body
            .locals
            .get(slot as usize)
            .map_or(TermId::ANY_TYPE, |m| m.ty.core);
        for &index in path.indices().unwrap_or_default() {
            while let TermData::Pointer(inner) | TermData::Lift(inner) = self.pt.fcu.pool.view(ty) {
                ty = inner;
            }
            let field = match self.pt.fcu.pool.view(ty) {
                TermData::Nominal { decl, .. } => {
                    self.pt.fcu.decls.nominals.get(decl.0).and_then(|hdr| {
                        self.pt
                            .fcu
                            .pool
                            .extra_slice(hdr.fields)
                            .chunks_exact(2)
                            .nth(index as usize)
                    })
                }
                _ => None,
            };
            text.push('.');
            if let Some([symbol, next]) = field {
                text.push_str(self.pt.fcu.pool.sym_str(semantic_pool::SymId(*symbol)));
                ty = TermId(*next);
            } else {
                text.push_str(&index.to_string());
                ty = TermId::ANY_TYPE;
            }
        }
        text
    }

    fn format_footprint_entry(&self, entry: &FootprintEntry) -> String {
        if entry.kind == FootprintKind::System {
            return "system()".to_string();
        }
        if entry.kind == FootprintKind::Alloc {
            return "alloc(.heap)".to_string();
        }
        let op = entry.kind.sexpr_name();
        let target = match entry.root_kind {
            FootprintRootKind::Param => {
                let base = self.param_name(entry.slot);
                if entry.field_or_target == FootprintEntry::WHOLE_SLOT {
                    base
                } else if entry.field_or_target.is_interior() {
                    let prefix = entry.field_or_target.interior_prefix();
                    if prefix == Projection::Whole {
                        format!("{base}.buffer()")
                    } else {
                        format!("{}.buffer()", self.format_param_view(entry.slot, &prefix))
                    }
                } else {
                    self.format_param_view(entry.slot, &entry.field_or_target)
                }
            }
            FootprintRootKind::EnvParam => {
                let local = LocalIdx::new(self.body.header.param_count as u32 + entry.slot);
                let base = self
                    .local_name(local)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("env #{}", entry.slot));
                if entry.field_or_target == FootprintEntry::WHOLE_SLOT {
                    base
                } else {
                    format!("{base}.{}", entry.field_or_target)
                }
            }
            FootprintRootKind::GlobalStatic => {
                let name = self.decl_short_name(DeclId(entry.slot));
                format!("{name}'cell")
            }
            FootprintRootKind::RootRegion => Self::format_root_region(entry.slot).to_string(),
            FootprintRootKind::ReturnSlot => "return".to_string(),
        };
        if entry.kind == FootprintKind::Connect {
            let dst = if let Projection::ConnectTarget(dst) = entry.field_or_target {
                self.param_name(dst)
            } else {
                "target".to_string()
            };
            format!("connect({target}, {dst})")
        } else {
            format!("{op}({target})")
        }
    }

    fn format_type_short(&self, ty: TermId) -> String {
        format_type_short_inner(self.pt.fcu, ty, 0)
    }

    fn push_note_span(&self, notes: &mut Vec<DiagNote>, span: SourceSpan, message: String) {
        if notes.iter().any(|n| n.span == span && n.message == message) {
            return;
        }
        notes.push(DiagNote {
            file: self.file,
            span,
            message,
        });
    }

    fn push_help(&self, notes: &mut Vec<DiagNote>, message: String) {
        notes.push(DiagNote {
            file: self.file,
            span: SourceSpan::DUMMY,
            message,
        });
    }

    fn extract_bool_fact(&self, expr: ExprId) -> Option<(PathFact, bool)> {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return None;
        }
        match self.body.expr_view(expr) {
            ExprView::Local(l) => Some((PathFact::Local(l), true)),
            ExprView::Not(inner) => self.extract_bool_fact(inner).map(|(l, v)| (l, !v)),
            ExprView::ScalarEq(lhs, rhs) => {
                match (self.body.expr_view(lhs), self.body.expr_view(rhs)) {
                    (ExprView::Local(l), ExprView::LitBool(b))
                    | (ExprView::LitBool(b), ExprView::Local(l)) => Some((PathFact::Local(l), b)),
                    _ => None,
                }
            }
            ExprView::Block { statements, result } if statements.is_empty() && result.is_some() => {
                self.extract_bool_fact(result)
            }
            _ => None,
        }
    }

    fn unary_call(body: BodyIrRef<'_>, expr: ExprId) -> Option<(DeclId, ExprId)> {
        let (callee, receiver) = match body.expr_view(expr) {
            ExprView::CallSimple { callee, arguments } if arguments.iter().count() == 1 => {
                (callee, arguments.iter().next()?)
            }
            ExprView::Call {
                callee, arguments, ..
            } if arguments.iter().count() == 1 => (callee, arguments.iter().next()?.value),
            _ => return None,
        };
        let decl = extract_direct_callee_decl(body, callee)?;
        // A trait default can be overridden by the selected implementation.
        if matches!(body.expr_view(callee), ExprView::TraitMethod { .. }) {
            return None;
        }
        Some((decl, receiver))
    }

    // Compose local scalar observations only along structural projections
    // of input zero. Following a loaded pointer would change the allocation.
    fn observation(&mut self, expr: ExprId) -> Option<(usize, Projection)> {
        let (mut decl, receiver) = Self::unary_call(self.body, expr)?;
        let mut memo = ViewMemo::default();
        let (slot, mut base) = self.input_projection(self.body, receiver, &mut memo)?;
        let mut seen = FxHashSet::default();
        while seen.len() < 128 && seen.insert(decl) {
            let meta = self.pt.fcu.decls.meta(decl)?;
            if meta.module != self.caller_module
                || !meta.flags.contains(DeclFlags::IS_SPEC)
                || decl == self.body.header.decl
            {
                return None;
            }
            let spec = self
                .provider
                .body_for(self.pt, VerifyKey::Decl(decl))
                .ok()??;
            let body = spec.as_ref().as_ref();
            let mut root = spec.root;
            loop {
                if root.is_none() {
                    return None;
                }
                match body.expr_view(root) {
                    ExprView::Return(e) => root = e,
                    ExprView::Block { statements, result } if statements.is_empty() => {
                        root = result
                    }
                    ExprView::ReadPtr(pointer) => {
                        let (0, path) = self.input_projection(body, pointer, &mut memo)? else {
                            return None;
                        };
                        return Some((slot, base.project(&path)));
                    }
                    _ => {
                        let (next, receiver) = Self::unary_call(body, root)?;
                        let (0, path) = self.input_projection(body, receiver, &mut memo)? else {
                            return None;
                        };
                        base = base.project(&path);
                        decl = next;
                        break;
                    }
                }
            }
        }
        None
    }

    fn matches_entry(
        &mut self,
        state: &TwoGraphState,
        actual: ExprId,
        expected: ExprId,
        fuel: &mut usize,
    ) -> bool {
        if actual.is_none()
            || expected.is_none()
            || *fuel == 0
            || self.body.ty(actual) != self.body.ty(expected)
        {
            return false;
        }
        *fuel -= 1;
        let operands = match (self.body.expr_view(actual), self.body.expr_view(expected)) {
            (ExprView::Local(local), _)
                if local.index() >= self.body.header.param_count as usize =>
            {
                if self.body.locals[local.index()]
                    .flags
                    .contains(body_ir::LocalFlags::MUTABLE)
                {
                    return false;
                }
                let decl = state.nodes[state.local_nodes[local.index()].0 as usize].decl_expr;
                if decl.is_none() {
                    return false;
                }
                let ExprView::Let { binding, value } = self.body.expr_view(decl) else {
                    return false;
                };
                return binding == local && self.matches_entry(state, value, expected, fuel);
            }
            (ExprView::Local(a), ExprView::Local(b)) => return a == b,
            (ExprView::LitI64(a), ExprView::LitI64(b)) => return a == b,
            (ExprView::LitU64(a), ExprView::LitU64(b)) => return a == b,
            (ExprView::ReadPtr(ptr), _) => {
                let Some(origin) = self.input_projection(self.body, ptr, &mut FxHashMap::default())
                else {
                    return false;
                };
                return self.observation(expected) == Some(origin);
            }
            (ExprView::ScalarLe(a, b), ExprView::ScalarLe(x, y))
            | (ExprView::ScalarLt(a, b), ExprView::ScalarLt(x, y))
            | (ExprView::ScalarGe(a, b), ExprView::ScalarGe(x, y))
            | (ExprView::ScalarGt(a, b), ExprView::ScalarGt(x, y))
            | (ExprView::ScalarEq(a, b), ExprView::ScalarEq(x, y)) => (a, b, x, y),
            (
                ExprView::IntBinary { op, left, right },
                ExprView::IntBinary {
                    op: rhs_op,
                    left: x,
                    right: y,
                },
            ) if op == rhs_op => (left, right, x, y),
            _ => return false,
        };
        let (a, b, x, y) = operands;
        self.matches_entry(state, a, x, fuel) && self.matches_entry(state, b, y, fuel)
    }

    fn branch_fact(&mut self, state: &TwoGraphState, expr: ExprId) -> Option<(PathFact, bool)> {
        if let Some(fact) = self.extract_bool_fact(expr) {
            return Some(fact);
        }
        let CompactOutcomesRef::Conditional { cases, .. } = self.body.contracts.outcomes? else {
            return None;
        };
        if self.suppress_loop_diags
            || self
                .output
                .footprint
                .iter()
                .any(|fp| fp.kind != FootprintKind::Read)
        {
            return None;
        }
        for case in cases {
            if self.matches_entry(state, expr, case.condition, &mut 128) {
                self.matched_conditions.insert(case.condition);
                return Some((PathFact::Entry(case.condition), true));
            }
        }
        None
    }

    fn record_footprint_guarded(
        &mut self,
        entry: FootprintEntry,
        facts: &[(PathFact, bool)],
        site: FootprintSite,
    ) {
        self.record_footprint(entry.clone());
        self.footprint_sites.entry(entry.clone()).or_insert(site);
        let key = SmallVec::from_slice(facts);
        if !self
            .guarded_footprints
            .iter()
            .any(|(e, f)| *e == entry && *f == key)
        {
            self.guarded_footprints.push((entry, key));
        }
    }

    // Keep the physical read in the footprint. An indirect load is separately
    // capped at P3 before its projection is merged into the summary.
    fn is_receiver_read(&self, entry: &FootprintEntry) -> bool {
        self.value_receiver
            && entry.kind == FootprintKind::Read
            && entry.root_kind == FootprintRootKind::Param
            && entry.slot == 0
            && matches!(
                entry.field_or_target,
                Projection::Whole | Projection::Field(_) | Projection::Path(_)
            )
    }

    fn record_footprint(&mut self, entry: FootprintEntry) {
        if !self.output.footprint.contains(&entry) {
            self.output.footprint.push(entry.clone());
        }
        match (entry.kind, entry.root_kind) {
            (FootprintKind::System, _) => {
                self.output.memory_effect = MemoryEffect::Unknown;
                self.output.purity_tier = PurityTier::P0;
                self.output.clears_no_sync = true;
            }
            (FootprintKind::Alloc, _) => {
                self.output.memory_effect =
                    join_memory_effect(self.output.memory_effect, MemoryEffect::Unknown);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P1);
            }
            (FootprintKind::Read, FootprintRootKind::Param) => {
                if let Some(flag) = self.param_read.get_mut(entry.slot as usize) {
                    *flag = true;
                }
                // LLVM `memory(argmem: read)` only covers direct `ptr`-typed parameters;
                // pointers smuggled inside by-value structs/enums/tuples/optionals require
                // at least `MemoryEffect::ReadOnly` so callers' stores are not DSE'd!
                let param_is_direct_ptr = self
                    .body
                    .locals
                    .get(entry.slot as usize)
                    .is_some_and(|loc| type_is_pointer(self.pt.fcu, loc.ty.core));
                let eff = if param_is_direct_ptr {
                    MemoryEffect::ArgMemRead
                } else {
                    MemoryEffect::ReadOnly
                };
                self.output.memory_effect = join_memory_effect(self.output.memory_effect, eff);
                if !self.is_receiver_read(&entry) {
                    self.output.purity_tier =
                        join_purity_tier(self.output.purity_tier, PurityTier::P3);
                }
            }
            (FootprintKind::Write | FootprintKind::Kill, FootprintRootKind::Param) => {
                if let Some(flag) = self.param_written.get_mut(entry.slot as usize) {
                    *flag = true;
                }
                let param_is_direct_ptr = self
                    .body
                    .locals
                    .get(entry.slot as usize)
                    .is_some_and(|loc| type_is_pointer(self.pt.fcu, loc.ty.core));
                let eff = if param_is_direct_ptr {
                    MemoryEffect::ArgMemReadWrite
                } else {
                    MemoryEffect::Unknown
                };
                self.output.memory_effect = join_memory_effect(self.output.memory_effect, eff);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P2);
                if entry.kind == FootprintKind::Kill {
                    self.output.clears_no_free = true;
                }
            }
            (FootprintKind::Read, FootprintRootKind::EnvParam) => {
                let param_count =
                    (self.body.header.param_count as usize).min(self.body.locals.len());
                let env_is_direct_ptr = self
                    .body
                    .locals
                    .get(param_count + entry.slot as usize)
                    .is_some_and(|loc| {
                        let mut t = loc.ty.core;
                        if let semantic_pool::TermData::Lift(inner) = self.pt.fcu.pool.view(t) {
                            t = inner;
                        }
                        type_is_pointer(self.pt.fcu, t)
                    });
                let eff = if env_is_direct_ptr {
                    MemoryEffect::ArgMemRead
                } else {
                    MemoryEffect::ReadOnly
                };
                self.output.memory_effect = join_memory_effect(self.output.memory_effect, eff);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P3);
            }
            (FootprintKind::Write | FootprintKind::Kill, FootprintRootKind::EnvParam) => {
                let param_count =
                    (self.body.header.param_count as usize).min(self.body.locals.len());
                let env_is_direct_ptr = self
                    .body
                    .locals
                    .get(param_count + entry.slot as usize)
                    .is_some_and(|loc| {
                        let mut t = loc.ty.core;
                        if let semantic_pool::TermData::Lift(inner) = self.pt.fcu.pool.view(t) {
                            t = inner;
                        }
                        type_is_pointer(self.pt.fcu, t)
                    });
                let eff = if env_is_direct_ptr {
                    MemoryEffect::ArgMemReadWrite
                } else {
                    MemoryEffect::Unknown
                };
                self.output.memory_effect = join_memory_effect(self.output.memory_effect, eff);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P2);
                if entry.kind == FootprintKind::Kill {
                    self.output.clears_no_free = true;
                }
            }
            (FootprintKind::Read, FootprintRootKind::RootRegion) => {
                if entry.slot != MemoryRootKind::Constant as u32 {
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                    self.output.purity_tier =
                        join_purity_tier(self.output.purity_tier, PurityTier::P3);
                }
            }
            (FootprintKind::Read, FootprintRootKind::GlobalStatic) => {
                match self.classify_static_read(DeclId(entry.slot)) {
                    StaticReadKind::Volatile => {
                        self.output.clears_no_sync = true;
                        self.output.memory_effect = MemoryEffect::Unknown;
                        self.output.purity_tier = PurityTier::P0;
                    }
                    StaticReadKind::Mutable | StaticReadKind::InteriorMutable => {
                        self.output.memory_effect =
                            join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                        self.output.purity_tier =
                            join_purity_tier(self.output.purity_tier, PurityTier::P3);
                    }
                    StaticReadKind::Immutable => {
                        // DR-0016 (Issue 0182): pure initialized immutable `static` reads are
                        // referentially transparent (P4/P5), matching `MemoryRootKind::Constant`.
                    }
                }
            }
            (
                FootprintKind::Write | FootprintKind::Kill,
                FootprintRootKind::GlobalStatic | FootprintRootKind::RootRegion,
            ) => {
                self.output.memory_effect = MemoryEffect::Unknown;
                self.output.purity_tier = PurityTier::P0;
                if entry.kind == FootprintKind::Kill {
                    self.output.clears_no_free = true;
                }
            }
            _ => {}
        }
    }

    fn record_access_for_dep(
        &mut self,
        state: &TwoGraphState,
        dep: &ViewDep,
        kind: FootprintKind,
        site_expr: ExprId,
    ) {
        self.record_access_for_dep_with_field(state, dep, kind, dep.field.clone(), site_expr, None);
    }

    fn record_access_for_dep_with_field(
        &mut self,
        state: &TwoGraphState,
        dep: &ViewDep,
        kind: FootprintKind,
        field_or_target: Projection,
        site_expr: ExprId,
        callee: Option<DeclId>,
    ) {
        let site = FootprintSite {
            expr: site_expr,
            callee,
            drop_local: None,
            drop_ty: None,
        };
        self.record_access_for_dep_at(state, dep, kind, field_or_target, site);
    }

    /// DR-0015 Option A: forbid deriving a safe non-volatile `*T` pointer from a
    /// `^attrs.mem.volatile` field outside direct `ReadPtr`/`WritePtr`/`BitWritePtr`.
    /// Direct field reads/writes (`r.field.*` / `r.field.* = v`), `*VolatileNewtype`
    /// projections (where the pointee type itself carries `^attrs.mem.volatile`), and
    /// explicit `unsafe { ... }` blocks remain allowed.
    fn check_safe_volatile_field_ptr_escape(
        &mut self,
        container_expr: ExprId,
        declaration: body_ir::OptDeclId,
        index: u32,
        ptr_expr: ExprId,
    ) {
        let decl = declaration.get().or_else(|| {
            if container_expr.is_none() || container_expr.index() >= self.body.node_count() {
                return None;
            }
            let mut ty = self.body.ty(container_expr).core;
            for _ in 0..4 {
                match self.pt.fcu.pool.view(ty) {
                    semantic_pool::TermData::Pointer(inner)
                    | semantic_pool::TermData::Lift(inner) => ty = inner,
                    semantic_pool::TermData::Nominal { decl, .. } => return Some(decl),
                    _ => return None,
                }
            }
            None
        });
        let Some(d) = decl else {
            return;
        };
        if !self
            .pt
            .fcu
            .decls
            .is_field_volatile(&self.pt.fcu.pool, d, index)
        {
            return;
        }
        if ptr_expr.is_none() || ptr_expr.index() >= self.body.node_count() {
            return;
        }
        let pointee = match self.pt.fcu.pool.view(self.body.ty(ptr_expr).core) {
            semantic_pool::TermData::Pointer(inner) => inner,
            _ => return,
        };
        if type_contains_volatile(self.pt.fcu, pointee, 0) {
            return;
        }
        if self.try_mark_reported(diag_code::LOCAL_REACHABILITY_VIOLATION, ptr_expr, index) {
            let mut notes = Vec::new();
            self.push_help(
                &mut notes,
                "help: read or write the volatile field directly (`r.field.*` / `r.field.* = v`), wrap the register in a `^attrs.mem.volatile` newtype/struct, or use `unsafe { ... }`".to_string(),
            );
            self.emit_error_with_notes(
                ptr_expr,
                None,
                diag_code::LOCAL_REACHABILITY_VIOLATION,
                "cannot derive non-volatile pointer `*T` from `^attrs.mem.volatile` field outside `unsafe`",
                notes,
            );
        }
    }

    fn check_guard_protected_write(&mut self, nid: ResourceNodeId, site_expr: ExprId) {
        if self.guard_protected_nodes.is_empty() {
            return;
        }
        if let Some(&(_, reason)) = self
            .guard_protected_nodes
            .iter()
            .rev()
            .find(|&&(n, _)| n == nid)
            && self.try_mark_reported(diag_code::LAYOUT_INVALIDATED, site_expr, nid.0)
        {
            self.emit_error_with_notes(
                site_expr,
                None,
                diag_code::LAYOUT_INVALIDATED,
                reason,
                Vec::new(),
            );
        }
    }

    fn push_guard_protected_for_pattern(
        &mut self,
        state: &TwoGraphState,
        pat: PatId,
        scrutinee_local: Option<LocalIdx>,
        scrutinee_ty: TermId,
    ) {
        if let Some(loc) = scrutinee_local
            && scrutinee_ty != TermId::ANY_TYPE
            && !(self.pat_is_observe_view(pat) && !type_is_enum(self.pt.fcu, scrutinee_ty))
            && !crate::affine_cleanup::is_copy_with_proven_rigids(
                self.pt,
                scrutinee_ty,
                self.provider,
                &self.proven_copy_rigids,
                0,
            )
            && let Some(&nid) = state.local_nodes.get(loc.index())
        {
            self.guard_protected_nodes
                .push((nid, "cannot mutate matched scrutinee inside a match guard"));
        }
        let mut pat_locals: SmallVec<[LocalIdx; 4]> = SmallVec::new();
        self.collect_pattern_binding_locals(pat, &mut pat_locals);
        for loc in pat_locals {
            let loc_ty = self
                .body
                .locals
                .get(loc.index())
                .map_or(TermId::ANY_TYPE, |m| m.ty.core);
            if loc_ty != TermId::ANY_TYPE
                && !crate::affine_cleanup::is_copy_with_proven_rigids(
                    self.pt,
                    loc_ty,
                    self.provider,
                    &self.proven_copy_rigids,
                    0,
                )
                && let Some(&nid) = state.local_nodes.get(loc.index())
            {
                self.guard_protected_nodes.push((
                    nid,
                    "cannot mutate non-Copy pattern binding inside a match guard",
                ));
            }
        }
    }

    fn pat_is_observe_view(&self, pat: PatId) -> bool {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return false;
        }
        match self.body.pat_view(pat) {
            PatView::Observe { .. } => true,
            PatView::Guard { pattern: inner, .. }
            | PatView::Then { first: inner, .. }
            | PatView::Remap { pattern: inner, .. } => self.pat_is_observe_view(inner),
            _ => false,
        }
    }

    fn collect_pattern_binding_locals(&self, pat: PatId, out: &mut SmallVec<[LocalIdx; 4]>) {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return;
        }
        match self.body.pat_view(pat) {
            PatView::Binding { local, inner } => {
                if !out.contains(&local) {
                    out.push(local);
                }
                if inner.is_some() {
                    self.collect_pattern_binding_locals(inner, out);
                }
            }
            PatView::Observe { inner, .. } => {
                // `PatView::Observe` is a non-owning view observer (e.g. `ListPatternView`
                // `[_, _]`), not a bitwise-copied `PatView::Binding`. Recurse into `inner`
                // without protecting the synthetic observer local.
                if inner.is_some() {
                    self.collect_pattern_binding_locals(inner, out);
                }
            }
            PatView::OptionalPresent(inner)
            | PatView::ErrorResult { inner, .. }
            | PatView::Remap { pattern: inner, .. }
            | PatView::Guard { pattern: inner, .. } => {
                self.collect_pattern_binding_locals(inner, out);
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
                    self.collect_pattern_binding_locals(f, out);
                }
            }
            PatView::AnonRecord(fields) => {
                for (_, f) in fields.iter() {
                    self.collect_pattern_binding_locals(f, out);
                }
            }
            PatView::Then { first, next, .. } => {
                self.collect_pattern_binding_locals(first, out);
                self.collect_pattern_binding_locals(next, out);
            }
            _ => {}
        }
    }

    fn record_access_for_dep_at(
        &mut self,
        state: &TwoGraphState,
        dep: &ViewDep,
        kind: FootprintKind,
        field_or_target: Projection,
        site: FootprintSite,
    ) {
        let site_expr = site.expr;
        let Some(node) = state.nodes.get(dep.node.0 as usize) else {
            return;
        };
        if node.origin == ResourceOrigin::Constant {
            self.check_constant_access(kind, site_expr);
        } else if let ResourceOrigin::GlobalStatic(decl) = node.origin
            && self.classify_static_read(decl) == StaticReadKind::Immutable
        {
            self.check_immutable_static_access(decl, kind, site_expr);
        }
        if matches!(
            kind,
            FootprintKind::Write | FootprintKind::Kill | FootprintKind::Move
        ) {
            self.check_guard_protected_write(dep.node, site_expr);
        }
        if matches!(
            kind,
            FootprintKind::Write | FootprintKind::Kill | FootprintKind::Move
        ) && let ResourceOrigin::Param(slot) = node.origin
            && (self.reach_facts.read_only.contains(&slot)
                || self
                    .cap_store
                    .is_read_only(&self.view_rel, &ViewTerm::param(slot)))
            && !self
                .cap_store
                .entails(&self.view_rel, &ViewTerm::param(slot), CapKind::Writable)
            && self.try_mark_reported(diag_code::LOCAL_REACHABILITY_VIOLATION, site_expr, slot)
        {
            self.emit_error_with_notes(
                site_expr,
                None,
                diag_code::LOCAL_REACHABILITY_VIOLATION,
                "cannot mutate a read-only view (`ghost.mutability`)",
                Vec::new(),
            );
        }
        // Track active closure body effects for HO-DOSL `CallSpec` extraction.
        // Only the closure's OWN parameters (`active_closure_param_nodes_indexed`) map to
        // `ViewTerm::param(pi)` so captured outer caller parameters never collide with closure
        // parameter indices (captured outer accesses are already recorded directly on the
        // enclosing function's state/footprint when the closure body is evaluated).
        if let Some(ref mut clos_effs) = self.active_closure_effects {
            let eff_term = if let Some(&(pi, _)) = self
                .active_closure_param_nodes_indexed
                .iter()
                .find(|&&(_, pnid)| pnid == dep.node)
            {
                Some(ViewTerm::param(pi))
            } else {
                match node.origin {
                    ResourceOrigin::GlobalStatic(d) => {
                        Some(ViewTerm::Reach(ViewSlot::GlobalStatic(d.0)))
                    }
                    ResourceOrigin::RootRegion(r) => Some(ViewTerm::Root(r)),
                    _ => None,
                }
            };
            if let Some(vt) = eff_term {
                let item = match kind {
                    FootprintKind::Read => Some(CallEffectItem::Read(vt)),
                    FootprintKind::Write => Some(CallEffectItem::Write(vt)),
                    FootprintKind::Kill => Some(CallEffectItem::Kill(vt)),
                    FootprintKind::System => Some(CallEffectItem::System),
                    FootprintKind::Connect => Some(CallEffectItem::Connect {
                        src: vt,
                        dst: ViewTerm::Root(MemoryRootKind::External),
                    }),
                    _ => None,
                };
                if let Some(item) = item
                    && !clos_effs.contains(&item)
                {
                    clos_effs.push(item);
                }
            }
        }
        // LLVM `memory(argmem: read)` / `memory(argmem: readwrite)` ONLY covers direct
        // parameter pointers (`GEP(param_ptr, offset)`). Any access through a pointer loaded
        // from memory (`dep.indirect_deref`), a deref projection, or an interior heap buffer
        // subview accesses memory outside `argmem` and MUST promote to `ReadOnly` / `Unknown`
        // (Issue 0032).
        let is_indirect_mem =
            dep.indirect_deref || field_or_target.is_deref_value() || field_or_target.is_interior();
        if is_indirect_mem {
            match kind {
                FootprintKind::Read => {
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                    self.output.purity_tier =
                        join_purity_tier(self.output.purity_tier, PurityTier::P3);
                }
                FootprintKind::Write | FootprintKind::Kill => {
                    self.output.memory_effect = MemoryEffect::Unknown;
                    self.output.purity_tier =
                        join_purity_tier(self.output.purity_tier, PurityTier::P2);
                    if kind == FootprintKind::Kill {
                        self.output.clears_no_free = true;
                    }
                }
                _ => {}
            }
        }
        match node.origin {
            ResourceOrigin::Param(idx) => {
                if dep.indirect_deref
                    && let Some(flags) = self.param_indirect.get_mut(idx as usize)
                {
                    *flags |= match kind {
                        FootprintKind::Read => PointerParamAttrs::INDIRECT_READ,
                        FootprintKind::Write => PointerParamAttrs::INDIRECT_WRITE,
                        FootprintKind::Kill => PointerParamAttrs::INDIRECT_KILL,
                        _ => PointerParamAttrs::empty(),
                    };
                }
                self.record_footprint_guarded(
                    FootprintEntry {
                        kind,
                        root_kind: FootprintRootKind::Param,
                        slot: idx,
                        field_or_target,
                    },
                    &state.path_facts,
                    site,
                );
            }
            ResourceOrigin::EnvParam(idx) => {
                self.record_footprint_guarded(
                    FootprintEntry {
                        kind,
                        root_kind: FootprintRootKind::EnvParam,
                        slot: idx,
                        field_or_target,
                    },
                    &state.path_facts,
                    site,
                );
            }
            ResourceOrigin::GlobalStatic(decl) => {
                self.record_footprint_guarded(
                    FootprintEntry {
                        kind,
                        root_kind: FootprintRootKind::GlobalStatic,
                        slot: decl.0,
                        field_or_target,
                    },
                    &state.path_facts,
                    site,
                );
            }
            ResourceOrigin::RootRegion(root) => {
                self.record_footprint_guarded(
                    FootprintEntry {
                        kind,
                        root_kind: FootprintRootKind::RootRegion,
                        slot: root as u32,
                        field_or_target,
                    },
                    &state.path_facts,
                    site,
                );
            }
            ResourceOrigin::Local(_)
            | ResourceOrigin::Temporary(_)
            | ResourceOrigin::HeapAlloc(_)
            | ResourceOrigin::Constant => {
                // Non-escaping private local storage / constant reads stay internal to the body!
            }
        }
    }

    fn check_dep_valid(&mut self, state: &TwoGraphState, dep: &ViewDep, use_expr: ExprId) {
        let Some(node) = state.nodes.get(dep.node.0 as usize) else {
            return;
        };
        let target_desc = self.describe_resource(node.origin);
        let short_ident = self.resource_short_ident(node.origin);
        let use_span = self.expr_span(use_expr);

        if let AliveState::Dead { kill_expr, reason } = node.alive {
            if !self.try_mark_reported(diag_code::USE_AFTER_KILL, use_expr, dep.node.0) {
                return;
            }
            let msg = match reason {
                KillReason::ScopeExit => format!(
                    "use of invalidated memory view: {target_desc} was dropped when its scope ended"
                ),
                KillReason::TemporaryEnd => {
                    "use of invalidated memory view: target temporary value was dropped at the end of its statement"
                        .to_string()
                }
                KillReason::ExplicitKill => format!(
                    "use of invalidated memory view: {target_desc} was killed before this access"
                ),
            };
            let mut notes = Vec::new();
            if let Some(osp) = self.valid_expr_span(dep.origin_expr)
                && osp != use_span
            {
                self.push_note_span(
                    &mut notes,
                    osp,
                    format!("memory view referencing {target_desc} created here"),
                );
            }
            match reason {
                KillReason::ScopeExit => {
                    if let Some(ksp) = self.scope_exit_span(kill_expr)
                        && ksp != use_span
                    {
                        self.push_note_span(
                            &mut notes,
                            ksp,
                            format!("{target_desc} went out of scope and was killed here"),
                        );
                    }
                    self.push_help(
                        &mut notes,
                        format!(
                            "help: ensure {target_desc} outlives all pointers and views derived from it"
                        ),
                    );
                }
                KillReason::TemporaryEnd => {
                    if let Some(ksp) = self.valid_expr_span(kill_expr)
                        && ksp != use_span
                    {
                        self.push_note_span(
                            &mut notes,
                            ksp,
                            "temporary value dropped at the end of this statement".to_string(),
                        );
                    }
                    self.push_help(
                        &mut notes,
                        "help: bind the temporary value to a `let` variable before taking a reference or view"
                            .to_string(),
                    );
                }
                KillReason::ExplicitKill => {
                    if let Some(ksp) = self.valid_expr_span(kill_expr)
                        && ksp != use_span
                    {
                        self.push_note_span(&mut notes, ksp, format!("{target_desc} killed here"));
                    }
                }
            }
            self.emit_error_with_notes(use_expr, None, diag_code::USE_AFTER_KILL, msg, notes);
            return;
        }
        if dep.generation != node.generation {
            if !self.try_mark_reported(diag_code::USE_AFTER_KILL, use_expr, dep.node.0) {
                return;
            }
            let cause_expr = node.gen_bump_expr;
            let msg = format!(
                "use of invalidated memory view: {target_desc} may have been reallocated or killed"
            );
            let mut notes = Vec::new();
            if let Some(osp) = self.valid_expr_span(dep.origin_expr)
                && osp != use_span
            {
                self.push_note_span(
                    &mut notes,
                    osp,
                    format!("memory view referencing {target_desc} created here"),
                );
            }
            if let Some(csp) = self.valid_expr_span(cause_expr)
                && csp != use_span
            {
                self.push_note_span(
                    &mut notes,
                    csp,
                    format!("{target_desc} may be invalidated (killed or reallocated) here"),
                );
            }
            if let Some(name) = short_ident {
                self.push_help(
                    &mut notes,
                    format!("help: re-acquire the view from `{name}` after the mutating operation"),
                );
            }
            self.emit_error_with_notes(use_expr, None, diag_code::USE_AFTER_KILL, msg, notes);
            return;
        }
        if self.unsafe_depth == 0
            && let Some(cause_expr) = node.interior_invalidation(dep)
        {
            if !self.try_mark_reported(diag_code::USE_AFTER_KILL, use_expr, dep.node.0) {
                return;
            }
            let msg = format!(
                "use of invalidated memory view: backing storage of {target_desc} may have been reallocated or killed"
            );
            let mut notes = Vec::new();
            if let Some(osp) = self.valid_expr_span(dep.origin_expr)
                && osp != use_span
            {
                self.push_note_span(
                    &mut notes,
                    osp,
                    format!("memory view into {target_desc} created here"),
                );
            }
            if let Some(csp) = self.valid_expr_span(cause_expr)
                && csp != use_span
            {
                self.push_note_span(
                    &mut notes,
                    csp,
                    format!("backing storage of {target_desc} may be reallocated or cleared here"),
                );
            }
            if let Some(name) = short_ident {
                self.push_help(
                    &mut notes,
                    format!(
                        "help: re-acquire the view from `{name}` after modifying its backing buffer"
                    ),
                );
            }
            self.emit_error_with_notes(use_expr, None, diag_code::USE_AFTER_KILL, msg, notes);
            return;
        }
        if self.unsafe_depth == 0
            && let Some(rg) = dep.rebind_generation
        {
            if rg != node.rebind_generation {
                if !self.try_mark_reported(diag_code::USE_AFTER_KILL, use_expr, dep.node.0) {
                    return;
                }
                let cause_expr = node.rebind_bump_expr;
                let msg = format!(
                    "use of invalidated memory view: {target_desc} was overwritten or rebound before this access"
                );
                let mut notes = Vec::new();
                if let Some(osp) = self.valid_expr_span(dep.origin_expr)
                    && osp != use_span
                {
                    self.push_note_span(
                        &mut notes,
                        osp,
                        format!("memory view or runtime-dependent handle referencing {target_desc} created here"),
                    );
                }
                if let Some(csp) = self.valid_expr_span(cause_expr)
                    && csp != use_span
                {
                    self.push_note_span(
                        &mut notes,
                        csp,
                        format!("{target_desc} was overwritten or killed here"),
                    );
                }
                self.emit_error_with_notes(use_expr, None, diag_code::USE_AFTER_KILL, msg, notes);
                return;
            }
        }
        if let Some(cause_expr) = node.layout_invalidation(dep) {
            if !self.try_mark_reported(diag_code::LAYOUT_INVALIDATED, use_expr, dep.node.0) {
                return;
            }
            let msg = format!(
                "use of invalidated variant payload view: enclosing enum ({target_desc}) was overwritten"
            );
            let mut notes = Vec::new();
            if let Some(osp) = self.valid_expr_span(dep.origin_expr)
                && osp != use_span
            {
                self.push_note_span(
                    &mut notes,
                    osp,
                    format!("variant payload view borrowed from {target_desc} here"),
                );
            }
            if let Some(csp) = self.valid_expr_span(cause_expr)
                && csp != use_span
            {
                self.push_note_span(
                    &mut notes,
                    csp,
                    format!(
                        "enclosing enum ({target_desc}) overwritten here, invalidating prior variant layout"
                    ),
                );
            }
            if let Some(name) = short_ident {
                self.push_help(
                    &mut notes,
                    format!(
                        "help: match on `{name}` again after overwriting it to obtain a valid payload view"
                    ),
                );
            }
            self.emit_error_with_notes(use_expr, None, diag_code::LAYOUT_INVALIDATED, msg, notes);
        }
    }

    fn verify_return_deps(&mut self, state: &TwoGraphState, deps: &[ViewDep], ret_expr: ExprId) {
        // `ExprView::Return(val)` itself has type `TermId::NEVER`; inspect the returned value
        // expression `val` so explicit `return ...` and `!` propagation check the real return type.
        let value_expr = if ret_expr.is_some()
            && ret_expr.index() < self.body.node_count()
            && let ExprView::Return(val) = self.body.expr_view(ret_expr)
            && val.is_some()
        {
            val
        } else {
            ret_expr
        };
        let diag_ret_expr = self.tail_return_expr(value_expr);
        // Issue 0127: reject returning a parameter-borrowing function or closure coerced into
        // an unannotated callable return type (`fn get_id() -> fn(*u8) -> *u8 { id_u8 }`).
        self.check_no_borrowing_callable_escape(state, value_expr, "a function return value");
        let diag_ret_span = self.expr_span(diag_ret_expr);
        let (ret_ty, ret_env) =
            if value_expr.is_some() && value_expr.index() < self.body.tys.cores.len() {
                (
                    self.body.tys.cores[value_expr.index()],
                    self.body
                        .tys
                        .envs
                        .get(value_expr.index())
                        .copied()
                        .unwrap_or(semantic_pool::RuntimeEnvId::EMPTY),
                )
            } else {
                (TermId::VOID, semantic_pool::RuntimeEnvId::EMPTY)
            };
        let ret_has_local_env = ret_env != semantic_pool::RuntimeEnvId::EMPTY
            && self
                .pt
                .fcu
                .pool
                .env_flags(ret_env)
                .contains(semantic_pool::RuntimeEnvFlags::HAS_LOCAL);
        let returns_view_carrier =
            type_may_carry_view(self.pt.fcu, ret_ty, &self.view_protocol_traits);
        let returns_local_escape_carrier = returns_view_carrier
            || type_may_contain_closure(self.pt.fcu, ret_ty, 0)
            || ret_has_local_env;
        for dep in deps {
            let Some(node) = state.nodes.get(dep.node.0 as usize) else {
                continue;
            };
            if let ResourceOrigin::Local(l) = node.origin {
                if returns_local_escape_carrier || dep.explicit_handle {
                    if !self.try_mark_reported(
                        diag_code::LOCAL_ADDRESS_ESCAPE,
                        diag_ret_expr,
                        dep.node.0,
                    ) {
                        continue;
                    }
                    let local_desc = self.describe_resource(ResourceOrigin::Local(l));
                    let msg = format!(
                        "cannot return pointer or view referencing {local_desc}: local address escapes function scope"
                    );
                    let mut notes = Vec::new();
                    if let Some(dsp) = self.valid_expr_span(node.decl_expr)
                        && dsp != diag_ret_span
                    {
                        self.push_note_span(
                            &mut notes,
                            dsp,
                            format!(
                                "{local_desc} is declared here and dropped when this function returns"
                            ),
                        );
                    }
                    if let Some(osp) = self.valid_expr_span(dep.origin_expr)
                        && osp != diag_ret_span
                    {
                        self.push_note_span(
                            &mut notes,
                            osp,
                            format!("reference to {local_desc} created here"),
                        );
                    }
                    self.push_help(
                        &mut notes,
                        "help: return an owned value instead of a pointer/view into local stack storage, or store it in a caller-provided buffer"
                            .to_string(),
                    );
                    self.emit_error_with_notes(
                        diag_ret_expr,
                        None,
                        diag_code::LOCAL_ADDRESS_ESCAPE,
                        msg,
                        notes,
                    );
                }
                continue;
            }
            if let ResourceOrigin::Temporary(texpr) = node.origin {
                if returns_local_escape_carrier {
                    if !self.try_mark_reported(
                        diag_code::LOCAL_ADDRESS_ESCAPE,
                        diag_ret_expr,
                        dep.node.0,
                    ) {
                        continue;
                    }
                    let msg =
                        "cannot return pointer or view referencing a temporary value: temporary address escapes function scope"
                            .to_string();
                    let mut notes = Vec::new();
                    if let Some(tsp) = self.valid_expr_span(texpr)
                        && tsp != diag_ret_span
                    {
                        self.push_note_span(
                            &mut notes,
                            tsp,
                            "temporary value created here is dropped before returning".to_string(),
                        );
                    }
                    self.push_help(
                        &mut notes,
                        "help: return the owned value directly rather than taking a reference to a temporary"
                            .to_string(),
                    );
                    self.emit_error_with_notes(
                        diag_ret_expr,
                        None,
                        diag_code::LOCAL_ADDRESS_ESCAPE,
                        msg,
                        notes,
                    );
                }
                continue;
            }
            if !returns_view_carrier && !dep.explicit_handle {
                continue;
            }
            self.check_dep_valid(state, dep, diag_ret_expr);
            let Some(node) = state.nodes.get(dep.node.0 as usize) else {
                continue;
            };
            match node.origin {
                ResourceOrigin::Local(_) | ResourceOrigin::Temporary(_) => {
                    // Already checked and continued above; keep exhaustive without panicking.
                    continue;
                }
                ResourceOrigin::Param(idx) => {
                    if let Some(cap) = self.param_captured.get_mut(idx as usize) {
                        *cap = true;
                    }
                    let edge = ReachabilityEdge {
                        source_kind: ReachSourceKind::Param,
                        strength: dep.strength,
                        param_slot: idx,
                        field_index: dep.field.clone(),
                    };
                    if !self.output.reachability.contains(&edge) {
                        self.output.reachability.push(edge.clone());
                    }
                    self.reach_sites
                        .entry(edge)
                        .or_insert((diag_ret_expr, dep.origin_expr));
                    let entry = (
                        idx,
                        dep.field.clone(),
                        dep.abstract_view,
                        dep.loaded_ptr,
                        diag_ret_expr,
                    );
                    if !self.returned_abstract_views.iter().any(|(s, f, a, lp, _)| {
                        *s == entry.0 && *f == entry.1 && *a == entry.2 && *lp == entry.3
                    }) {
                        self.returned_abstract_views.push(entry);
                    }
                }
                ResourceOrigin::EnvParam(idx) => {
                    let edge = ReachabilityEdge {
                        source_kind: ReachSourceKind::EnvParam,
                        strength: dep.strength,
                        param_slot: idx,
                        field_index: dep.field.clone(),
                    };
                    if !self.output.reachability.contains(&edge) {
                        self.output.reachability.push(edge);
                    }
                }
                ResourceOrigin::GlobalStatic(decl) => {
                    let edge = ReachabilityEdge {
                        source_kind: ReachSourceKind::Global,
                        strength: dep.strength,
                        param_slot: decl.0,
                        field_index: dep.field.clone(),
                    };
                    if !self.output.reachability.contains(&edge) {
                        self.output.reachability.push(edge);
                    }
                }
                ResourceOrigin::Constant => {
                    let edge = ReachabilityEdge {
                        source_kind: ReachSourceKind::Constant,
                        strength: DepStrength::Alive,
                        param_slot: 0,
                        field_index: FootprintEntry::WHOLE_SLOT,
                    };
                    if !self.output.reachability.contains(&edge) {
                        self.output.reachability.push(edge);
                    }
                }
                ResourceOrigin::HeapAlloc(_) | ResourceOrigin::RootRegion(MemoryRootKind::Heap) => {
                    let edge = ReachabilityEdge {
                        source_kind: ReachSourceKind::Heap,
                        strength: dep.strength,
                        param_slot: 0,
                        field_index: dep.field.clone(),
                    };
                    if !self.output.reachability.contains(&edge) {
                        self.output.reachability.push(edge);
                    }
                }
                ResourceOrigin::RootRegion(_) => {}
            }
        }
    }

    // Materialized comptime addresses must retain the same provenance as
    // direct address expressions, including through calls and return summaries.
    fn storage_address(
        &mut self,
        state: &mut TwoGraphState,
        expr: ExprId,
        writable_static: Option<DeclId>,
    ) -> DepSet {
        let nid = if let Some(decl) = writable_static {
            if self.classify_static_read(decl) == StaticReadKind::Volatile {
                self.output.clears_no_sync = true;
                self.output.memory_effect = MemoryEffect::Unknown;
                self.output.purity_tier = PurityTier::P0;
            }
            state.get_or_alloc_static(decl)
        } else {
            state.constant_node
        };
        Self::address_dependency(state, expr, nid)
    }

    fn address_dependency(state: &TwoGraphState, expr: ExprId, nid: ResourceNodeId) -> DepSet {
        let node = &state.nodes[nid.0 as usize];
        let mut out = DepSet::new();
        insert_dep(
            &mut out,
            ViewDep {
                node: nid,
                generation: node.generation,
                interior_generation: None,
                nested: false,
                rebind_generation: None,
                layout_epoch: node.layout_epoch,
                field: FootprintEntry::WHOLE_SLOT,
                strength: DepStrength::Alive,
                origin_expr: expr,
                indirect_deref: false,
                from_connect: false,
                loaded_ptr: false,
                field_aliased: false,
                buffer_depth: 0,
                abstract_view: None,
                explicit_handle: false,
            },
        );
        out
    }

    fn check_constant_access(&mut self, kind: FootprintKind, expr: ExprId) {
        if matches!(
            kind,
            FootprintKind::Write | FootprintKind::Kill | FootprintKind::Move
        ) && self.try_mark_reported(diag_code::LOCAL_REACHABILITY_VIOLATION, expr, u32::MAX)
        {
            self.emit_error_with_notes(
                expr,
                None,
                diag_code::LOCAL_REACHABILITY_VIOLATION,
                "cannot mutate read-only constant storage",
                Vec::new(),
            );
        }
    }

    fn check_immutable_static_access(&mut self, decl: DeclId, kind: FootprintKind, expr: ExprId) {
        if matches!(
            kind,
            FootprintKind::Write | FootprintKind::Kill | FootprintKind::Move
        ) && self.try_mark_reported(diag_code::LOCAL_REACHABILITY_VIOLATION, expr, decl.0)
        {
            let sname = self.decl_short_name(decl);
            let mut notes = Vec::new();
            self.push_help(
                &mut notes,
                format!(
                    "help: declare `static var {sname}` (accessed inside `unsafe`) or wrap shared mutable state in a `Sync` interior-mutable primitive (`Atomic*` / `Mutex`)"
                ),
            );
            self.emit_error_with_notes(
                expr,
                None,
                diag_code::LOCAL_REACHABILITY_VIOLATION,
                format!("cannot mutate immutable `static` `{sname}`"),
                notes,
            );
        }
    }

    fn eval_expr(&mut self, state: &mut TwoGraphState, expr: ExprId) -> DepSet {
        if expr.is_none() || expr.index() >= self.body.node_count() || state.diverged {
            return DepSet::new();
        }
        let out = match self.body.expr_view(expr) {
            // ── Literals & Constants ────────────────────────────────────────
            ExprView::LitStr(_) => self.storage_address(state, expr, None),
            ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) => {
                match self.pt.fcu.pool.view(tr.core) {
                    semantic_pool::TermData::RuntimeGlobal(gid) => {
                        match self.pt.fcu.runtime_origins.origin(gid) {
                            Some(fcu::GlobalRuntimeOrigin::ConstAddr { .. }) => {
                                self.storage_address(state, expr, None)
                            }
                            Some(fcu::GlobalRuntimeOrigin::StaticAddr(decl)) => {
                                self.storage_address(state, expr, Some(decl))
                            }
                            _ => DepSet::new(),
                        }
                    }
                    semantic_pool::TermData::Rigid {
                        decl,
                        sort: fcu::Sort::Runtime,
                    } => self
                        .rigid_env_slot(decl)
                        .and_then(|slot| state.env_param_nodes.get(slot as usize))
                        .map(|&nid| Self::address_dependency(state, expr, nid))
                        .unwrap_or_default(),
                    _ => DepSet::new(),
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
            | ExprView::LitSym(_)
            | ExprView::LitTerm(_)
            | ExprView::LitPendingNum { .. }
            | ExprView::TypeValue(_)
            | ExprView::OptionalAbsent
            | ExprView::VariantUnit { .. }
            | ExprView::AssociatedValue { .. }
            | ExprView::MemoryViewEmpty
            | ExprView::Unknown(_, _) => DepSet::new(),

            // Issue 0180: first-class function values (`fn(...)` pointers) cannot carry
            // `requires separated(...)` preconditions. Direct calls (`Call`/`CallSimple`) extract
            // the callee via `extract_direct_callee_decl` without evaluating the callee expression
            // here; reaching this arm means the function is being used as a first-class value, so
            // reject erasing a function with `requires separated(...)` into an unannotated `fn`
            // pointer (`E7307`).
            ExprView::Function(decl)
            | ExprView::FunctionInstance {
                declaration: decl, ..
            }
            | ExprView::TraitMethod { member: decl, .. } => {
                let mut has_sep =
                    self.provider
                        .resolve_decl_sig(self.pt, decl)
                        .is_some_and(|sig| {
                            !sig.result_guarantees.is_empty()
                                && SignatureGuarantee::decode(
                                    self.pt.fcu.pool.extra_slice(sig.result_guarantees),
                                )
                                .any(|g| matches!(g, SignatureGuarantee::Separated(..)))
                        });
                if !has_sep
                    && decl != self.body.header.decl
                    && let Ok(contract) =
                        self.oracle
                            .resolve_callee(self.pt, self.caller_module, decl)
                {
                    has_sep = !contract.separated_pairs.is_empty();
                }
                if has_sep && self.try_mark_reported(diag_code::SEPARATED_UNPROVEN, expr, decl.0) {
                    let cname = self.decl_short_name(decl);
                    self.emit_error_with_notes(
                        expr,
                        None,
                        diag_code::SEPARATED_UNPROVEN,
                        format!(
                            "cannot use `{cname}` as a first-class function value: `{cname}` has `requires separated(...)` preconditions that function pointer types cannot enforce"
                        ),
                        Vec::new(),
                    );
                }
                DepSet::new()
            }

            ExprView::MemoryViewRoot(root) => {
                let mut deps = DepSet::new();
                let nid = state.root_region_nodes[root as usize];
                insert_dep(
                    &mut deps,
                    ViewDep {
                        node: nid,
                        generation: state.nodes[nid.0 as usize].generation,
                        interior_generation: None,
                        nested: false,
                        rebind_generation: None,
                        layout_epoch: state.nodes[nid.0 as usize].layout_epoch,
                        field: FootprintEntry::WHOLE_SLOT,
                        strength: DepStrength::Alive,
                        origin_expr: expr,
                        indirect_deref: false,
                        from_connect: false,
                        loaded_ptr: false,
                        field_aliased: false,
                        buffer_depth: 0,
                        abstract_view: None,
                        explicit_handle: false,
                    },
                );
                deps
            }

            // ── Locals ──────────────────────────────────────────────────────
            ExprView::Local(local) => {
                self.record_comp_local_node(state, local, expr);
                let deps = state
                    .local_deps
                    .get(local.index())
                    .cloned()
                    .unwrap_or_default();
                if !deps.is_empty() {
                    for d in &deps {
                        if d.explicit_handle {
                            self.check_dep_valid(state, d, expr);
                        }
                    }
                    self.record_comp_deps(&deps);
                }
                deps
            }

            // ── Control flow & blocks ───────────────────────────────────────
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                state.push_scope();
                if matches!(self.body.expr_view(expr), ExprView::CallPrep { .. }) {
                    state.prep_scopes.push(state.scopes.len());
                }
                let saved_temps = std::mem::take(&mut state.stmt_temps);
                for stmt in statements.iter() {
                    self.eval_expr(state, stmt);
                    state.kill_stmt_temps(stmt);
                    if state.diverged {
                        break;
                    }
                }
                let res = if !state.diverged && result.is_some() {
                    self.eval_expr(state, result)
                } else {
                    DepSet::new()
                };
                // Issue #0412: verify `refines { nonescaping_args(itself) }` proof boundaries
                // emitted as empty-statements blocks wrapping a callable value.
                if statements.is_empty()
                    && !state.diverged
                    && result.is_some()
                    && expr.index() < self.body.node_count()
                    && result.index() < self.body.node_count()
                    && matches!(self.body.expr_view(expr), ExprView::Block { .. })
                {
                    let block_ty = self.body.ty(expr).core;
                    let inner_ty = self.body.ty(result).core;
                    let req = semantic_pool::callback_guarantee::NONESCAPING_ARGS;
                    if self.pt.fcu.pool.has_callback_guarantee(block_ty, req)
                        && !self.pt.fcu.pool.has_callback_guarantee(inner_ty, req)
                    {
                        self.verify_nonescaping_args_value(state, result, expr);
                    }
                }
                state.kill_stmt_temps(expr);
                state.stmt_temps = saved_temps;
                self.exit_top_scope_with_dropck(state, expr);
                res
            }

            ExprView::Let { binding, value } => {
                let val_deps = self.eval_expr(state, value);
                if !state.diverged {
                    state.declare_at(
                        binding,
                        expr,
                        self.body.locals[binding.index()]
                            .flags
                            .contains(body_ir::LocalFlags::LEXICAL_STORAGE),
                    );
                    let dst_depth = Self::local_scope_depth(state, binding);
                    let dst_desc = self.describe_resource(ResourceOrigin::Local(binding));
                    self.check_scoped_stack_escape(state, &val_deps, dst_depth, expr, &dst_desc);
                    if let Some(slot) = state.local_deps.get_mut(binding.index()) {
                        *slot = val_deps;
                    }
                    let cb_borrows = self.callable_borrows_of_expr(state, value);
                    if let Some(slot) = state.local_callable_borrows.get_mut(binding.index()) {
                        *slot = cb_borrows;
                    }
                    let cb_invals = self.closure_invalidations_of_expr(state, value);
                    if let Some(slot) = state.local_closure_invalidations.get_mut(binding.index()) {
                        *slot = cb_invals;
                    }
                    let cb_nonescaping = self.is_expr_nonescaping_args(state, value);
                    if let Some(slot) = state.local_nonescaping_args.get_mut(binding.index()) {
                        *slot = cb_nonescaping;
                    }
                    let (cb_spec, cb_outer) = self.extract_call_spec_for_expr(state, value);
                    if cb_spec.is_known
                        || cb_spec.mode == CallMode::Repeatable
                        || cb_spec.nonescaping_args
                        || cb_spec.returns_only
                        || cb_spec.immortal_reach
                    {
                        if let Some(slot) = self.local_call_specs.get_mut(binding.index()) {
                            *slot = Some(cb_spec);
                        }
                        if let Some(slot) =
                            self.local_closure_ret_outer_deps.get_mut(binding.index())
                        {
                            *slot = cb_outer;
                        }
                    }
                }
                DepSet::new()
            }

            ExprView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                let scrutinee_deps = self.eval_expr(state, value);
                let scrutinee_node = self.resolve_expr_local_node(state, value);
                let scrutinee_ty = if value.is_some() && value.index() < self.body.node_count() {
                    self.body.ty(value).core
                } else {
                    TermId::ANY_TYPE
                };
                let scrutinee_is_ptr = type_is_pointer(self.pt.fcu, scrutinee_ty);
                if state.diverged {
                    return DepSet::new();
                }
                // Issue 0125 Part 2: validate any drop scheduled at `let _ = b1;` (including
                // wildcard discard of a local or temporary whose runtime-env allocator was
                // reassigned to a dead inner stack local -> E7302!).
                self.check_scheduled_drops_at_expr(state, expr);
                if matches!(self.body.pat_view(pattern), PatView::Wild)
                    && value.is_some()
                    && value.index() < self.body.node_count()
                {
                    if let ExprView::Local(src_loc) = self.body.expr_view(value) {
                        if !self.scheduled_drops.contains_key(&(expr, src_loc)) {
                            self.check_dropck_for_local(state, src_loc, expr);
                        }
                    } else {
                        self.apply_drop_effects(state, scrutinee_ty, &scrutinee_deps, expr);
                        let val_env = self
                            .body
                            .tys
                            .envs
                            .get(value.index())
                            .copied()
                            .unwrap_or(semantic_pool::RuntimeEnvId::EMPTY);
                        if val_env != semantic_pool::RuntimeEnvId::EMPTY
                            && self
                                .pt
                                .fcu
                                .pool
                                .env_flags(val_env)
                                .contains(semantic_pool::RuntimeEnvFlags::HAS_LOCAL)
                        {
                            let mut env_deps = DepSet::new();
                            self.collect_runtime_env_deps(state, val_env, expr, &mut env_deps);
                            for dep in &env_deps {
                                self.check_dep_valid(state, dep, expr);
                            }
                        }
                    }
                }
                let mut otherwise_state = state.clone();
                self.bind_pattern_deps(
                    state,
                    pattern,
                    &scrutinee_deps,
                    scrutinee_node.as_ref(),
                    scrutinee_is_ptr,
                    false,
                    scrutinee_ty,
                    expr,
                );
                let cb_borrows = self.callable_borrows_of_expr(state, value);
                if !cb_borrows.is_empty() {
                    let mut p = pattern;
                    for _ in 0..4 {
                        if p.is_none() || p.index() >= self.body.patterns.len() {
                            break;
                        }
                        match self.body.pat_view(p) {
                            PatView::Binding { local, .. } => {
                                if let Some(slot) =
                                    state.local_callable_borrows.get_mut(local.index())
                                {
                                    *slot = cb_borrows;
                                }
                                break;
                            }
                            PatView::OptionalPresent(inner)
                            | PatView::ErrorResult { inner, .. }
                            | PatView::Guard { pattern: inner, .. } => p = inner,
                            _ => break,
                        }
                    }
                }
                let cb_invals = self.closure_invalidations_of_expr(state, value);
                if cb_invals.is_some() {
                    let mut p = pattern;
                    for _ in 0..4 {
                        if p.is_none() || p.index() >= self.body.patterns.len() {
                            break;
                        }
                        match self.body.pat_view(p) {
                            PatView::Binding { local, .. } => {
                                if let Some(slot) =
                                    state.local_closure_invalidations.get_mut(local.index())
                                {
                                    *slot = cb_invals;
                                }
                                break;
                            }
                            PatView::OptionalPresent(inner)
                            | PatView::ErrorResult { inner, .. }
                            | PatView::Guard { pattern: inner, .. } => p = inner,
                            _ => break,
                        }
                    }
                }
                let has_pat_expr = pattern_has_embedded_expr(self.body, pattern);
                if guard.is_some() {
                    let scrutinee_local = if !scrutinee_is_ptr {
                        match self.body.expr_view(value) {
                            ExprView::Local(loc) => Some(loc),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let saved_guard = self.guard_protected_nodes.len();
                    self.push_guard_protected_for_pattern(
                        state,
                        pattern,
                        scrutinee_local,
                        scrutinee_ty,
                    );
                    self.eval_expr(state, guard);
                    self.guard_protected_nodes.truncate(saved_guard);
                }
                if otherwise.is_some() {
                    if (guard.is_some() || has_pat_expr) && !state.diverged {
                        otherwise_state.join_from(state);
                    }
                    self.eval_expr(&mut otherwise_state, otherwise);
                    if !otherwise_state.diverged {
                        state.join_from(&otherwise_state);
                    }
                }
                DepSet::new()
            }

            ExprView::AssignLocal { root, value } => {
                let val_deps = self.eval_expr(state, value);
                self.record_comp_local_node(state, root, expr);
                if !state.diverged {
                    state.clear_path_fact(root);
                    // Whole-enum overwrite invalidates all prior `LayoutStable` payload views AND
                    // drops the old variant payload (killing nested owned heap buffers like `E.S(String)`).
                    // Overwriting any non-Copy / Drop-owning local similarly drops its old heap buffer.
                    if let Some(&nid) = state.local_nodes.get(root.index()) {
                        self.check_guard_protected_write(nid, expr);
                        // Issue 0087: reject unsynchronized writes to captured outer `var`
                        // inside an `async effect` handler arm (`async-algebraic-effect.md:45`).
                        if self.unsafe_depth == 0
                            && let Some((outer_limit, depth, op_decl)) =
                                self.async_arm_outer_write_limit
                            && Self::is_outer_resource(state, nid, outer_limit, depth)
                            && self.try_mark_reported(
                                diag_code::MUTABLE_BORROW_CONFLICT,
                                expr,
                                nid.0,
                            )
                        {
                            let op_name = self.decl_short_name(op_decl);
                            let dst_desc = self.describe_resource(ResourceOrigin::Local(root));
                            self.emit_error_with_notes(
                                expr,
                                None,
                                diag_code::MUTABLE_BORROW_CONFLICT,
                                format!(
                                    "cannot mutate captured outer {dst_desc} inside async effect `{op_name}` handler arm without synchronization: concurrent subtasks may race on writes"
                                ),
                                Vec::new(),
                            );
                        }
                        state.invalidate_layout(nid, expr);
                        if state.nodes[nid.0 as usize].is_enum {
                            state.bump_interior_generation(nid, expr);
                            state.bump_rebind_generation(nid, expr);
                        } else {
                            let loc_ty = self
                                .body
                                .locals
                                .get(root.index())
                                .map_or(TermId::VOID, |m| m.ty.core);
                            if type_may_own_drop_resource(self.pt.fcu, loc_ty, 0) {
                                state.bump_interior_generation(nid, expr);
                                state.bump_rebind_generation(nid, expr);
                            }
                        }
                    }
                    // Issue 0043 Defect C: overwriting a live `Continuation` (e.g. `saved = null`)
                    // abandons the old continuation and runs its suspended-frame cleanup, so its
                    // captured reachability dependencies must still be valid at the overwrite point.
                    let loc_ty = self
                        .body
                        .locals
                        .get(root.index())
                        .map_or(TermId::VOID, |m| m.ty.core);
                    if type_contains_continuation(self.pt.fcu, loc_ty, 0)
                        && let Some(old_deps) = state.local_deps.get(root.index()).cloned()
                    {
                        let own_node = state.local_nodes.get(root.index()).copied();
                        for dep in &old_deps {
                            if Some(dep.node) != own_node {
                                self.check_dep_valid(state, dep, expr);
                            }
                        }
                    }
                    let dst_depth = Self::local_scope_depth(state, root);
                    let dst_desc = self.describe_resource(ResourceOrigin::Local(root));
                    self.check_scoped_stack_escape(state, &val_deps, dst_depth, expr, &dst_desc);
                    self.check_scheduled_drops_at_expr(state, expr);
                    if let Some(slot) = state.local_deps.get_mut(root.index()) {
                        *slot = val_deps;
                    }
                    let cb_borrows = self.callable_borrows_of_expr(state, value);
                    if let Some(slot) = state.local_callable_borrows.get_mut(root.index()) {
                        *slot = cb_borrows;
                    }
                    let cb_invals = self.closure_invalidations_of_expr(state, value);
                    if let Some(slot) = state.local_closure_invalidations.get_mut(root.index()) {
                        *slot = cb_invals;
                    }
                    let cb_nonescaping = self.is_expr_nonescaping_args(state, value);
                    if let Some(slot) = state.local_nonescaping_args.get_mut(root.index()) {
                        *slot = cb_nonescaping;
                    }
                    let (cb_spec, cb_outer) = self.extract_call_spec_for_expr(state, value);
                    if let Some(slot) = self.local_call_specs.get_mut(root.index()) {
                        *slot = if cb_spec.is_known
                            || cb_spec.mode == CallMode::Repeatable
                            || cb_spec.nonescaping_args
                            || cb_spec.returns_only
                            || cb_spec.immortal_reach
                        {
                            Some(cb_spec)
                        } else {
                            None
                        };
                    }
                    if let Some(slot) = self.local_closure_ret_outer_deps.get_mut(root.index()) {
                        *slot = cb_outer;
                    }
                }
                DepSet::new()
            }

            ExprView::AssignPlace { place, value } => {
                let val_deps = self.eval_expr(state, value);
                self.record_comp_local_node(state, place.root, expr);
                if !state.diverged {
                    self.check_scheduled_drops_at_expr(state, expr);
                    self.check_no_borrowing_callable_escape(
                        state,
                        value,
                        "a struct or container field",
                    );
                    let val_ty = if value.is_some() && value.index() < self.body.node_count() {
                        self.body.ty(value).core
                    } else {
                        TermId::VOID
                    };
                    if let Some(&nid) = state.local_nodes.get(place.root.index()) {
                        self.check_guard_protected_write(nid, expr);
                        let path: SmallVec<[u32; 4]> = place.fields().map(|f| f.index).collect();
                        state.invalidate_layout_at(nid, &Projection::fields(&path), expr);
                        if state.nodes[nid.0 as usize].is_enum || type_is_enum(self.pt.fcu, val_ty)
                        {
                            state.bump_interior_generation(nid, expr);
                            state.bump_rebind_generation(nid, expr);
                        } else if type_may_own_drop_resource(self.pt.fcu, val_ty, 0) {
                            state.bump_interior_generation(nid, expr);
                            state.bump_rebind_generation(nid, expr);
                        }
                    }
                    let dst_depth = Self::local_scope_depth(state, place.root);
                    let dst_desc = self.describe_resource(ResourceOrigin::Local(place.root));
                    self.check_scoped_stack_escape(state, &val_deps, dst_depth, expr, &dst_desc);
                    if let Some(slot) = state.local_deps.get_mut(place.root.index()) {
                        union_deps(slot, &val_deps);
                    }
                    let cb_borrows = self.callable_borrows_of_expr(state, value);
                    if let Some(slot) = state.local_callable_borrows.get_mut(place.root.index()) {
                        for pi in cb_borrows {
                            if !slot.contains(&pi) {
                                slot.push(pi);
                            }
                        }
                    }
                    let cb_invals = self.closure_invalidations_of_expr(state, value);
                    if let Some(slot) =
                        state.local_closure_invalidations.get_mut(place.root.index())
                    {
                        match (slot, cb_invals) {
                            (Some(dst), Some(src)) => {
                                for entry in src {
                                    if !dst.contains(&entry) {
                                        dst.push(entry);
                                    }
                                }
                            }
                            (slot, None) => *slot = None,
                            (None, Some(_)) => {}
                        }
                    }
                }
                DepSet::new()
            }

            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.eval_expr(state, condition);
                if state.diverged {
                    return DepSet::new();
                }
                let mut then_state = state.clone();
                let mut else_state = state.clone();
                if let Some((cond_local, cond_val)) = self.branch_fact(state, condition) {
                    then_state.set_path_fact(cond_local, cond_val);
                    else_state.set_path_fact(cond_local, !cond_val);
                }
                let pre_comp_susp: SmallVec<[bool; 4]> =
                    self.effect_comp_dep_sets.iter().map(|(_, s)| *s).collect();
                let then_deps = self.eval_expr(&mut then_state, then_branch);
                let then_comp_susp: SmallVec<[bool; 4]> =
                    self.effect_comp_dep_sets.iter().map(|(_, s)| *s).collect();
                for ((_, s), &p) in self
                    .effect_comp_dep_sets
                    .iter_mut()
                    .zip(pre_comp_susp.iter())
                {
                    *s = p;
                }
                let else_deps = if else_branch.is_some() {
                    self.eval_expr(&mut else_state, else_branch)
                } else {
                    DepSet::new()
                };
                for ((_, s), &t) in self
                    .effect_comp_dep_sets
                    .iter_mut()
                    .zip(then_comp_susp.iter())
                {
                    *s |= t;
                }
                match (then_state.diverged, else_state.diverged) {
                    (true, true) => {
                        state.diverged = true;
                        DepSet::new()
                    }
                    (true, false) => {
                        *state = else_state;
                        else_deps
                    }
                    (false, true) => {
                        *state = then_state;
                        then_deps
                    }
                    (false, false) => {
                        let then_valid_flags = snapshot_dep_validity(&then_state, &then_deps);
                        let else_valid_flags = snapshot_dep_validity(&else_state, &else_deps);
                        *state = then_state;
                        state.join_from(&else_state);
                        let mut out = reanchor_valid_deps(state, then_deps, &then_valid_flags);
                        let else_reanchored =
                            reanchor_valid_deps(state, else_deps, &else_valid_flags);
                        union_deps(&mut out, &else_reanchored);
                        out
                    }
                }
            }

            ExprView::Match {
                value, arms_raw, ..
            } => {
                let scrutinee_deps = self.eval_expr(state, value);
                let scrutinee_node = self.resolve_expr_local_node(state, value);
                let scrutinee_ty = if value.is_some() && value.index() < self.body.node_count() {
                    self.body.ty(value).core
                } else {
                    TermId::ANY_TYPE
                };
                let scrutinee_is_ptr = type_is_pointer(self.pt.fcu, scrutinee_ty);
                if scrutinee_is_ptr {
                    for dep in &scrutinee_deps {
                        self.check_dep_valid(state, dep, expr);
                        self.record_access_for_dep(state, dep, FootprintKind::Read, expr);
                    }
                }
                if state.diverged {
                    return DepSet::new();
                }
                let arms: Vec<_> = ExprView::match_arms(arms_raw).collect();
                let mut fallthrough_state = state.clone();
                let mut merged_state: Option<TwoGraphState> = None;
                let mut arm_results: SmallVec<[(DepSet, SmallVec<[(bool, bool, bool); 4]>); 4]> =
                    SmallVec::new();

                let scrutinee_local = if !scrutinee_is_ptr {
                    match self.body.expr_view(value) {
                        ExprView::Local(loc) => Some(loc),
                        _ => None,
                    }
                } else {
                    None
                };
                let pre_match_susp: SmallVec<[bool; 4]> =
                    self.effect_comp_dep_sets.iter().map(|(_, s)| *s).collect();
                let mut any_arm_susp = pre_match_susp.clone();
                for arm in arms {
                    if fallthrough_state.diverged {
                        break;
                    }
                    for ((_, s), &p) in self
                        .effect_comp_dep_sets
                        .iter_mut()
                        .zip(pre_match_susp.iter())
                    {
                        *s = p;
                    }
                    let has_pat_expr = pattern_has_embedded_expr(self.body, arm.pattern);
                    let pat_irrefutable =
                        !has_pat_expr && pattern_is_irrefutable(self.body, arm.pattern);
                    let mut arm_state = fallthrough_state.clone();
                    arm_state.push_scope();
                    self.bind_pattern_deps(
                        &mut arm_state,
                        arm.pattern,
                        &scrutinee_deps,
                        scrutinee_node.as_ref(),
                        scrutinee_is_ptr,
                        false,
                        scrutinee_ty,
                        expr,
                    );
                    if arm.guard.is_some() {
                        let saved_guard = self.guard_protected_nodes.len();
                        self.push_guard_protected_for_pattern(
                            &arm_state,
                            arm.pattern,
                            scrutinee_local,
                            scrutinee_ty,
                        );
                        self.eval_expr(&mut arm_state, arm.guard);
                        self.guard_protected_nodes.truncate(saved_guard);
                    }
                    if arm.guard.is_some() || has_pat_expr {
                        // Issue 0076: if `arm.guard` (or an embedded pattern guard/then) fails,
                        // every kill, reallocation, layout invalidation, and mutation it executed
                        // has ALREADY occurred before arm `i + 1` is tested; propagate
                        // `guard_false_state` into `fallthrough_state`!
                        if !arm_state.diverged {
                            let mut guard_false_state = arm_state.clone();
                            let guard_exit = if arm.guard.is_some() { arm.guard } else { expr };
                            self.exit_top_scope_with_dropck(&mut guard_false_state, guard_exit);
                            if pat_irrefutable {
                                fallthrough_state = guard_false_state;
                            } else {
                                fallthrough_state.join_from(&guard_false_state);
                            }
                        } else if pat_irrefutable {
                            fallthrough_state.diverged = true;
                        }
                    }
                    // On a by-value match arm that either matches a fieldless variant (e.g.
                    // `.done`, `null`) or moves every payload field into bindings (e.g.
                    // `.waiting(k)`), once any guard succeeds the scrutinee local no longer holds
                    // any live payload to drop at scope exit (its moved payload's provenance now
                    // lives in the arm bindings). Wildcard/observe arms keep `local_deps[scrut_loc]`
                    // intact so dropck still checks any unmoved payload dropped at scope exit.
                    if !arm_state.diverged
                        && let Some(scrut_loc) = scrutinee_local
                        && pattern_consumes_or_is_unit(self.body, arm.pattern)
                        && let Some(slot) = arm_state.local_deps.get_mut(scrut_loc.index())
                    {
                        slot.clear();
                    }
                    let arm_deps = self.eval_expr(&mut arm_state, arm.body);
                    for (acc, &(_, s)) in any_arm_susp
                        .iter_mut()
                        .zip(self.effect_comp_dep_sets.iter())
                    {
                        *acc |= s;
                    }
                    self.exit_top_scope_with_dropck(&mut arm_state, arm.body);
                    if !arm_state.diverged {
                        let valid_flags = snapshot_dep_validity(&arm_state, &arm_deps);
                        arm_results.push((arm_deps, valid_flags));
                        if let Some(ref mut acc) = merged_state {
                            acc.join_from(&arm_state);
                        } else {
                            merged_state = Some(arm_state);
                        }
                    }
                }

                for ((_, s), &acc) in self
                    .effect_comp_dep_sets
                    .iter_mut()
                    .zip(any_arm_susp.iter())
                {
                    *s = acc;
                }
                let mut merged_deps = DepSet::new();
                if let Some(s) = merged_state {
                    *state = s;
                    for (arm_deps, valid_flags) in arm_results {
                        let reanchored = reanchor_valid_deps(state, arm_deps, &valid_flags);
                        union_deps(&mut merged_deps, &reanchored);
                    }
                } else {
                    state.diverged = true;
                }
                merged_deps
            }

            ExprView::Loop { identity, body } => {
                // Bounded monotone fixed-point iteration over the loop body (`VerifyOptions::max_loop_rounds`)
                // tracking `break` and `continue` states through `loop_stack` so kills and enum
                // layout invalidations before `break`/`continue` propagate soundly (Issue 0265).
                let max_rounds = self.provider.options().max_loop_rounds.max(2);
                let entry_local_deps = state.local_deps.clone();
                let entry_scope_depth = state.scopes.len();
                let prev_suppress = self.suppress_loop_diags;
                let saved_reported = self.reported_diags.clone();
                let saved_reported_spans = self.reported_diag_spans.clone();
                self.suppress_loop_diags = true;

                let mut loop_state = state.clone();
                let mut converged = false;
                for _ in 0..max_rounds {
                    let prev_fp = LoopFixpointSnapshot::capture(&loop_state);
                    let mut iter_state = loop_state.clone();
                    self.loop_stack.push(MemLoopFrame {
                        identity,
                        entry_scope_depth,
                        break_states: Vec::new(),
                        continue_states: Vec::new(),
                    });
                    iter_state.push_scope();
                    self.eval_expr(&mut iter_state, body);
                    if !iter_state.diverged {
                        self.exit_top_scope_with_dropck(&mut iter_state, body);
                    }
                    let frame = self.loop_stack.pop();
                    if let Some(f) = frame {
                        for cs in &f.continue_states {
                            loop_state.join_from(cs);
                        }
                    }
                    if !iter_state.diverged {
                        loop_state.join_from(&iter_state);
                    }
                    let next_fp = LoopFixpointSnapshot::capture(&loop_state);
                    if next_fp == prev_fp {
                        converged = true;
                        break;
                    }
                }

                if !converged {
                    // Conservative widening fallback when loop provenance fails to stabilize within
                    // `max_loop_rounds`: over-approximate transitive rotation across all modified locals
                    // and conservatively drop purity/memory-effect guarantees.
                    let mut modified_locals = Vec::new();
                    let mut widened_deps = DepSet::new();
                    for (idx, deps) in loop_state.local_deps.iter().enumerate() {
                        if entry_local_deps.get(idx) != Some(deps) {
                            modified_locals.push(idx);
                            union_deps(&mut widened_deps, deps);
                        }
                    }
                    for idx in modified_locals {
                        if let Some(slot) = loop_state.local_deps.get_mut(idx) {
                            union_deps(slot, &widened_deps);
                        }
                    }
                    self.output.memory_effect = MemoryEffect::Unknown;
                    self.output.purity_tier =
                        join_purity_tier(self.output.purity_tier, PurityTier::P1);
                }

                self.suppress_loop_diags = prev_suppress;
                self.reported_diags = saved_reported;
                self.reported_diag_spans = saved_reported_spans;

                // Single final diagnostic pass over the stabilized (or conservatively widened) loop state.
                let mut final_iter = loop_state.clone();
                self.loop_stack.push(MemLoopFrame {
                    identity,
                    entry_scope_depth,
                    break_states: Vec::new(),
                    continue_states: Vec::new(),
                });
                final_iter.push_scope();
                self.eval_expr(&mut final_iter, body);
                if !final_iter.diverged {
                    self.exit_top_scope_with_dropck(&mut final_iter, body);
                }
                let final_frame = self.loop_stack.pop();

                if let Some(f) = final_frame
                    && !f.break_states.is_empty()
                {
                    let mut post_state = f.break_states[0].clone();
                    for bs in &f.break_states[1..] {
                        post_state.join_from(bs);
                    }
                    post_state.diverged = false;
                    *state = post_state;
                } else {
                    if !final_iter.diverged {
                        loop_state.join_from(&final_iter);
                    }
                    state.join_from(&loop_state);
                }
                DepSet::new()
            }

            ExprView::Break(label) => {
                self.check_scheduled_drops_at_expr(state, expr);
                let target_idx = self
                    .loop_stack
                    .iter()
                    .rposition(|f| f.identity == label)
                    .or_else(|| self.loop_stack.len().checked_sub(1));
                if let Some(idx) = target_idx {
                    let target_depth = self.loop_stack[idx].entry_scope_depth;
                    let mut exit_state = state.clone();
                    exit_state.diverged = false;
                    while exit_state.scopes.len() > target_depth {
                        self.exit_top_scope_with_dropck(&mut exit_state, expr);
                    }
                    self.loop_stack[idx].break_states.push(exit_state);
                }
                state.diverged = true;
                DepSet::new()
            }

            ExprView::Continue(label) => {
                self.check_scheduled_drops_at_expr(state, expr);
                let target_idx = self
                    .loop_stack
                    .iter()
                    .rposition(|f| f.identity == label)
                    .or_else(|| self.loop_stack.len().checked_sub(1));
                if let Some(idx) = target_idx {
                    let target_depth = self.loop_stack[idx].entry_scope_depth;
                    let mut cont_state = state.clone();
                    cont_state.diverged = false;
                    while cont_state.scopes.len() > target_depth {
                        self.exit_top_scope_with_dropck(&mut cont_state, expr);
                    }
                    self.loop_stack[idx].continue_states.push(cont_state);
                }
                state.diverged = true;
                DepSet::new()
            }

            ExprView::Return(val) => {
                let ret_deps = self.eval_expr(state, val);
                if !state.diverged {
                    self.check_scheduled_drops_at_expr(state, expr);
                    if let Some(sink) = self.closure_return_sink.as_mut() {
                        union_deps(sink, &ret_deps);
                    } else {
                        let ret_expr = if val.is_some() { val } else { expr };
                        self.verify_return_deps(state, &ret_deps, ret_expr);
                    }
                }
                state.diverged = true;
                DepSet::new()
            }

            ExprView::Discard(inner) => {
                let discarded = self.eval_expr(state, inner);
                self.check_scheduled_drops_at_expr(state, expr);
                if inner.is_some()
                    && inner.index() < self.body.node_count()
                    && let ExprView::Local(src_loc) = self.body.expr_view(inner)
                {
                    if !self.scheduled_drops.contains_key(&(expr, src_loc)) {
                        self.check_dropck_for_local(state, src_loc, expr);
                    }
                } else if inner.is_some() {
                    self.apply_drop_effects(state, self.body.ty(inner).core, &discarded, expr);
                }
                DepSet::new()
            }

            ExprView::UnsafeScope(inner) => {
                self.unsafe_depth += 1;
                let deps = self.eval_expr(state, inner);
                self.unsafe_depth -= 1;
                deps
            }

            // ── Runtime Pointers (Two-Graph Core Operations) ────────────────
            ExprView::AddressOf(target) => {
                // DR-0015 Option A: forbid safely taking a non-volatile `*T` pointer to a
                // `^attrs.mem.volatile` field outside direct `ReadPtr`/`WritePtr`/`BitWritePtr`.
                if self.unsafe_depth == 0
                    && !self.direct_ptr_access_exprs.contains(&expr)
                    && let ExprView::Field {
                        value: base,
                        declaration,
                        index,
                    } = self.body.expr_view(target)
                {
                    self.check_safe_volatile_field_ptr_escape(base, declaration, index, expr);
                }
                // Distinguish taking address of a local slot (`Local(l)` / `Field(Local(l), f)`)
                // vs taking address of a variant payload bound via `LayoutStable` vs rvalue temp.
                if let Some((local, path)) = self.resolve_root_local(target) {
                    // Check if `local` itself carries a `LayoutStable` enum payload binding or
                    // an already-invalidated borrowed view. Only check `interior_generation` here
                    // when `slot_layout` will shadow `own_node` (enum variant bindings like
                    // `OccupiedEntry`, Issue 0079); for normal locals (`old_slice.len()`),
                    // `eval_call` validates `local_deps[local]` once at `call_expr` without
                    // emitting a duplicate E7302 on the receiver subexpression!
                    let has_slot_layout = state
                        .local_slot_layout_deps
                        .get(local.index())
                        .is_some_and(|s| !s.is_empty());
                    if let Some(existing) = state.local_deps.get(local.index()).cloned() {
                        let own_node = state.local_nodes[local.index()];
                        for d in &existing {
                            if d.node != own_node {
                                if let Some(n) = state.nodes.get(d.node.0 as usize) {
                                    let gen_stale = d.generation != n.generation;
                                    let int_stale =
                                        has_slot_layout && n.interior_invalidation(d).is_some();
                                    if d.explicit_handle || (n.reallocated && (gen_stale || int_stale))
                                    {
                                        self.check_dep_valid(state, d, expr);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(slot_layout) =
                        state.local_slot_layout_deps.get(local.index()).cloned()
                        && !slot_layout.is_empty()
                    {
                        self.record_comp_deps(&slot_layout);
                        return slot_layout;
                    }
                    let nid = state.local_nodes[local.index()];
                    let node = &state.nodes[nid.0 as usize];
                    let mut out = DepSet::new();
                    insert_dep(
                        &mut out,
                        ViewDep {
                            node: nid,
                            generation: node.generation,
                            interior_generation: None,
                            nested: false,
                            rebind_generation: None,
                            layout_epoch: node.layout_epoch,
                            field: path,
                            strength: DepStrength::Alive,
                            origin_expr: expr,
                            indirect_deref: false,
                            from_connect: false,
                            loaded_ptr: false,
                            field_aliased: false,
                            buffer_depth: 0,
                            abstract_view: None,
                            explicit_handle: false,
                        },
                    );
                    self.record_comp_deps(&out);
                    out
                } else {
                    let inner_deps = self.eval_expr(state, target);
                    if is_rvalue_temp_target(self.body, target) {
                        // Issue 0117: taking the address of an rvalue temporary (e.g.
                        // `(if cond { sl } else { sl })[0usize]`, `ms.as(Slice<i32>)[0usize]`,
                        // `(if cond { occ } else { occ }).get()`) must NOT drop the view
                        // provenance carried inside `target`! Validate `inner_deps` and
                        // preserve them alongside the statement-scoped temporary slot `tid`.
                        for d in &inner_deps {
                            self.check_dep_valid(state, d, expr);
                        }
                        let tid = state.alloc_temp_node(expr);
                        let mut out = DepSet::new();
                        insert_dep(
                            &mut out,
                            ViewDep {
                                node: tid,
                                generation: 0,
                                interior_generation: None,
                                nested: false,
                                rebind_generation: None,
                                layout_epoch: 0,
                                field: FootprintEntry::WHOLE_SLOT,
                                strength: DepStrength::Alive,
                                origin_expr: expr,
                                indirect_deref: false,
                                from_connect: false,
                                loaded_ptr: false,
                                field_aliased: false,
                                buffer_depth: 0,
                                abstract_view: None,
                                explicit_handle: false,
                            },
                        );
                        union_deps(&mut out, &inner_deps);
                        self.record_comp_deps(&out);
                        out
                    } else {
                        inner_deps
                    }
                }
            }

            ExprView::ConstAddress { value, .. } => {
                self.eval_expr(state, value);
                self.storage_address(state, expr, None)
            }

            ExprView::StaticAddress(decl) => self.storage_address(state, expr, Some(decl)),

            ExprView::ReadPtr(pointer) => {
                let ptr_deps = self.eval_expr(state, pointer);
                if ptr_deps.is_empty() {
                    // Pointer provenance is unknown (e.g., extracted from a by-value aggregate
                    // or reconstructed from an address): conservatively record `ReadOnly` so
                    // LLVM never attributes `memory(none)` and DSEs caller writes.
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                    self.output.purity_tier =
                        join_purity_tier(self.output.purity_tier, PurityTier::P3);
                    if self.impure_call_site.is_none() {
                        self.impure_call_site = Some((expr, None));
                    }
                } else {
                    for dep in &ptr_deps {
                        self.check_dep_valid(state, dep, expr);
                        self.record_access_for_dep(state, dep, FootprintKind::Read, expr);
                        if self.unsafe_depth == 0
                            && let Some(node) = state.nodes.get(dep.node.0 as usize)
                            && let ResourceOrigin::GlobalStatic(decl) = node.origin
                            && !state.initialized_statics.contains(&decl)
                            && let Some(st) = self.pt.fcu.decls.statics.get(decl.0)
                            && st.init == TermId::ANY_TYPE
                            && !self
                                .provider
                                .resolve_meta(self.pt.fcu, decl)
                                .is_some_and(|m| m.flags.contains(DeclFlags::C_ABI))
                        {
                            let sname = self.decl_short_name(decl);
                            let mut notes = Vec::new();
                            self.push_help(
                                &mut notes,
                                format!(
                                    "help: initialize `{sname}` before reading it, or perform the read inside `unsafe {{ ... }}`"
                                ),
                            );
                            self.emit_error_with_notes(
                                expr,
                                None,
                                diag_code::USE_BEFORE_INIT,
                                format!(
                                    "cannot read uninitialized `static` `{sname}` in safe code"
                                ),
                                notes,
                            );
                        }
                    }
                }
                // Reading a scalar value detaches provenance; reading a pointer/view/closure-
                // carrying value unwraps one hop through `state.local_deps[loc]` (Issue 0050)
                // AND marks all loaded deps `indirect_deref = true` because any subsequent
                // dereference accesses memory outside LLVM's direct `argmem` parameter region
                // (Issue 0032).
                let res_ty = self.body.ty(expr).core;
                if type_may_carry_view(self.pt.fcu, res_ty, &self.view_protocol_traits)
                    || type_may_contain_closure(self.pt.fcu, res_ty, 0)
                {
                    let mut loaded_deps = DepSet::new();
                    for dep in &ptr_deps {
                        let local_origin =
                            state
                                .nodes
                                .get(dep.node.0 as usize)
                                .and_then(|n| match n.origin {
                                    ResourceOrigin::Local(loc) => Some(loc),
                                    _ => None,
                                });
                        if let Some(loc) = local_origin {
                            if let Some(slot_deps) = state
                                .local_deps
                                .get(loc.index())
                                .filter(|sd| !sd.is_empty())
                            {
                                for inner in slot_deps {
                                    let mut propagated = inner.clone();
                                    let inner_is_local =
                                        state.nodes.get(inner.node.0 as usize).is_some_and(|n| {
                                            matches!(
                                                n.origin,
                                                ResourceOrigin::Local(_)
                                                    | ResourceOrigin::Temporary(_)
                                            )
                                        });
                                    if dep.indirect_deref
                                        || !inner_is_local
                                        || self.active_closure_param_nodes.contains(&dep.node)
                                    {
                                        propagated.indirect_deref = true;
                                    }
                                    insert_dep(&mut loaded_deps, propagated);
                                }
                            }
                            // Otherwise `loc` holds no stored view provenance (for a view-carrying
                            // parameter, `local_deps[loc]` already contains `Param(loc)`). Reading
                            // through a pointer derived from `loc` (e.g. `loc.ref.*` or
                            // `field_ptr(loc.ref, key).*`) cannot fabricate a pointer to `loc`'s
                            // own stack slot unless `loc` already holds one.
                        } else {
                            let mut propagated = dep.clone();
                            propagated.indirect_deref = true;
                            propagated.loaded_ptr = true;
                            propagated.field_aliased = true;
                            insert_dep(&mut loaded_deps, propagated);
                        }
                    }
                    loaded_deps
                } else if ty_is_concrete_nominal(self.pt.fcu, res_ty) {
                    let mut loaded_deps = DepSet::new();
                    for dep in &ptr_deps {
                        let local_origin =
                            state
                                .nodes
                                .get(dep.node.0 as usize)
                                .and_then(|n| match n.origin {
                                    ResourceOrigin::Local(loc) => Some(loc),
                                    _ => None,
                                });
                        if let Some(loc) = local_origin {
                            if let Some(slot_deps) = state.local_deps.get(loc.index()) {
                                for inner in slot_deps.iter().filter(|d| d.explicit_handle) {
                                    insert_dep(&mut loaded_deps, inner.clone());
                                }
                            }
                        } else if dep.explicit_handle {
                            insert_dep(&mut loaded_deps, dep.clone());
                        }
                    }
                    loaded_deps
                } else {
                    DepSet::new()
                }
            }

            ExprView::WritePtr { pointer, value } => {
                let ptr_deps = self.eval_expr(state, pointer);
                let val_deps = self.eval_expr(state, value);
                self.check_no_borrowing_callable_escape(state, value, "pointer storage");
                if let Some(escaped) = self.closure_escaped_arg.as_mut()
                    && val_deps
                        .iter()
                        .any(|d| self.active_closure_param_nodes.contains(&d.node))
                {
                    *escaped = true;
                }
                if ptr_deps.is_empty() {
                    self.output.memory_effect = MemoryEffect::Unknown;
                    self.output.purity_tier = PurityTier::P0;
                    if self.impure_call_site.is_none() {
                        self.impure_call_site = Some((expr, None));
                    }
                }
                let val_ty = if value.is_some() && value.index() < self.body.node_count() {
                    self.body.ty(value).core
                } else {
                    TermId::VOID
                };
                let ptr_pointee_ty =
                    if pointer.is_some() && pointer.index() < self.body.node_count() {
                        match self.pt.fcu.pool.view(self.body.ty(pointer).core) {
                            semantic_pool::TermData::Pointer(inner) => inner,
                            _ => val_ty,
                        }
                    } else {
                        val_ty
                    };
                let write_owns_drop = (!crate::affine_cleanup::is_copy_with_proven_rigids(
                    self.pt,
                    val_ty,
                    self.provider,
                    &self.proven_copy_rigids,
                    0,
                ) && (self.provider.needs_drop_type(self.pt, val_ty)
                    || type_may_own_drop_resource(self.pt.fcu, val_ty, 0)))
                    || (!crate::affine_cleanup::is_copy_with_proven_rigids(
                        self.pt,
                        ptr_pointee_ty,
                        self.provider,
                        &self.proven_copy_rigids,
                        0,
                    ) && (self.provider.needs_drop_type(self.pt, ptr_pointee_ty)
                        || type_may_own_drop_resource(self.pt.fcu, ptr_pointee_ty, 0)));
                let write_span = self.expr_span(expr);
                // A pointer into an owned element buffer also carries the
                // views of existing elements. Preserve them for validity
                // checks, but distinguish them from possible store targets.
                let mut element_owners = SmallVec::<[ResourceNodeId; 4]>::new();
                if ptr_deps.len() > 1 && !val_deps.is_empty() {
                    for dest in &ptr_deps {
                        if let ResourceOrigin::Local(loc) = state.nodes[dest.node.0 as usize].origin
                            && let Some(meta) = self.body.locals.get(loc.index())
                            && has_owned_storage(self.pt.fcu, meta.ty.core, 0)
                            && container_owns_buffer_of_elem(
                                self.pt.fcu,
                                meta.ty.core,
                                ptr_pointee_ty,
                                &[],
                                0,
                            )
                        {
                            for carried in &state.local_deps[loc.index()] {
                                if !element_owners.contains(&carried.node) {
                                    element_owners.push(carried.node);
                                }
                            }
                        }
                    }
                }
                for dep in &ptr_deps {
                    self.check_dep_valid(state, dep, expr);
                    // Safe overwrite lowers to DropCallPtr on the old pointee before
                    // the store. Its read belongs to the same projected destination,
                    // including when cleanup is only known after specialization.
                    if self.unsafe_depth == 0 && write_owns_drop {
                        self.record_access_for_dep(state, dep, FootprintKind::Read, expr);
                    }
                    self.record_access_for_dep(state, dep, FootprintKind::Write, expr);
                    // Issue 0087: reject unsynchronized pointer writes to captured outer storage
                    // inside an `async effect` handler arm (`async-algebraic-effect.md:45`).
                    if self.unsafe_depth == 0
                        && let Some((outer_limit, depth, op_decl)) =
                            self.async_arm_outer_write_limit
                        && Self::is_outer_resource(state, dep.node, outer_limit, depth)
                        && self.try_mark_reported(
                            diag_code::MUTABLE_BORROW_CONFLICT,
                            expr,
                            dep.node.0,
                        )
                    {
                        let op_name = self.decl_short_name(op_decl);
                        let target_desc = state
                            .nodes
                            .get(dep.node.0 as usize)
                            .map(|n| self.describe_resource(n.origin))
                            .unwrap_or_else(|| "captured storage".to_string());
                        self.emit_error_with_notes(
                            expr,
                            None,
                            diag_code::MUTABLE_BORROW_CONFLICT,
                            format!(
                                "cannot perform unsynchronized write to captured outer {target_desc} inside async effect `{op_name}` handler arm: concurrent subtasks may race on writes"
                            ),
                            Vec::new(),
                        );
                    }
                    let node_info = state
                        .nodes
                        .get(dep.node.0 as usize)
                        .map(|n| (n.is_enum, n.origin));
                    if let Some((is_enum, origin)) = node_info {
                        let target_is_external = !matches!(
                            origin,
                            ResourceOrigin::Local(_) | ResourceOrigin::Temporary(_)
                        );
                        if let ResourceOrigin::GlobalStatic(decl) = origin {
                            state.initialized_statics.insert(decl);
                        }
                        if let ResourceOrigin::Local(loc) = origin {
                            let dst_depth = Self::local_scope_depth(state, loc);
                            let dst_desc = self.describe_resource(origin);
                            self.check_scoped_stack_escape(
                                state, &val_deps, dst_depth, expr, &dst_desc,
                            );
                            if let Some(slot) = state.local_deps.get_mut(loc.index()) {
                                union_deps(slot, &val_deps);
                            }
                        }
                        if dep.strength != DepStrength::LayoutStable {
                            state.invalidate_layout_at(dep.node, &dep.field, expr);
                        }
                        if is_enum
                            && dep.strength != DepStrength::LayoutStable
                            && dep.field == FootprintEntry::WHOLE_SLOT
                        {
                            state.bump_interior_generation(dep.node, expr);
                            state.bump_rebind_generation(dep.node, expr);
                            self.record_access_for_dep_with_field(
                                state,
                                dep,
                                FootprintKind::Kill,
                                INTERIOR_SUBVIEW_FIELD,
                                expr,
                                None,
                            );
                            if let ResourceOrigin::Param(p_idx) = origin {
                                let entry = FootprintEntry {
                                    kind: FootprintKind::Kill,
                                    root_kind: FootprintRootKind::Param,
                                    slot: p_idx,
                                    field_or_target: INTERIOR_SUBVIEW_FIELD,
                                };
                                if !self.write_ptr_param_kills.contains(&entry) {
                                    self.write_ptr_param_kills.push(entry);
                                }
                            }
                        } else if write_owns_drop {
                            // Issue 0089 Defect A, Issue 0126, Issue 0388: overwriting a
                            // `Drop`-owning value via pointer (`bp.* = Box.new(...)`,
                            // `self.* = Pair { left: ..., right: ... }`) drops and frees the
                            // old owned storage; bump `interior_generation` & `rebind_generation`
                            // AND record per-field projected interior kills for non-Drop
                            // aggregates so declared `kill(self.left.buffer(), self.right.buffer())`
                            // bounds match while missing fields still emit `E7301` and prior
                            // buffer views still emit `E7302`.
                            let mut write_kill_projs: SmallVec<[Projection; 4]> = SmallVec::new();
                            if !dep.loaded_ptr && !matches!(dep.field, Projection::DerefPath(_)) {
                                self.collect_drop_kill_projections(
                                    ptr_pointee_ty,
                                    &dep.field,
                                    0,
                                    &mut write_kill_projs,
                                );
                            }
                            if write_kill_projs.is_empty() {
                                let fallback = if !dep.loaded_ptr
                                    && !matches!(dep.field, Projection::DerefPath(_))
                                {
                                    dep.field.with_interior()
                                } else {
                                    INTERIOR_SUBVIEW_FIELD
                                };
                                write_kill_projs.push(fallback);
                            }
                            if dep.interior_generation.is_none() {
                                if !dep.field_aliased
                                    && !dep.from_connect
                                    && !dep.loaded_ptr
                                    && !matches!(dep.field, Projection::DerefPath(_))
                                {
                                    for write_kill_proj in &write_kill_projs {
                                        state.bump_interior_generation_at(
                                            dep.node,
                                            &write_kill_proj.interior_prefix(),
                                            1,
                                            u8::MAX,
                                            expr,
                                        );
                                    }
                                } else {
                                    state.bump_interior_generation(dep.node, expr);
                                }
                                state.bump_rebind_generation(dep.node, expr);
                            } else if !dep.field_aliased
                                && !dep.from_connect
                                && !matches!(dep.field, Projection::DerefPath(_))
                                && has_owned_storage(self.pt.fcu, ptr_pointee_ty, 0)
                                && dep.buffer_depth >= 1
                            {
                                state.bump_interior_generation_at(
                                    dep.node,
                                    &dep.field,
                                    dep.buffer_depth.saturating_add(1),
                                    u8::MAX,
                                    expr,
                                );
                            } else {
                                state.bump_interior_generation(dep.node, expr);
                                state.bump_rebind_generation(dep.node, expr);
                            }
                            for write_kill_proj in write_kill_projs {
                                self.record_access_for_dep_with_field(
                                    state,
                                    dep,
                                    FootprintKind::Kill,
                                    write_kill_proj.clone(),
                                    expr,
                                    None,
                                );
                                if let ResourceOrigin::Param(p_idx) = origin {
                                    let entry = FootprintEntry {
                                        kind: FootprintKind::Kill,
                                        root_kind: FootprintRootKind::Param,
                                        slot: p_idx,
                                        field_or_target: write_kill_proj,
                                    };
                                    if !self.write_ptr_param_kills.contains(&entry) {
                                        self.write_ptr_param_kills.push(entry);
                                    }
                                }
                            }
                        }
                        if target_is_external {
                            let dst_desc = self.describe_resource(origin);
                            for vdep in &val_deps {
                                let Some(vnode) = state.nodes.get(vdep.node.0 as usize) else {
                                    continue;
                                };
                                match vnode.origin {
                                    ResourceOrigin::Local(l) => {
                                        if !self.try_mark_reported(
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            expr,
                                            vdep.node.0,
                                        ) {
                                            continue;
                                        }
                                        let local_desc =
                                            self.describe_resource(ResourceOrigin::Local(l));
                                        let msg = format!(
                                            "cannot store pointer or view referencing {local_desc} into external storage ({dst_desc}): local address escapes scope"
                                        );
                                        let mut notes = Vec::new();
                                        if let Some(dsp) = self.valid_expr_span(vnode.decl_expr)
                                            && dsp != write_span
                                        {
                                            self.push_note_span(
                                                &mut notes,
                                                dsp,
                                                format!(
                                                    "{local_desc} is declared here and dropped when this function returns"
                                                ),
                                            );
                                        }
                                        if let Some(osp) = self.valid_expr_span(vdep.origin_expr)
                                            && osp != write_span
                                        {
                                            self.push_note_span(
                                                &mut notes,
                                                osp,
                                                format!("reference to {local_desc} created here"),
                                            );
                                        }
                                        self.push_help(
                                            &mut notes,
                                            format!(
                                                "help: copy or move an owned value into {dst_desc}, or allocate data that outlives this scope"
                                            ),
                                        );
                                        self.emit_error_with_notes(
                                            expr,
                                            None,
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            msg,
                                            notes,
                                        );
                                    }
                                    ResourceOrigin::Temporary(texpr) => {
                                        if !self.try_mark_reported(
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            expr,
                                            vdep.node.0,
                                        ) {
                                            continue;
                                        }
                                        let msg = format!(
                                            "cannot store pointer or view referencing a temporary value into external storage ({dst_desc}): temporary address escapes scope"
                                        );
                                        let mut notes = Vec::new();
                                        if let Some(tsp) = self.valid_expr_span(texpr)
                                            && tsp != write_span
                                        {
                                            self.push_note_span(
                                                &mut notes,
                                                tsp,
                                                "temporary value created here is dropped at the end of this statement"
                                                    .to_string(),
                                            );
                                        }
                                        self.emit_error_with_notes(
                                            expr,
                                            None,
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            msg,
                                            notes,
                                        );
                                    }
                                    ResourceOrigin::Param(s_idx) => {
                                        // Storing a pointer/view from `Param(s_idx)` into external
                                        // storage (`Param(d_idx)` with `s_idx != d_idx`, `GlobalStatic`,
                                        // or `RootRegion`) creates a cross-boundary `connect(src, dst)`
                                        // dependency edge and captures `Param(s_idx)` (Issue 0022).
                                        if let ResourceOrigin::Param(dst) = origin
                                            && element_owners.contains(&dep.node)
                                            && !self.may_store_in(
                                                self.body.locals[dst as usize].ty.core,
                                                ptr_pointee_ty,
                                                val_ty,
                                            )
                                        {
                                            continue;
                                        }
                                        let connect_target = match origin {
                                            ResourceOrigin::Param(d_idx) if d_idx != s_idx => {
                                                Some(Projection::ConnectTarget(d_idx))
                                            }
                                            ResourceOrigin::GlobalStatic(_)
                                            | ResourceOrigin::RootRegion(_) => {
                                                Some(FootprintEntry::WHOLE_SLOT)
                                            }
                                            _ => None,
                                        };
                                        if let Some(target_proj) = connect_target {
                                            if let Some(cap) =
                                                self.param_captured.get_mut(s_idx as usize)
                                            {
                                                *cap = true;
                                            }
                                            self.record_footprint_guarded(
                                                FootprintEntry {
                                                    kind: FootprintKind::Connect,
                                                    root_kind: FootprintRootKind::Param,
                                                    slot: s_idx,
                                                    field_or_target: target_proj,
                                                },
                                                &state.path_facts,
                                                FootprintSite {
                                                    expr,
                                                    ..Default::default()
                                                },
                                            );
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                DepSet::new()
            }

            ExprView::PtrField {
                pointer,
                declaration,
                index,
            } => {
                if self.unsafe_depth == 0 && !self.direct_ptr_access_exprs.contains(&expr) {
                    self.check_safe_volatile_field_ptr_escape(pointer, declaration, index, expr);
                }
                let mut ptr_deps = self.eval_expr(state, pointer);
                for d in &mut ptr_deps {
                    d.field = d.field.project(&Projection::Field(index));
                }
                ptr_deps
            }
            ExprView::PtrAnonField { pointer, index, .. } => {
                let mut ptr_deps = self.eval_expr(state, pointer);
                for d in &mut ptr_deps {
                    d.field = d.field.project(&Projection::Field(index));
                }
                ptr_deps
            }

            // ── Spec-layer Memory Operations & Disjointness ─────────────────
            ExprView::MemSpecUnary { op, operand } => match op {
                MemSpecUnaryOp::CellView
                | MemSpecUnaryOp::StrView
                | MemSpecUnaryOp::AddrPtr
                | MemSpecUnaryOp::ReachView => self.eval_expr(state, operand),
                MemSpecUnaryOp::CallOutcomes | MemSpecUnaryOp::CallView => DepSet::new(),
            },

            ExprView::MemRefCellView { target, range } => {
                let deps = self.eval_expr(state, target);
                self.eval_expr(state, range);
                deps
            }

            ExprView::MemViewUnion(views) => {
                let mut out = DepSet::new();
                for v in views.iter() {
                    let d = self.eval_expr(state, v);
                    union_deps(&mut out, &d);
                }
                out
            }

            ExprView::MemEffectAtomic { kind, view, target } => {
                let view_deps = if view.is_some() {
                    self.eval_expr(state, view)
                } else {
                    DepSet::new()
                };
                let target_deps = if target.is_some() {
                    self.eval_expr(state, target)
                } else {
                    DepSet::new()
                };
                self.apply_atomic_mem_effect(state, kind, &view_deps, &target_deps, expr);
                DepSet::new()
            }

            ExprView::MemEffectJoin(left, right) => {
                self.eval_expr(state, left);
                self.eval_expr(state, right);
                DepSet::new()
            }

            ExprView::MemSeparated(left, right) => {
                let l_deps = self.eval_expr(state, left);
                let r_deps = self.eval_expr(state, right);
                self.verify_separated(state, &l_deps, &r_deps, expr, None, Some((left, right)));
                DepSet::new()
            }

            ExprView::MemSubView(left, right) => {
                let _ = self.eval_expr(state, left);
                let _ = self.eval_expr(state, right);
                DepSet::new()
            }

            ExprView::AssertReachability { value, targets } => {
                let val_deps = self.eval_expr(state, value);
                let mut allowed = DepSet::new();
                let mut target_exprs: SmallVec<[ExprId; 4]> = SmallVec::new();
                for t in targets.iter() {
                    target_exprs.push(t);
                    let td = self.eval_expr(state, t);
                    union_deps(&mut allowed, &td);
                }
                let declared_names: Vec<String> = allowed
                    .iter()
                    .filter_map(|ad| {
                        state
                            .nodes
                            .get(ad.node.0 as usize)
                            .and_then(|n| self.resource_short_ident(n.origin))
                    })
                    .collect();
                let declared_display = if declared_names.is_empty() {
                    "&r T".to_string()
                } else {
                    declared_names
                        .iter()
                        .map(|n| format!("&{n}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let assert_span = self.expr_span(expr);
                for vd in &val_deps {
                    let covered = allowed.iter().any(|ad| ad.node == vd.node);
                    if !covered {
                        if !self.try_mark_reported(
                            diag_code::LOCAL_REACHABILITY_VIOLATION,
                            expr,
                            vd.node.0,
                        ) {
                            continue;
                        }
                        let dep_desc = state
                            .nodes
                            .get(vd.node.0 as usize)
                            .map(|n| self.describe_resource(n.origin))
                            .unwrap_or_else(|| "external resource".to_string());
                        let dep_ident = state
                            .nodes
                            .get(vd.node.0 as usize)
                            .and_then(|n| self.resource_short_ident(n.origin));
                        let msg = format!(
                            "reachability violation: value depends on {dep_desc}, which is not covered by declared `{declared_display}`"
                        );
                        let mut notes = Vec::new();
                        if let Some(osp) = self.valid_expr_span(vd.origin_expr)
                            && osp != assert_span
                        {
                            self.push_note_span(
                                &mut notes,
                                osp,
                                format!("dependency on {dep_desc} originates here"),
                            );
                        }
                        if let Some(&first_t) = target_exprs.first()
                            && let Some(tsp) = self.valid_expr_span(first_t)
                            && tsp != assert_span
                        {
                            self.push_note_span(
                                &mut notes,
                                tsp,
                                format!("reachability target `{declared_display}` declared here"),
                            );
                        }
                        if let Some(name) = dep_ident {
                            let suggestion = if declared_names.is_empty() {
                                format!("&{name}")
                            } else {
                                format!("{declared_display} &{name}")
                            };
                            self.push_help(
                                &mut notes,
                                format!(
                                    "help: include `&{name}` in the reachability annotation (e.g. `{suggestion}`)"
                                ),
                            );
                        }
                        self.emit_error_with_notes(
                            expr,
                            None,
                            diag_code::LOCAL_REACHABILITY_VIOLATION,
                            msg,
                            notes,
                        );
                    }
                }
                val_deps
            }

            // ── Calls, Dynamic Dispatch, Intrinsics & Algebraic Effects ─────
            ExprView::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                let mut arg_deps: SmallVec<[DepSet; 6]> = SmallVec::new();
                let mut arg_exprs: SmallVec<[ExprId; 6]> = SmallVec::new();
                for arg in arguments.iter() {
                    arg_exprs.push(arg.value);
                    arg_deps.push(self.eval_expr(state, arg.value));
                }
                let mut env_deps: SmallVec<[DepSet; 4]> = SmallVec::new();
                let mut env_arg_exprs: SmallVec<[ExprId; 4]> = SmallVec::new();
                for e in env_arguments.iter() {
                    env_arg_exprs.push(e);
                    let ed = self.eval_expr(state, e);
                    // Validate every runtime-dependent `quote` environment argument is still
                    // alive/layout-stable at the callsite (Issue 0023 Q23-A).
                    for dep in &ed {
                        self.check_dep_valid(state, dep, expr);
                    }
                    env_deps.push(ed);
                }
                let call_deps = self.eval_call(
                    state,
                    expr,
                    callee,
                    &arg_deps,
                    &arg_exprs,
                    &env_deps,
                    &env_arg_exprs,
                );
                self.mark_comp_may_suspend();
                call_deps
            }

            ExprView::CallSimple { callee, arguments } => {
                let mut arg_deps: SmallVec<[DepSet; 6]> = SmallVec::new();
                let mut arg_exprs: SmallVec<[ExprId; 6]> = SmallVec::new();
                for arg in arguments.iter() {
                    arg_exprs.push(arg);
                    arg_deps.push(self.eval_expr(state, arg));
                }
                let call_deps =
                    self.eval_call(state, expr, callee, &arg_deps, &arg_exprs, &[], &[]);
                self.mark_comp_may_suspend();
                call_deps
            }

            ExprView::DynCall {
                receiver,
                member,
                arguments,
                ..
            } => {
                let recv_deps = self.eval_expr(state, receiver);
                for dep in &recv_deps {
                    self.check_dep_valid(state, dep, expr);
                }
                // Also validate any carried deps on the receiver local (e.g. `d.ref` where `d`
                // holds a by-value `dyn Trait` stack slot or borrowed view).
                let recv_carried_local = if receiver.is_some()
                    && receiver.index() < self.body.node_count()
                    && let ExprView::AddressOf(inner) = self.body.expr_view(receiver)
                {
                    self.resolve_root_local(inner).map(|(l, _)| l)
                } else {
                    None
                };
                let mut recv_all_deps = recv_deps.clone();
                if let Some(loc) = recv_carried_local
                    && let Some(carried) = state.local_deps.get(loc.index()).cloned()
                {
                    for cdep in &carried {
                        self.check_dep_valid(state, cdep, expr);
                        insert_dep(&mut recv_all_deps, cdep.clone());
                    }
                }
                let mut arg_deps: SmallVec<[DepSet; 6]> = SmallVec::new();
                let mut arg_exprs: SmallVec<[ExprId; 6]> = SmallVec::new();
                for arg in arguments.iter() {
                    arg_exprs.push(arg.value);
                    let adeps = self.eval_expr(state, arg.value);
                    for dep in &adeps {
                        self.check_dep_valid(state, dep, expr);
                    }
                    arg_deps.push(adeps);
                }
                self.mark_comp_may_suspend();
                self.verify_reach_requirements(
                    state,
                    expr,
                    member,
                    &arg_deps,
                    &arg_exprs,
                    Some((&recv_all_deps, receiver)),
                );
                let member_meta = self.provider.resolve_meta(self.pt.fcu, member);
                let member_sig = self.provider.resolve_decl_sig(self.pt, member);

                // Issue 0180: enforce the trait method's `requires separated(...)` preconditions
                // (`E7307`) on `ExprView::DynCall` across BOTH `(arg_i, arg_j)` AND `(self, arg_j)`
                // (slot 0 = receiver `self`/`*self`, slots 1.. = explicit arguments) for both
                // `dyn Trait` and `%c dyn Trait`.
                let mut member_sep_pairs: SmallVec<[SeparatedPair; 4]> = SmallVec::new();
                if let Some(sig) = member_sig
                    && !sig.result_guarantees.is_empty()
                {
                    let words = self.pt.fcu.pool.extra_slice(sig.result_guarantees);
                    for g in SignatureGuarantee::decode(words) {
                        if let SignatureGuarantee::Separated(a, b) = g
                            && let Some(pair) = SeparatedPair::canonical(a as u16, b as u16)
                            && !member_sep_pairs.contains(&pair)
                        {
                            member_sep_pairs.push(pair);
                        }
                    }
                }
                if member == self.body.header.decl {
                    for &pair in &self.assumed_separated {
                        if !member_sep_pairs.contains(&pair) {
                            member_sep_pairs.push(pair);
                        }
                    }
                } else if let Ok(member_contract) =
                    self.oracle
                        .resolve_callee(self.pt, self.caller_module, member)
                {
                    for pair in member_contract.separated_pairs {
                        if !member_sep_pairs.contains(&pair) {
                            member_sep_pairs.push(pair);
                        }
                    }
                }
                if !member_sep_pairs.is_empty() {
                    let mut full_arg_deps: SmallVec<[&DepSet; 8]> = SmallVec::new();
                    full_arg_deps.push(&recv_all_deps);
                    for deps in &arg_deps {
                        full_arg_deps.push(deps);
                    }
                    let mut full_arg_exprs: SmallVec<[ExprId; 8]> = SmallVec::new();
                    full_arg_exprs.push(receiver);
                    for &ae in &arg_exprs {
                        full_arg_exprs.push(ae);
                    }
                    for pair in member_sep_pairs {
                        if let (Some(&la), Some(&rb)) = (
                            full_arg_deps.get(pair.param_a as usize),
                            full_arg_deps.get(pair.param_b as usize),
                        ) {
                            let ctx = SeparatedCallContext {
                                callee: member,
                                param_a: pair.param_a,
                                param_b: pair.param_b,
                                arg_a_expr: full_arg_exprs
                                    .get(pair.param_a as usize)
                                    .copied()
                                    .unwrap_or(ExprId::NONE),
                                arg_b_expr: full_arg_exprs
                                    .get(pair.param_b as usize)
                                    .copied()
                                    .unwrap_or(ExprId::NONE),
                                carried_a: false,
                                carried_b: false,
                            };
                            self.verify_separated(state, la, rb, expr, Some(ctx), None);
                        }
                    }
                }

                let member_is_pure = member_meta
                    .is_some_and(|m| m.flags.contains(fcu::DeclFlags::IS_PURE))
                    || member_sig.is_some_and(|s| {
                        s.attrs
                            .declared_purity_tier()
                            .is_some_and(|t| (t as u8) >= (PurityTier::P4 as u8))
                    });
                self.output.has_dynamic_call = true;
                self.output.clears_terminates = true;
                self.output.callee_stack_bound = StackBoundKind::Unbounded;
                // Issue 0162: a `DynCall` receiving a pointer parameter (or a local carrying a
                // pointer parameter) may read through it even when the trait method is `pure`,
                // and may read, write, or capture it when impure. Mark `param_read` (and
                // `param_written` + `param_captured` when impure) so LLVM never emits unsound
                // `ptr readonly` / `ptr writeonly` / `captures(none)`!
                for deps in std::iter::once(&recv_all_deps).chain(arg_deps.iter()) {
                    for dep in deps {
                        let Some(node) = state.nodes.get(dep.node.0 as usize) else {
                            continue;
                        };
                        match node.origin {
                            ResourceOrigin::Param(p_slot) => {
                                if let Some(rd) = self.param_read.get_mut(p_slot as usize) {
                                    *rd = true;
                                }
                                if !member_is_pure {
                                    if let Some(wr) = self.param_written.get_mut(p_slot as usize) {
                                        *wr = true;
                                    }
                                    if let Some(cap) = self.param_captured.get_mut(p_slot as usize)
                                    {
                                        *cap = true;
                                    }
                                }
                            }
                            ResourceOrigin::Local(loc) => {
                                if let Some(carried) = state.local_deps.get(loc.index()) {
                                    for cdep in carried {
                                        if let Some(ResourceOrigin::Param(p_slot)) =
                                            state.nodes.get(cdep.node.0 as usize).map(|n| n.origin)
                                        {
                                            if let Some(rd) =
                                                self.param_read.get_mut(p_slot as usize)
                                            {
                                                *rd = true;
                                            }
                                            if !member_is_pure {
                                                if let Some(wr) =
                                                    self.param_written.get_mut(p_slot as usize)
                                                {
                                                    *wr = true;
                                                }
                                                if let Some(cap) =
                                                    self.param_captured.get_mut(p_slot as usize)
                                                {
                                                    *cap = true;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if member_is_pure {
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                    self.output.purity_tier =
                        join_purity_tier(self.output.purity_tier, PurityTier::P4);
                } else {
                    self.output.memory_effect = MemoryEffect::Unknown;
                    self.output.purity_tier = PurityTier::P0;
                    if self.impure_call_site.is_none() {
                        self.impure_call_site = Some((expr, Some(member)));
                    }
                    // Issue 0100: conservatively invalidate receiver, mutable pointer arguments,
                    // unseparated aliasing parameters, and global statics on impure `DynCall`
                    // (matching unannotated indirect calls so `d.grow(v.ref)` kills `v.as_slice()`).
                    let mut writes = CallWrites::default();
                    for rdep in &recv_all_deps {
                        writes.opaque_arg(rdep);
                    }
                    for (ai, deps) in arg_deps.iter().enumerate() {
                        let arg_ty = arg_exprs
                            .get(ai)
                            .and_then(|&ae| {
                                (ae.is_some() && ae.index() < self.body.node_count())
                                    .then(|| self.body.ty(ae).core)
                            })
                            .unwrap_or(TermId::ANY_TYPE);
                        if !type_may_mutate_via_arg(
                            self.pt.fcu,
                            arg_ty,
                            0,
                            &self.view_protocol_traits,
                        ) {
                            continue;
                        }
                        for adep in deps {
                            writes.opaque_arg(adep);
                            if let Some(ResourceOrigin::Param(p_slot)) =
                                state.nodes.get(adep.node.0 as usize).map(|n| n.origin)
                            {
                                let p_ty = self
                                    .body
                                    .locals
                                    .get(p_slot as usize)
                                    .map_or(TermId::ANY_TYPE, |m| m.ty.core);
                                for (ni, other_node) in state.nodes.iter().enumerate() {
                                    let ResourceOrigin::Param(q_slot) = other_node.origin else {
                                        continue;
                                    };
                                    if q_slot == p_slot {
                                        continue;
                                    }
                                    let is_sep =
                                        SeparatedPair::canonical(p_slot as u16, q_slot as u16)
                                            .is_some_and(|pair| {
                                                self.assumed_separated.contains(&pair)
                                                    || self.output.separated_pairs.contains(&pair)
                                            });
                                    if is_sep {
                                        continue;
                                    }
                                    let q_ty = self
                                        .body
                                        .locals
                                        .get(q_slot as usize)
                                        .map_or(TermId::ANY_TYPE, |m| m.ty.core);
                                    if pointer_params_may_alias(self.pt.fcu, p_ty, q_ty) {
                                        let q_nid = ResourceNodeId(ni as u32);
                                        writes.unknown_alias(q_nid);
                                    }
                                }
                            }
                        }
                    }
                    for (ni, node) in state.nodes.iter().enumerate() {
                        if matches!(node.origin, ResourceOrigin::GlobalStatic(_)) {
                            let nid = ResourceNodeId(ni as u32);
                            writes.unknown_alias(nid);
                        }
                    }
                    writes.apply_layouts(state, expr);
                    for &nid in &writes.owners {
                        state.bump_interior_generation(nid, expr);
                        // Issue 0153: record `Write` + `FootprintKind::Kill(INTERIOR_SUBVIEW_FIELD)`
                        // for any `ResourceOrigin::Param(p_slot)` affected by an impure `DynCall`
                        // (`fn call_mut(m: dyn Mutator) { m.mutate(); }` or mutable pointer args),
                        // mirroring Issue 0128 for indirect calls so callers enforce `E7302` and
                        // unannotated `pub fn` helpers enforce `E7301` (`Issue 0142`).
                        if let Some(ResourceOrigin::Param(p_slot)) =
                            state.nodes.get(nid.0 as usize).map(|n| n.origin)
                        {
                            let p_ty = self
                                .body
                                .locals
                                .get(p_slot as usize)
                                .map_or(TermId::ANY_TYPE, |m| m.ty.core);
                            let may_own_interior = match self.pt.fcu.pool.view(p_ty) {
                                semantic_pool::TermData::Pointer(pointee) => {
                                    (!crate::affine_cleanup::is_copy_with_proven_rigids(
                                        self.pt,
                                        pointee,
                                        self.provider,
                                        &self.proven_copy_rigids,
                                        0,
                                    ) && (self.provider.needs_drop_type(self.pt, pointee)
                                        || type_may_own_drop_resource(self.pt.fcu, pointee, 0)))
                                        || type_is_enum(self.pt.fcu, pointee)
                                }
                                _ => true,
                            };
                            let site = FootprintSite {
                                expr,
                                callee: Some(member),
                                ..Default::default()
                            };
                            for (_, path) in writes.opaque_paths.iter().filter(|(n, _)| *n == nid) {
                                self.record_footprint_guarded(
                                    FootprintEntry {
                                        kind: FootprintKind::Write,
                                        root_kind: FootprintRootKind::Param,
                                        slot: p_slot,
                                        field_or_target: path.clone(),
                                    },
                                    &state.path_facts,
                                    site,
                                );
                            }
                            if may_own_interior {
                                self.record_footprint_guarded(
                                    FootprintEntry {
                                        kind: FootprintKind::Kill,
                                        root_kind: FootprintRootKind::Param,
                                        slot: p_slot,
                                        field_or_target: INTERIOR_SUBVIEW_FIELD,
                                    },
                                    &state.path_facts,
                                    site,
                                );
                            }
                        }
                    }
                }
                self.output.callsite_behaviors.push(CallsiteBehaviorEntry {
                    expr_id: expr.0,
                    flags: CallsiteBehaviorFlags::INDIRECT_OR_DYN,
                    target_id: member.0,
                });
                // Issue 0100: propagate return reachability from the trait method's declared
                // `&...` guarantees (or conservatively from receiver + arguments) when the return
                // type may carry a view or closure, preventing stack/heap UAF on `d.get_ptr()`
                // and `d.get_slice()`.
                let call_ret_ty = self.body.ty(expr).core;
                if type_may_carry_view(self.pt.fcu, call_ret_ty, &self.view_protocol_traits)
                    || type_may_contain_closure(self.pt.fcu, call_ret_ty, 0)
                {
                    let mut ret_deps = DepSet::new();
                    let mut relocated_declared = false;
                    if let Some(sig) = member_sig
                        && !sig.result_guarantees.is_empty()
                    {
                        let words = self.pt.fcu.pool.extra_slice(sig.result_guarantees);
                        for g in SignatureGuarantee::decode(words) {
                            let slot_opt = match g {
                                SignatureGuarantee::Reach(s, _)
                                | SignatureGuarantee::ReachDeref(s, _) => Some(s),
                                _ => None,
                            };
                            if let Some(slot) = slot_opt {
                                relocated_declared = true;
                                if slot == 0 {
                                    union_deps(&mut ret_deps, &recv_all_deps);
                                } else if let Some(adeps) = arg_deps.get((slot - 1) as usize) {
                                    union_deps(&mut ret_deps, adeps);
                                }
                            }
                        }
                    }
                    if !relocated_declared {
                        union_deps(&mut ret_deps, &recv_all_deps);
                        for deps in &arg_deps {
                            union_deps(&mut ret_deps, deps);
                        }
                    }
                    for dep in &mut ret_deps {
                        if let Some(node) = state.nodes.get(dep.node.0 as usize)
                            && node.alive == AliveState::Alive
                        {
                            dep.generation = node.generation;
                            dep.interior_generation = Some(node.view_generation(dep));
                            dep.layout_epoch = node.layout_epoch;
                        }
                        dep.indirect_deref = true;
                        dep.loaded_ptr = true;
                        dep.field_aliased = true;
                    }
                    ret_deps
                } else {
                    DepSet::new()
                }
            }

            ExprView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
            } => {
                let is_type_layout_query = family == DeclId(0) && (101..=108).contains(&variant);
                let canon_name = if binding.is_some() || family == DeclId(0x4249_4C54) {
                    self.pt
                        .fcu
                        .pool
                        .try_sym_str(semantic_pool::SymId(variant))
                        .unwrap_or("")
                } else {
                    ""
                };
                let op_short = canon_name.rsplit('.').next().unwrap_or(canon_name);

                let mut all_inp_deps = DepSet::new();
                let repr_byte = binding.is_some() && op_short == "representation_byte";
                for (i, inp) in inputs.iter().enumerate() {
                    let deps = self.eval_expr(state, inp);
                    if repr_byte && i == 0 {
                        // The offset is checked against the physical size of the pointee.
                        self.output.clears_no_trap = true;
                        if deps.is_empty() {
                            self.output.memory_effect = join_memory_effect(
                                self.output.memory_effect,
                                MemoryEffect::ReadOnly,
                            );
                            self.output.purity_tier =
                                join_purity_tier(self.output.purity_tier, PurityTier::P3);
                        }
                        for dep in &deps {
                            self.check_dep_valid(state, dep, expr);
                            self.record_access_for_dep(state, dep, FootprintKind::Read, expr);
                        }
                    }
                    for d in deps {
                        insert_dep(&mut all_inp_deps, d);
                    }
                }
                if repr_byte {
                    return DepSet::new();
                }
                let mark_inputs_captured = |param_captured: &mut [bool]| {
                    for dep in &all_inp_deps {
                        if let Some(node) = state.nodes.get(dep.node.0 as usize)
                            && let ResourceOrigin::Param(idx) = node.origin
                            && let Some(cap) = param_captured.get_mut(idx as usize)
                        {
                            *cap = true;
                        }
                    }
                };

                let is_syscall = op_short.starts_with("syscall") && op_short.len() == 8;
                let is_system_by_name = is_syscall
                    || canon_name.contains("System.")
                    || matches!(
                        op_short,
                        "open"
                            | "close"
                            | "read"
                            | "write"
                            | "unlink"
                            | "getpid"
                            | "clock_gettime"
                            | "stdout_write"
                            | "stderr_write"
                            | "mmap"
                            | "munmap"
                            | "mprotect"
                            | "resume_raw"
                            | "abort_raw"
                            | "crosses_c_frame"
                            | "origin_thread_id"
                    );
                let is_alloc_by_name =
                    matches!(op_short, "alloc" | "malloc" | "calloc" | "realloc");
                let is_free_by_name = matches!(op_short, "free" | "dealloc" | "realloc" | "munmap");
                let is_sync_by_name = canon_name.contains("Atomic.")
                    || op_short.starts_with("atomic_")
                    || matches!(
                        op_short,
                        "fence"
                            | "compiler_fence"
                            | "cmpxchg"
                            | "cmpxchg_weak"
                            | "volatile_read"
                            | "volatile_write"
                            | "pause"
                            | "rdtsc"
                            | "lfence"
                            | "sfence"
                            | "mfence"
                    );
                let is_abort_by_name = canon_name.contains("Control.")
                    || matches!(
                        op_short,
                        "abort" | "panic" | "trap" | "runtime_abort" | "unreachable"
                    );
                let is_mem_write = op_short.starts_with("storeu_")
                    || op_short.starts_with("storea_")
                    || op_short.starts_with("prefetch")
                    || matches!(
                        op_short,
                        "raw_write"
                            | "ptr_write"
                            | "volatile_write"
                            | "write_unaligned"
                            | "copy"
                            | "copy_nonoverlapping"
                            | "set_bytes"
                            | "simd_store_unaligned"
                            | "simd_store_aligned"
                            | "simd_masked_store"
                    );
                let is_mem_read = op_short.starts_with("loadu_")
                    || op_short.starts_with("loada_")
                    || matches!(
                        op_short,
                        "raw_read"
                            | "ptr_read"
                            | "volatile_read"
                            | "read_unaligned"
                            | "compare_bytes"
                            | "enum_variant_index"
                            | "str_byte"
                            | "symbol_byte"
                            | "simd_load_unaligned"
                            | "simd_load_aligned"
                            | "simd_masked_load"
                    );
                let is_ptr_escape = matches!(
                    op_short,
                    "ptr_addr"
                        | "raw_ptr"
                        | "ptr_cast"
                        | "borrow_str"
                        | "enum_variant_field_ptr"
                        | "field_ptr"
                        | "tuple_elem_ptr"
                        | "ptr_offset"
                        | "ptr_byte_add"
                        | "ptr_add"
                        | "ptr_sub"
                        | "ptr_byte_sub"
                        | "ptr_with_addr"
                        | "bitcast"
                        | "transmute"
                        | "inline_asm"
                );
                let is_known_pure_value_op = is_type_layout_query
                    || (op_short.starts_with("simd_") && !is_mem_read && !is_mem_write)
                    || matches!(
                        op_short,
                        // Pointer arithmetic / aggregate / string view / conversion ops
                        "raw_ptr"
                            | "ptr_addr"
                            | "ptr_cast"
                            | "borrow_str"
                            | "uninit"
                            | "zeroed"
                            | "manually_drop_wrap"
                            | "manually_drop_unwrap"
                            | "str_byte_length"
                            | "symbol_byte_length"
                            | "str_slice"
                            | "integer_representation"
                            | "try_integer_convert"
                            | "char_from_u32"
                            | "char_to_u32"
                            | "field_ptr"
                            | "field_value"
                            | "tuple_elem_ptr"
                            | "tuple_append"
                            | "construct_struct"
                            | "construct_enum"
                            | "enum_variant_field_ptr"
                            // Integer / bit / float math ops
                            | "wrapping_add"
                            | "wrapping_sub"
                            | "wrapping_mul"
                            | "bit_and"
                            | "bit_or"
                            | "bit_xor"
                            | "wrapping_shl"
                            | "shl"
                            | "wrapping_shr"
                            | "shr"
                            | "ctlz"
                            | "cttz"
                            | "ctpop"
                            | "bswap"
                            | "bitreverse"
                            | "fshl"
                            | "fshr"
                            | "add_sat"
                            | "sub_sat"
                            | "add_overflow"
                            | "sub_overflow"
                            | "mul_overflow"
                            | "mul_high"
                            | "min"
                            | "max"
                            | "abs"
                            | "sqrt"
                            | "floor"
                            | "ceil"
                            | "trunc"
                            | "round"
                            | "roundeven"
                            | "rint"
                            | "nearbyint"
                            | "sin"
                            | "cos"
                            | "exp"
                            | "exp2"
                            | "log"
                            | "log2"
                            | "log10"
                            | "fma"
                            | "copysign"
                            | "pow"
                            | "minimum"
                            | "maximum"
                            | "minimumnum"
                            | "maximumnum"
                            | "isnan"
                            | "isfinite"
                            | "isinf"
                            | "signbit"
                            | "isnormal"
                            | "issubnormal"
                            | "powi"
                            | "ldexp"
                            | "tan"
                            | "asin"
                            | "acos"
                            | "atan"
                            | "sinh"
                            | "cosh"
                            | "tanh"
                            | "asinh"
                            | "acosh"
                            | "atanh"
                            | "cbrt"
                            | "expm1"
                            | "log1p"
                            | "erf"
                            | "erfc"
                            | "tgamma"
                            | "lgamma"
                            | "atan2"
                            | "hypot"
                            | "fdim"
                            | "nextafter"
                            | "lgamma_sign"
                            | "remquo_rem"
                            | "remquo_quo"
                            // Pure BMI / PCLMUL / SIMD register-only lane ops
                            | "tzcnt64"
                            | "blsr64"
                            | "blsi64"
                            | "pext64"
                            | "pdep64"
                            | "clmul_prefix_xor"
                            | "pclmulqdq"
                            | "splat_epi8"
                            | "splat_epi8_256"
                            | "splat_epi32"
                            | "splat_epi64"
                            | "vmovb2m"
                            | "vpcmpeqb_mask"
                            | "vpcmpltu8_mask"
                            | "vpcmpgtu8_mask"
                            | "vpcmpgtb_mask"
                            | "pcmpeqb"
                            | "pcmpeqb_256"
                            | "vpcmpeqb"
                            | "pcmpgtb"
                            | "pcmpgtb_256"
                            | "vpcmpgtb"
                            | "pcmpltu8"
                            | "pcmpltu8_256"
                            | "vpcmpltu8"
                            | "pand"
                            | "pand_256"
                            | "vpand"
                            | "vpandq"
                            | "por"
                            | "por_256"
                            | "vpor"
                            | "vporq"
                            | "pxor"
                            | "pxor_256"
                            | "vpxor"
                            | "vpxorq"
                            | "pandn"
                            | "pandn_256"
                            | "vpandn"
                            | "paddb"
                            | "paddb_256"
                            | "vpaddb"
                            | "psubb"
                            | "psubb_256"
                            | "vpsubb"
                            | "pminub"
                            | "vpminub"
                            | "pmaxub"
                            | "vpmaxub"
                            | "pmovmskb"
                            | "pmovmskb_256"
                            | "vpmovmskb"
                            | "pshufb"
                            | "pshufb_256"
                            | "vpshufb"
                            | "psrl_nibble"
                            | "psrl_nibble_256"
                            | "vpsrl_nibble"
                            | "paddd"
                            | "vpaddd"
                            | "psubd"
                            | "vpsubd"
                            | "addpd"
                            | "vaddpd"
                            | "subpd"
                            | "vsubpd"
                            | "mulpd"
                            | "vmulpd"
                            | "divpd"
                            | "vdivpd"
                    );

                let mut classified = false;
                if self.provider.is_system_intrinsic(family, variant, binding) {
                    classified = true;
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.memory_effect = MemoryEffect::Unknown;
                    self.output.clears_no_sync = true;
                    self.record_footprint_guarded(
                        FootprintEntry {
                            kind: FootprintKind::System,
                            root_kind: FootprintRootKind::RootRegion,
                            slot: MemoryRootKind::External as u32,
                            field_or_target: FootprintEntry::WHOLE_SLOT,
                        },
                        &state.path_facts,
                        FootprintSite {
                            expr,
                            ..Default::default()
                        },
                    );
                }
                if is_system_by_name {
                    classified = true;
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.memory_effect = MemoryEffect::Unknown;
                    self.output.clears_no_sync = true;
                    if self.impure_call_site.is_none() {
                        self.impure_call_site = Some((expr, None));
                    }
                }
                if self.provider.is_alloc_intrinsic(family, variant, binding) {
                    self.output.memory_effect = MemoryEffect::Unknown;
                    let heap_id = state.alloc_heap_node(expr);
                    self.record_footprint_guarded(
                        FootprintEntry {
                            kind: FootprintKind::Alloc,
                            root_kind: FootprintRootKind::RootRegion,
                            slot: MemoryRootKind::Heap as u32,
                            field_or_target: FootprintEntry::WHOLE_SLOT,
                        },
                        &state.path_facts,
                        FootprintSite {
                            expr,
                            ..Default::default()
                        },
                    );
                    let mut out = DepSet::new();
                    insert_dep(
                        &mut out,
                        ViewDep {
                            node: heap_id,
                            generation: 0,
                            interior_generation: None,
                            nested: false,
                            rebind_generation: None,
                            layout_epoch: 0,
                            field: FootprintEntry::WHOLE_SLOT,
                            strength: DepStrength::Alive,
                            origin_expr: expr,
                            indirect_deref: false,
                            from_connect: false,
                            loaded_ptr: false,
                            field_aliased: false,
                            buffer_depth: 0,
                            abstract_view: None,
                            explicit_handle: false,
                        },
                    );
                    return out;
                }
                if is_alloc_by_name {
                    classified = true;
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::Unknown);
                }
                if self.provider.is_free_intrinsic(family, variant, binding) || is_free_by_name {
                    classified = true;
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.clears_no_free = true;
                    self.output.memory_effect = MemoryEffect::Unknown;
                }
                if self.provider.is_sync_intrinsic(family, variant, binding) || is_sync_by_name {
                    classified = true;
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.clears_no_sync = true;
                    self.output.memory_effect = MemoryEffect::Unknown;
                }
                if self
                    .provider
                    .is_abort_or_trap_intrinsic(family, variant, binding)
                    || is_abort_by_name
                {
                    classified = true;
                    self.output.clears_no_trap = true;
                    self.output.clears_terminates = true;
                    self.output.memory_effect = MemoryEffect::Unknown;
                }
                if is_mem_write {
                    // Raw stores have no checked place projection. An unsafe block
                    // does not let the caller treat them as writes to private state.
                    self.output.purity_tier =
                        join_purity_tier(self.output.purity_tier, PurityTier::P1);
                    classified = true;
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.memory_effect = MemoryEffect::Unknown;
                } else if op_short == "enum_variant_index" {
                    classified = true;
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                } else if is_mem_read {
                    // Text and symbol bytes are part of their value inputs. Raw
                    // addresses and unchecked ranges do not carry such evidence.
                    if !matches!(op_short, "str_byte" | "symbol_byte") {
                        self.output.purity_tier =
                            join_purity_tier(self.output.purity_tier, PurityTier::P3);
                    }
                    classified = true;
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                }
                if is_ptr_escape {
                    mark_inputs_captured(&mut self.param_captured);
                }
                // Soundness default: never assume an unrecognized intrinsic is memory-free.
                if !classified && !is_known_pure_value_op {
                    mark_inputs_captured(&mut self.param_captured);
                    self.output.memory_effect = MemoryEffect::Unknown;
                }
                DepSet::new()
            }

            ExprView::EffectRequest {
                operation,
                abi,
                arguments,
                ..
            } => {
                let op_is_memory_pure = self.effect_decl_is_memory_pure(operation.declaration);
                let mut per_arg_deps: SmallVec<[DepSet; 6]> = SmallVec::new();
                let mut arg_deps = DepSet::new();
                for a in arguments.iter() {
                    let d = self.eval_expr(state, a);
                    self.check_no_borrowing_callable_escape(state, a, "an effect request argument");
                    for dep in &d {
                        self.check_dep_valid(state, dep, expr);
                        // Issue 0148 & Issue 0162: passing a pointer parameter (or a local carrying
                        // one) into an `EffectRequest` lets the handler read, write, or capture it!
                        let Some(node) = state.nodes.get(dep.node.0 as usize) else {
                            continue;
                        };
                        match node.origin {
                            ResourceOrigin::Param(caller_src) => {
                                if let Some(cap) = self.param_captured.get_mut(caller_src as usize)
                                {
                                    *cap = true;
                                }
                                if let Some(rd) = self.param_read.get_mut(caller_src as usize) {
                                    *rd = true;
                                }
                                if !op_is_memory_pure
                                    && let Some(wr) =
                                        self.param_written.get_mut(caller_src as usize)
                                {
                                    *wr = true;
                                }
                            }
                            ResourceOrigin::Local(loc) => {
                                if let Some(carried) = state.local_deps.get(loc.index()) {
                                    for cdep in carried {
                                        if let Some(ResourceOrigin::Param(caller_src)) =
                                            state.nodes.get(cdep.node.0 as usize).map(|n| n.origin)
                                        {
                                            if let Some(cap) =
                                                self.param_captured.get_mut(caller_src as usize)
                                            {
                                                *cap = true;
                                            }
                                            if let Some(rd) =
                                                self.param_read.get_mut(caller_src as usize)
                                            {
                                                *rd = true;
                                            }
                                            if !op_is_memory_pure
                                                && let Some(wr) =
                                                    self.param_written.get_mut(caller_src as usize)
                                            {
                                                *wr = true;
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    union_deps(&mut arg_deps, &d);
                    per_arg_deps.push(d);
                }
                if !op_is_memory_pure {
                    self.output.memory_effect = MemoryEffect::Unknown;
                    self.output.purity_tier = PurityTier::P0;
                } else {
                    self.output.memory_effect =
                        join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                }
                if !arg_deps.is_empty() {
                    self.record_comp_deps(&arg_deps);
                }
                self.mark_comp_may_suspend();
                if !self
                    .output
                    .observed_effects
                    .contains(&operation.declaration)
                {
                    self.output.observed_effects.push(operation.declaration);
                }
                let mut cflags = CallsiteBehaviorFlags::empty();
                match abi {
                    EffectAbi::Direct | EffectAbi::DirectPassing => {
                        cflags |= CallsiteBehaviorFlags::DIRECT_EFFECT;
                    }
                    EffectAbi::Capturing | EffectAbi::Async => {
                        cflags |= CallsiteBehaviorFlags::NON_DIRECT_EFFECT;
                        self.output.has_non_direct_effect = true;
                        // The handler runs on the outer stack. Arguments,
                        // result and the target switch image remain on this stack.
                        let slots = arguments
                            .iter()
                            .chain([expr])
                            .map(|arg| self.body.ty(arg).core);
                        let suspension =
                            self.pt.fcu.continuation_stack_layout().and_then(|layout| {
                                let payload = crate::provider::stack_slot_bytes(
                                    self.pt,
                                    self.provider,
                                    slots,
                                )?;
                                layout.suspension_bytes(payload)
                            });
                        if let Some(bytes) = suspension {
                            self.output.callee_max_stack_bytes =
                                self.output.callee_max_stack_bytes.max(bytes);
                            self.output.callee_stack_bound = join_stack_bound_kind(
                                self.output.callee_stack_bound,
                                StackBoundKind::UpperBounded,
                            );
                        } else {
                            self.output.callee_stack_bound = StackBoundKind::Unbounded;
                        }
                    }
                }
                self.output.callsite_behaviors.push(CallsiteBehaviorEntry {
                    expr_id: expr.0,
                    flags: cflags,
                    target_id: operation.declaration.0,
                });

                // Effect reentrancy soundness:
                // 1. If handled by an enclosing `EffectHandle` in this function, apply the exact
                //    kills discovered in that handler's arms (zero false positives for pure handlers!).
                // 2. Otherwise (unhandled effect escaping to an unknown outer handler), unless the
                //    effect is `DirectPassing`, `pure`, or declares `outcomes empty_effect()`,
                //    conservatively invalidate `interior_generation` and `layout_epoch` on external
                //    `GlobalStatic` nodes and `Param` nodes that may grant mutable access (direct
                //    pointers, `*Enum`, or by-value pointer-wrapper structs).
                if let Some(kills) = self
                    .active_handler_kills
                    .get(&operation.declaration)
                    .cloned()
                {
                    for (nid, kind) in kills {
                        match kind {
                            ArmInvalidationKind::Whole => state.bump_generation(nid, expr),
                            ArmInvalidationKind::Interior => {
                                state.bump_interior_generation(nid, expr);
                            }
                            ArmInvalidationKind::Layout => state.invalidate_layout(nid, expr),
                        }
                    }
                } else if abi != EffectAbi::DirectPassing
                    && !self.effect_decl_is_memory_pure(operation.declaration)
                {
                    let external_nodes: SmallVec<[ResourceNodeId; 8]> = state
                        .nodes
                        .iter()
                        .enumerate()
                        .filter_map(|(ni, n)| match n.origin {
                            ResourceOrigin::GlobalStatic(_) => Some(ResourceNodeId(ni as u32)),
                            ResourceOrigin::Param(p_slot)
                                if self.boundary != ContractBoundary::Private =>
                            {
                                let p_ty = self
                                    .body
                                    .locals
                                    .get(p_slot as usize)
                                    .map_or(TermId::ANY_TYPE, |m| m.ty.core);
                                if type_may_mutate_via_arg(
                                    self.pt.fcu,
                                    p_ty,
                                    0,
                                    &self.view_protocol_traits,
                                ) {
                                    Some(ResourceNodeId(ni as u32))
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        })
                        .collect();
                    for nid in external_nodes {
                        state.bump_interior_generation(nid, expr);
                        state.invalidate_layout(nid, expr);
                    }
                }
                if abi == EffectAbi::Async {
                    // Issue 0049 Defect A: an `async effect` task keeps running until its
                    // enclosing `EffectHandle` structured scope drains, even if the returned
                    // `AsyncHandle` is dropped early (`let _ = read_box(b.ref)#;`).
                    // Pin all `arg_deps` onto the innermost matching enclosing async scope;
                    // if no enclosing `EffectHandle` handles this async op (unhandled async
                    // effect escaping to caller), reject function-local / temporary pointers!
                    if let Some((_, pinned)) = self
                        .active_async_scopes
                        .iter_mut()
                        .rev()
                        .find(|(ops, _)| ops.contains(&operation.declaration))
                    {
                        for dep in &arg_deps {
                            pinned.push((expr, dep.clone()));
                        }
                    } else {
                        let op_name = self.decl_short_name(operation.declaration);
                        for dep in &arg_deps {
                            if let Some(node) = state.nodes.get(dep.node.0 as usize)
                                && matches!(
                                    node.origin,
                                    ResourceOrigin::Local(_) | ResourceOrigin::Temporary(_)
                                )
                                && self.try_mark_reported(
                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                    expr,
                                    dep.node.0,
                                )
                            {
                                let target_desc = self.describe_resource(node.origin);
                                self.emit_error_with_notes(
                                    expr,
                                    None,
                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                    format!(
                                        "cannot pass pointer or view to {target_desc} into unhandled async effect `{op_name}`: spawned task may outlive the current function frame"
                                    ),
                                    Vec::new(),
                                );
                            }
                        }
                    }
                    arg_deps
                } else {
                    let res_ty = self.body.ty(expr).core;
                    if type_may_carry_view(self.pt.fcu, res_ty, &self.view_protocol_traits)
                        || type_may_contain_closure(self.pt.fcu, res_ty, 0)
                    {
                        // Relocate declared `&param` (or parametric) reachability edges from the
                        // effect signature onto caller arguments so views returned through an
                        // effect handler cannot outlive the local storage passed in (Issue 0022 E22-B).
                        let reach_edges = self.effect_declared_reach_edges(operation.declaration);
                        let mut ret_deps = DepSet::new();
                        for edge in &reach_edges {
                            if edge.source_kind == ReachSourceKind::Param
                                && let Some(actuals) = per_arg_deps.get(edge.param_slot as usize)
                            {
                                for adep in actuals {
                                    let mut propagated = adep.clone();
                                    if edge.strength == DepStrength::LayoutStable {
                                        propagated.strength = DepStrength::LayoutStable;
                                    }
                                    insert_dep(&mut ret_deps, propagated);
                                }
                            }
                        }
                        ret_deps
                    } else {
                        DepSet::new()
                    }
                }
            }

            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                // Pre-scan handler arms to:
                // 1. Discover any outer resource kills so `EffectRequest` sites inside
                //    `computation` observe exact reentrant invalidations.
                // 2. Bind handler arm request parameters as inner-scoped resources and reject
                //    escaping them into outer locals (`E7306`, Issue 0022 E22-A) or returning
                //    views derived from them without `&p` on the effect signature (`E7304`, E22-B).
                let pre_state = state.clone();
                let arm_pre_node_count = pre_state.nodes.len() as u32;
                let mut saved_kills: SmallVec<
                    [(DeclId, Option<SmallVec<[(ResourceNodeId, ArmInvalidationKind); 4]>>); 4],
                > = SmallVec::new();
                let mut all_arm_kills: SmallVec<
                    [(ResourceNodeId, ArmInvalidationKind, ExprId); 4],
                > = SmallVec::new();
                let mut async_ops: FxHashSet<DeclId> = FxHashSet::default();
                let mut has_capturing = false;
                for h in handlers.iter() {
                    if matches!(h.abi, EffectAbi::Capturing | EffectAbi::Async) {
                        self.output.has_non_direct_effect = true;
                    }
                    if h.abi == EffectAbi::Async {
                        async_ops.insert(h.operation.declaration);
                    }
                    if h.abi == EffectAbi::Capturing {
                        has_capturing = true;
                    }
                    let op_decl = h.operation.declaration;
                    let declared_reach_slots: SmallVec<[u32; 4]> = self
                        .effect_declared_reach_edges(op_decl)
                        .into_iter()
                        .filter(|e| e.source_kind == ReachSourceKind::Param)
                        .map(|e| e.param_slot)
                        .collect();
                    let mut op_kills: SmallVec<[(ResourceNodeId, ArmInvalidationKind); 4]> =
                        SmallVec::new();
                    for arm in h.arms() {
                        let mut arm_state = pre_state.clone();
                        arm_state.push_scope();
                        let mut arm_param_bindings: SmallVec<[(LocalIdx, u32); 4]> =
                            SmallVec::new();
                        self.collect_handler_arm_param_bindings(
                            arm.pattern,
                            &mut arm_param_bindings,
                        );
                        let mut arm_param_nodes: SmallVec<[(ResourceNodeId, u32); 4]> =
                            SmallVec::new();
                        let mut arm_inner_locals: SmallVec<[LocalIdx; 4]> = SmallVec::new();
                        for &(ploc, pslot) in &arm_param_bindings {
                            arm_state.declare_local(ploc, arm.body);
                            arm_inner_locals.push(ploc);
                            let pty = self
                                .body
                                .locals
                                .get(ploc.index())
                                .map_or(TermId::VOID, |m| m.ty.core);
                            // Issue 0043 Defect C: `catch k: builtin.Continuation` may escape
                            // iff all reachability dependencies captured by `computation` outlive
                            // the escape target (checked in the post-computation pass below), so
                            // do NOT treat `k` as an unconditionally non-escaping arm parameter.
                            let is_cont_param = h.abi == EffectAbi::Capturing
                                && (pty == TermId::CONTINUATION
                                    || matches!(
                                        self.pt.fcu.pool.view(pty),
                                        semantic_pool::TermData::Primitive(
                                            semantic_pool::Primitive::Continuation
                                        )
                                    ));
                            // Direct handlers take ownership of by-value requests. A rigid
                            // payload's shape is checked when the body is specialized.
                            let open_direct_payload = h.abi == EffectAbi::Direct
                                && matches!(
                                    self.pt.fcu.pool.view(pty),
                                    semantic_pool::TermData::Rigid { .. }
                                );
                            if !is_cont_param
                                && !open_direct_payload
                                && (type_can_hold_pointer_or_view(
                                    self.pt.fcu,
                                    pty,
                                    0,
                                    &self.view_protocol_traits,
                                ) || type_may_contain_closure(self.pt.fcu, pty, 0))
                            {
                                if h.abi == EffectAbi::Async
                                    && self.unsafe_depth == 0
                                    && let semantic_pool::TermData::Pointer(pointee) =
                                        self.pt.fcu.pool.view(pty)
                                    && type_is_definitely_not_sync(
                                        self.pt.fcu,
                                        self.sync_trait,
                                        pointee,
                                        0,
                                    )
                                    && self.try_mark_reported(
                                        diag_code::MUTABLE_BORROW_CONFLICT,
                                        arm.body,
                                        ploc.index() as u32,
                                    )
                                {
                                    let op_name = self.decl_short_name(op_decl);
                                    self.emit_error_with_notes(
                                        arm.body,
                                        None,
                                        diag_code::MUTABLE_BORROW_CONFLICT,
                                        format!(
                                            "cannot pass shared pointer to non-Sync type into async effect `{op_name}` handler arm: concurrent subtasks cannot safely share non-Sync data without synchronization"
                                        ),
                                        Vec::new(),
                                    );
                                }
                                if let Some(&nid) = arm_state.local_nodes.get(ploc.index())
                                    && let Some(node) = arm_state.nodes.get(nid.0 as usize)
                                {
                                    let pdep = ViewDep {
                                        node: nid,
                                        generation: node.generation,
                                        interior_generation: None,
                                        nested: false,
                                        rebind_generation: None,
                                        layout_epoch: node.layout_epoch,
                                        field: FootprintEntry::WHOLE_SLOT,
                                        strength: DepStrength::Alive,
                                        origin_expr: arm.body,
                                        indirect_deref: false,
                                        from_connect: false,
                                        loaded_ptr: false,
                                        field_aliased: false,
                                        buffer_depth: 0,
                                        abstract_view: None,
                                        explicit_handle: false,
                                    };
                                    if let Some(slot_deps) =
                                        arm_state.local_deps.get_mut(ploc.index())
                                    {
                                        slot_deps.clear();
                                        insert_dep(slot_deps, pdep);
                                    }
                                    arm_param_nodes.push((nid, pslot));
                                }
                            }
                        }
                        self.active_handler_arms.push((
                            op_decl,
                            arm_param_nodes.clone(),
                            declared_reach_slots.clone(),
                            arm_pre_node_count,
                        ));
                        if arm.guard.is_some() {
                            self.eval_expr(&mut arm_state, arm.guard);
                        }
                        // Issue 0087: `fcu_elab` wraps `EffectAbi::Async` handler arms in an
                        // `ExprView::Closure` thunk. Evaluating that closure directly inside
                        // `arm_state` (instead of discarding `closure_state`) ensures every
                        // buffer kill / reallocation propagates into `op_kills`, `all_arm_kills`,
                        // and `active_handler_kills` (`E7302`), while enforcing concurrent
                        // capture `!Sync` and conflicting-write checks (`async-algebraic-effect.md:45`).
                        let (arm_ret_deps, arm_body_expr) = if h.abi == EffectAbi::Async {
                            let prev_async_limit = self.async_arm_outer_write_limit.replace((
                                arm_pre_node_count,
                                pre_state.scopes.len(),
                                op_decl,
                            ));
                            // With a runtime installed elaboration emits spawn(scope, thunk).
                            // The handle borrows the payload until the scope drains, but the
                            // handler return contract applies to the thunk's output.
                            let mut thunk = arm.body;
                            if arm.body.is_some()
                                && arm.body.index() < self.body.node_count()
                                && let ExprView::CallSimple { callee, arguments } =
                                    self.body.expr_view(arm.body)
                                && let Some(spawn) = self.pt.fcu.protocols.async_spawn_task_fn
                                && extract_direct_callee_decl(self.body, callee) == Some(spawn)
                                && let Some(inner) = arguments.iter().nth(1)
                            {
                                thunk = inner;
                            }
                            let result = if thunk.is_some()
                                && thunk.index() < self.body.node_count()
                                && let ExprView::Closure {
                                    body: inner_body,
                                    parameters,
                                    captures,
                                } = self.body.expr_view(thunk)
                            {
                                let op_name = self.decl_short_name(op_decl);
                                for cap in captures.iter() {
                                    let d = self.eval_expr(&mut arm_state, cap.initializer);
                                    let cap_ty = self
                                        .body
                                        .locals
                                        .get(cap.binding.index())
                                        .map_or(TermId::ANY_TYPE, |m| m.ty.core);
                                    if self.unsafe_depth == 0 {
                                        let bad_sync = match self.pt.fcu.pool.view(cap_ty) {
                                            semantic_pool::TermData::Pointer(pointee) => {
                                                type_is_definitely_not_sync(
                                                    self.pt.fcu,
                                                    self.sync_trait,
                                                    pointee,
                                                    0,
                                                )
                                            }
                                            _ => type_is_definitely_not_sync(
                                                self.pt.fcu,
                                                self.sync_trait,
                                                cap_ty,
                                                0,
                                            ),
                                        };
                                        if bad_sync
                                            && self.try_mark_reported(
                                                diag_code::MUTABLE_BORROW_CONFLICT,
                                                arm.body,
                                                cap.binding.index() as u32,
                                            )
                                        {
                                            self.emit_error_with_notes(
                                                arm.body,
                                                None,
                                                diag_code::MUTABLE_BORROW_CONFLICT,
                                                format!(
                                                    "cannot capture non-Sync value or shared pointer to non-Sync type in async effect `{op_name}` handler arm: concurrent subtasks cannot safely share non-Sync data without synchronization"
                                                ),
                                                Vec::new(),
                                            );
                                        }
                                    }
                                    if let Some(slot_deps) =
                                        arm_state.local_deps.get_mut(cap.binding.index())
                                    {
                                        *slot_deps = d;
                                    }
                                    arm_inner_locals.push(cap.binding);
                                }
                                for ploc in parameters.iter() {
                                    arm_state.declare_local(ploc, arm.body);
                                    arm_inner_locals.push(ploc);
                                }
                                let prev_sink = self.closure_return_sink.replace(DepSet::new());
                                let body_ret = self.eval_expr(&mut arm_state, inner_body);
                                let early_ret = self.closure_return_sink.take().unwrap_or_default();
                                self.closure_return_sink = prev_sink;
                                let mut combined = if !arm_state.diverged {
                                    body_ret
                                } else {
                                    DepSet::new()
                                };
                                union_deps(&mut combined, &early_ret);
                                (combined, inner_body)
                            } else {
                                (self.eval_expr(&mut arm_state, arm.body), arm.body)
                            };
                            self.async_arm_outer_write_limit = prev_async_limit;
                            result
                        } else {
                            (self.eval_expr(&mut arm_state, arm.body), arm.body)
                        };
                        // For Direct / DirectPassing handlers, `arm.body` returns directly to
                        // the `EffectRequest` site and must satisfy the effect's `&p` contract
                        // and never return arm-local stack addresses.
                        // For Capturing / Async handlers, `arm.body` must never escape handler
                        // parameters or arm-local stack addresses (Issue 0049 Defect B!).
                        if matches!(h.abi, EffectAbi::Direct | EffectAbi::DirectPassing) {
                            if !arm_state.diverged {
                                self.check_handler_return_deps(&arm_state, &arm_ret_deps, arm.body);
                            }
                        } else if !arm_state.diverged {
                            let op_name = self.decl_short_name(op_decl);
                            let arm_ret_ty = if arm_body_expr.is_some()
                                && arm_body_expr.index() < self.body.tys.cores.len()
                            {
                                self.body.tys.cores[arm_body_expr.index()]
                            } else {
                                TermId::VOID
                            };
                            if type_may_carry_view(
                                self.pt.fcu,
                                arm_ret_ty,
                                &self.view_protocol_traits,
                            ) || type_may_contain_closure(self.pt.fcu, arm_ret_ty, 0)
                            {
                                for dep in &arm_ret_deps {
                                    if arm_param_nodes.iter().any(|&(nid, _)| nid == dep.node) {
                                        if self.try_mark_reported(
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            arm.body,
                                            dep.node.0,
                                        ) {
                                            self.emit_error_with_notes(
                                                arm.body,
                                                None,
                                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                                format!(
                                                    "cannot return view derived from `{op_name}` handler parameter out of handler: request payload does not outlive the handled computation"
                                                ),
                                                Vec::new(),
                                            );
                                        }
                                    } else {
                                        let is_arm_local = dep.node.0 >= arm_pre_node_count
                                            || arm_state
                                                .nodes
                                                .get(dep.node.0 as usize)
                                                .is_some_and(|n| {
                                                    matches!(n.alive, AliveState::Dead { .. })
                                                });
                                        if is_arm_local
                                            && arm_state.nodes.get(dep.node.0 as usize).is_some_and(
                                                |n| {
                                                    matches!(
                                                        n.origin,
                                                        ResourceOrigin::Local(_)
                                                            | ResourceOrigin::Temporary(_)
                                                    )
                                                },
                                            )
                                            && self.try_mark_reported(
                                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                                arm.body,
                                                dep.node.0,
                                            )
                                        {
                                            let target_desc = arm_state
                                                .nodes
                                                .get(dep.node.0 as usize)
                                                .map(|n| self.describe_resource(n.origin))
                                                .unwrap_or_else(|| {
                                                    "handler-local storage".to_string()
                                                });
                                            self.emit_error_with_notes(
                                                arm.body,
                                                None,
                                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                                format!(
                                                    "cannot return pointer or view to {target_desc} declared inside `{op_name}` handler arm: child-task/arm stack frame does not outlive the handler"
                                                ),
                                                Vec::new(),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        self.active_handler_arms.pop();

                        // Detect escape of handler arm parameters (or inner arm locals) into any
                        // outer variable (`stolen = p`, `outer_ptr.* = p`; Issue 0022 E22-A).
                        let op_name = self.decl_short_name(op_decl);
                        let param_and_env = ((self.body.header.param_count as usize)
                            + (self.body.header.env_param_count as usize))
                            .min(self.body.locals.len());
                        for (loc_idx, after_deps) in arm_state.local_deps.iter().enumerate() {
                            let outer_loc = LocalIdx::new(loc_idx as u32);
                            if arm_inner_locals.contains(&outer_loc) {
                                continue;
                            }
                            let is_outer = loc_idx < param_and_env
                                || pre_state.scopes.iter().any(|f| f.contains(&outer_loc));
                            if !is_outer {
                                continue;
                            }
                            let before_deps = pre_state.local_deps.get(loc_idx);
                            for dep in after_deps {
                                let is_inner_param =
                                    arm_param_nodes.iter().any(|&(nid, _)| nid == dep.node);
                                let is_inner_dead =
                                    arm_state.nodes.get(dep.node.0 as usize).is_some_and(|n| {
                                        matches!(n.alive, AliveState::Dead { .. })
                                            && pre_state
                                                .nodes
                                                .get(dep.node.0 as usize)
                                                .is_none_or(|pn| pn.alive == AliveState::Alive)
                                    });
                                let already_before = before_deps
                                    .is_some_and(|bd| bd.iter().any(|b| b.node == dep.node));
                                if (is_inner_param || is_inner_dead) && !already_before {
                                    let escape_expr = if dep.origin_expr.is_some() {
                                        dep.origin_expr
                                    } else {
                                        arm.body
                                    };
                                    if self.try_mark_reported(
                                        diag_code::LOCAL_ADDRESS_ESCAPE,
                                        arm.body,
                                        dep.node.0,
                                    ) {
                                        let dst_desc = self
                                            .describe_resource(ResourceOrigin::Local(outer_loc));
                                        let mut notes = Vec::new();
                                        self.push_help(
                                            &mut notes,
                                            format!(
                                                "help: copy or extract an owned scalar value inside the `{op_name}` handler instead of storing a borrowed request view into {dst_desc}"
                                            ),
                                        );
                                        self.emit_error_with_notes(
                                            escape_expr,
                                            None,
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            format!(
                                                "cannot store view from `{op_name}` handler arm into outer {dst_desc}: effect request payload does not outlive the handler arm"
                                            ),
                                            notes,
                                        );
                                    }
                                }
                            }
                        }

                        self.exit_top_scope_with_dropck(&mut arm_state, arm.body);
                        for (ni, (before, after)) in pre_state
                            .nodes
                            .iter()
                            .zip(arm_state.nodes.iter())
                            .enumerate()
                        {
                            let nid = ResourceNodeId(ni as u32);
                            if after.generation != before.generation {
                                if !op_kills.contains(&(nid, ArmInvalidationKind::Whole)) {
                                    op_kills.push((nid, ArmInvalidationKind::Whole));
                                }
                                all_arm_kills.push((
                                    nid,
                                    ArmInvalidationKind::Whole,
                                    after.gen_bump_expr,
                                ));
                            } else if after.interior_generation != before.interior_generation {
                                if !op_kills.contains(&(nid, ArmInvalidationKind::Interior)) {
                                    op_kills.push((nid, ArmInvalidationKind::Interior));
                                }
                                all_arm_kills.push((
                                    nid,
                                    ArmInvalidationKind::Interior,
                                    after.interior_gen_bump_expr,
                                ));
                            }
                            if after.layout_epoch != before.layout_epoch {
                                if !op_kills.contains(&(nid, ArmInvalidationKind::Layout)) {
                                    op_kills.push((nid, ArmInvalidationKind::Layout));
                                }
                                let cause = after
                                    .layout_writes
                                    .iter()
                                    .max_by_key(|(_, ep, _)| *ep)
                                    .map_or(arm.body, |(_, _, s)| *s);
                                all_arm_kills.push((nid, ArmInvalidationKind::Layout, cause));
                            }
                        }
                    }
                    let prev = self
                        .active_handler_kills
                        .insert(h.operation.declaration, op_kills);
                    saved_kills.push((h.operation.declaration, prev));
                }

                let pushed_async_scope = !async_ops.is_empty();
                if pushed_async_scope {
                    self.active_async_scopes.push((async_ops, Vec::new()));
                }
                // Issue 0095: allocate a handler-frame resource node whose lifetime spans
                // strictly this `EffectHandle` expression so any `builtin.Continuation`
                // captured inside `computation` cannot outlive enclosing handler frames!
                let frame_nid = state.alloc_handler_frame_node(expr);
                let pre_comp_node_count = state.nodes.len() as u32;
                let pre_comp_state = state.clone();
                self.active_handler_frames.push(frame_nid);
                self.effect_comp_borrowed.push(FxHashSet::default());
                self.effect_comp_dep_sets.push((DepSet::new(), false));
                let mut res = self.eval_expr(state, computation);
                let comp_diverged = state.diverged;
                if comp_diverged {
                    res.clear();
                }
                self.active_handler_frames.pop();
                let comp_borrowed = self.effect_comp_borrowed.pop().unwrap_or_default();
                let (raw_comp_deps, _) = self.effect_comp_dep_sets.pop().unwrap_or_default();
                self.mark_comp_may_suspend();
                if pushed_async_scope && let Some((_, pinned_deps)) = self.active_async_scopes.pop()
                {
                    // Issue 0049 Defect A: every unawaited `async effect` task drains here at
                    // structured-scope exit; validate that all pinned argument views are still
                    // alive and layout-valid when the scope drains (`E7302` / `E7303`).
                    for (req_expr, dep) in pinned_deps {
                        self.check_dep_valid(state, &dep, req_expr);
                    }
                }

                // Issue 0043 Defect C, Issue 0095 & Issue 0135: propagate external reachability
                // dependencies AND every active enclosing effect-handler frame onto
                // `catch k: builtin.Continuation` in `Capturing` handler arms, fold resulting
                // dependencies into outer variables (`saved = k`) and the `EffectHandle` return
                // value (`res`), and soundly join all reachable normal exit states so a diverging
                // `computation` (e.g. `runtime_abort()`) NEVER leaves `state.diverged = true` when
                // a `Capturing` handler arm catches the effect and returns normally!
                if has_capturing {
                    let mut comp_deps = DepSet::new();
                    let param_and_env = self.body.header.param_count as usize
                        + self.body.header.env_param_count as usize;
                    for dep in &raw_comp_deps {
                        if dep.node.0 >= pre_comp_node_count {
                            continue;
                        }
                        // Issue 0155: `TwoGraphState::new` pre-allocates `local_nodes` for ALL
                        // `body.locals` (both outer locals AND locals declared inside
                        // `computation`). Only attach `ResourceOrigin::Local(loc)` when `loc`
                        // genuinely belongs to an enclosing scope (parameter/env or already in
                        // `pre_comp_state.scopes`), never for locals declared inside `computation`.
                        if let Some(ResourceOrigin::Local(loc)) =
                            state.nodes.get(dep.node.0 as usize).map(|n| n.origin)
                        {
                            let is_outer = loc.index() < param_and_env
                                || pre_comp_state
                                    .scopes
                                    .iter()
                                    .any(|frame| frame.contains(&loc));
                            if !is_outer {
                                continue;
                            }
                        }
                        insert_dep(&mut comp_deps, dep.clone());
                    }
                    for &enclosing_nid in &self.active_handler_frames {
                        insert_dep(
                            &mut comp_deps,
                            ViewDep {
                                node: enclosing_nid,
                                generation: 0,
                                interior_generation: None,
                                nested: false,
                                rebind_generation: None,
                                layout_epoch: 0,
                                field: FootprintEntry::WHOLE_SLOT,
                                strength: DepStrength::Alive,
                                origin_expr: expr,
                                indirect_deref: false,
                                from_connect: false,
                                loaded_ptr: false,
                                field_aliased: false,
                                buffer_depth: 0,
                                abstract_view: None,
                                explicit_handle: false,
                            },
                        );
                    }
                    if handlers.len() > 1 {
                        insert_dep(
                            &mut comp_deps,
                            ViewDep {
                                node: frame_nid,
                                generation: 0,
                                interior_generation: None,
                                nested: false,
                                rebind_generation: None,
                                layout_epoch: 0,
                                field: FootprintEntry::WHOLE_SLOT,
                                strength: DepStrength::Alive,
                                origin_expr: expr,
                                indirect_deref: false,
                                from_connect: false,
                                loaded_ptr: false,
                                field_aliased: false,
                                buffer_depth: 0,
                                abstract_view: None,
                                explicit_handle: false,
                            },
                        );
                    }
                    let arm_base_state = if comp_diverged {
                        let mut s = pre_comp_state;
                        s.join_from(state);
                        s.diverged = false;
                        s
                    } else {
                        let mut s = state.clone();
                        s.diverged = false;
                        s
                    };
                    let mut joined_exit: Option<TwoGraphState> = if !comp_diverged {
                        Some(state.clone())
                    } else {
                        None
                    };
                    let param_and_env = ((self.body.header.param_count as usize)
                        + (self.body.header.env_param_count as usize))
                        .min(self.body.locals.len());
                    for h in handlers.iter() {
                        if h.abi != EffectAbi::Capturing {
                            continue;
                        }
                        for arm in h.arms() {
                            let mut arm_state = arm_base_state.clone();
                            arm_state.diverged = false;
                            arm_state.push_scope();
                            let mut arm_param_bindings: SmallVec<[(LocalIdx, u32); 4]> =
                                SmallVec::new();
                            self.collect_handler_arm_param_bindings(
                                arm.pattern,
                                &mut arm_param_bindings,
                            );
                            let mut arm_inner_locals: SmallVec<[LocalIdx; 4]> = SmallVec::new();
                            for &(ploc, _) in &arm_param_bindings {
                                arm_state.declare_local(ploc, arm.body);
                                arm_inner_locals.push(ploc);
                                let pty = self
                                    .body
                                    .locals
                                    .get(ploc.index())
                                    .map_or(TermId::VOID, |m| m.ty.core);
                                let is_cont_param = pty == TermId::CONTINUATION
                                    || matches!(
                                        self.pt.fcu.pool.view(pty),
                                        semantic_pool::TermData::Primitive(
                                            semantic_pool::Primitive::Continuation
                                        )
                                    );
                                if is_cont_param
                                    && let Some(slot_deps) =
                                        arm_state.local_deps.get_mut(ploc.index())
                                {
                                    *slot_deps = comp_deps.clone();
                                }
                            }
                            if arm.guard.is_some() {
                                self.eval_expr(&mut arm_state, arm.guard);
                            }
                            let arm_ret_deps = self.eval_expr(&mut arm_state, arm.body);
                            let arm_diverged = arm_state.diverged;
                            if !arm_diverged {
                                union_deps(&mut res, &arm_ret_deps);
                            }
                            for (loc_idx, after_deps) in arm_state.local_deps.iter().enumerate() {
                                let outer_loc = LocalIdx::new(loc_idx as u32);
                                if arm_inner_locals.contains(&outer_loc) || after_deps.is_empty() {
                                    continue;
                                }
                                let is_outer = loc_idx < param_and_env
                                    || pre_state.scopes.iter().any(|f| f.contains(&outer_loc));
                                if is_outer && let Some(dst) = state.local_deps.get_mut(loc_idx) {
                                    for dep in after_deps {
                                        if dep.node.0 < pre_comp_node_count {
                                            insert_dep(dst, dep.clone());
                                        }
                                    }
                                }
                            }
                            self.exit_top_scope_with_dropck(&mut arm_state, arm.body);
                            if !arm_diverged {
                                if let Some(ref mut acc) = joined_exit {
                                    acc.join_from(&arm_state);
                                } else {
                                    joined_exit = Some(arm_state);
                                }
                            }
                        }
                    }
                    if let Some(mut final_state) = joined_exit {
                        final_state.diverged = false;
                        *state = final_state;
                    } else {
                        state.diverged = true;
                    }
                }

                // Check for reentrant conflict: handler kills/reallocates a resource borrowed by `computation`.
                for &(nid, kind, kill_expr) in &all_arm_kills {
                    if kind == ArmInvalidationKind::Layout {
                        // Layout invalidations are applied precisely at every `EffectRequest` site
                        // inside `computation` (checking `DepStrength::LayoutStable` views with `E7303`)
                        // and propagated to post-handle state below, avoiding false positives on
                        // plain non-payload reads.
                        continue;
                    }
                    if comp_borrowed.contains(&nid) {
                        let target_desc = state
                            .nodes
                            .get(nid.0 as usize)
                            .map(|n| self.describe_resource(n.origin))
                            .unwrap_or_else(|| "resource".to_string());
                        let action = if kind == ArmInvalidationKind::Whole {
                            "invalidated or dropped"
                        } else {
                            "reallocated or cleared"
                        };
                        let mut notes = Vec::new();
                        if kill_expr.is_some() {
                            notes.push(fcu::DiagNote {
                                file: self.file,
                                span: self.expr_span(kill_expr),
                                message: format!(
                                    "effect handler may cause {target_desc} to be {action} here"
                                ),
                            });
                        }
                        if self.reported_diags.insert((
                            diag_code::USE_AFTER_KILL,
                            computation,
                            nid.0,
                        )) {
                            self.emit_error_with_notes(
                                computation,
                                None,
                                diag_code::USE_AFTER_KILL,
                                format!(
                                    "use of invalidated memory view: effect handler may reallocate or kill {target_desc} while handled computation holds an active view"
                                ),
                                notes,
                            );
                        }
                    }
                }

                for (op_decl, prev) in saved_kills.into_iter().rev() {
                    match prev {
                        Some(v) => {
                            self.active_handler_kills.insert(op_decl, v);
                        }
                        None => {
                            self.active_handler_kills.remove(&op_decl);
                        }
                    }
                }
                // Propagate handler arm kills and layout invalidations to post-handle state so
                // views surviving the handle block also reflect handler mutations (Issue 0275).
                for (nid, kind, cause_expr) in all_arm_kills {
                    match kind {
                        ArmInvalidationKind::Whole => state.bump_generation(nid, cause_expr),
                        ArmInvalidationKind::Interior => {
                            state.bump_interior_generation(nid, cause_expr);
                        }
                        ArmInvalidationKind::Layout => state.invalidate_layout(nid, cause_expr),
                    }
                }
                // Issue 0095: destroy this handler's frame node on exit so any continuation
                // captured inside `computation` that outlives this handler fails `E7302`/`E7306`.
                state.kill_node(frame_nid, expr, KillReason::ScopeExit);
                res
            }

            ExprView::EffectComputation { body, .. } => {
                let mut inner = state.clone();
                self.eval_expr(&mut inner, body)
            }

            ExprView::EffectResume(computation) => {
                let val_deps = self.eval_expr(state, computation);
                self.check_handler_return_deps(state, &val_deps, computation);
                val_deps
            }

            ExprView::EffectRun { computation, .. } => self.eval_expr(state, computation),

            ExprView::OptionalPresent(computation)
            | ExprView::ErrorConvert {
                value: computation, ..
            } => {
                let deps = self.eval_expr(state, computation);
                self.check_no_borrowing_callable_escape(
                    state,
                    computation,
                    "an optional or error-result callable value",
                );
                deps
            }

            // ── Aggregates & Field Projections ──────────────────────────────
            ExprView::Tuple(items)
            | ExprView::Array(items)
            | ExprView::TypeList(items)
            | ExprView::AnonRecord(items) => {
                let mut out = DepSet::new();
                for it in items.iter() {
                    let d = self.eval_expr(state, it);
                    self.check_no_borrowing_callable_escape(state, it, "a tuple, array, or record");
                    union_deps(&mut out, &d);
                }
                out
            }

            ExprView::Record {
                declaration,
                fields,
            } => {
                let mut out = DepSet::new();
                for (fi, f) in fields.iter().enumerate() {
                    let d = self.eval_expr(state, f);
                    self.check_no_borrowing_callable_escape(state, f, "a struct or enum field");
                    self.check_refined_field_call_contract(state, declaration, fi as u32, f);
                    union_deps(&mut out, &d);
                }
                out
            }

            ExprView::Variant { fields, .. } => {
                let mut out = DepSet::new();
                for f in fields.iter() {
                    let d = self.eval_expr(state, f);
                    self.check_no_borrowing_callable_escape(state, f, "a struct or enum field");
                    union_deps(&mut out, &d);
                }
                out
            }

            ExprView::Object(entries) => {
                let mut out = DepSet::new();
                for e in entries.iter() {
                    let d = self.eval_expr(state, e.value);
                    self.check_no_borrowing_callable_escape(state, e.value, "an object field");
                    union_deps(&mut out, &d);
                }
                out
            }

            ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. } => {
                let mut deps = self.eval_expr(state, value);
                // Reading a view-free scalar field (e.g. `self.raw: usize` in `Ptr<U>.cast`,
                // `iter.index: usize`) delivers an independent value carrying no memory view
                // (`docs/resource-management/reachability.md:7`).
                let field_ty = if expr.is_some() && expr.index() < self.body.node_count() {
                    self.body.ty(expr).core
                } else {
                    TermId::ANY_TYPE
                };
                if !type_may_carry_view(self.pt.fcu, field_ty, &self.view_protocol_traits)
                    && !type_may_contain_closure(self.pt.fcu, field_ty, 0)
                {
                    if ty_is_concrete_nominal(self.pt.fcu, field_ty)
                        && deps.iter().any(|d| d.explicit_handle)
                    {
                        deps.retain(|d| d.explicit_handle);
                        return deps;
                    }
                    return DepSet::new();
                }
                let val_is_ptr = value.is_some()
                    && value.index() < self.body.node_count()
                    && type_is_pointer(self.pt.fcu, self.body.ty(value).core);
                for d in &mut deps {
                    d.field = d.field.project(&Projection::Field(index));
                    if !val_is_ptr {
                        // Issue 0178: reading a pointer/view value out of a by-value struct/tuple
                        // field (`pr.a` on `pr: Pair`) loads an indirect pointer value rather than
                        // taking the address of field slot `index`.
                        d.loaded_ptr = true;
                        d.field_aliased = true;
                    }
                }
                deps
            }

            ExprView::NamedField { value, .. } => self.eval_expr(state, value),

            ExprView::Closure {
                body,
                parameters,
                captures,
            } => {
                let mut cap_deps = DepSet::new();
                let mut closure_state = state.clone();
                closure_state.push_scope();
                let mut closure_inner_locals: SmallVec<[LocalIdx; 4]> = SmallVec::new();
                let mut closure_cap_nodes: SmallVec<[ResourceNodeId; 4]> = SmallVec::new();
                for cap in captures.iter() {
                    let d = self.eval_expr(state, cap.initializer);
                    for dep in &d {
                        if let Some(ResourceOrigin::Param(caller_src)) =
                            state.nodes.get(dep.node.0 as usize).map(|n| n.origin)
                            && let Some(c) = self.param_captured.get_mut(caller_src as usize)
                        {
                            *c = true;
                        }
                    }
                    union_deps(&mut cap_deps, &d);
                    // Bind the captured variable inside the closure body so deref writes
                    // through captured pointers (`st.* = p`) resolve to the outer storage
                    // they alias (Issue 0022 E22-C). Also record `cap.binding`'s own node
                    // so returning `cap.binding.ref` (`|| -> *i32 { x.ref }`) is rejected
                    // with E7306 (Issue 0101 Defect A)!
                    if let Some(slot_deps) = closure_state.local_deps.get_mut(cap.binding.index()) {
                        *slot_deps = d;
                    }
                    let cap_cb = self.callable_borrows_of_expr(state, cap.initializer);
                    if let Some(slot_cb) = closure_state
                        .local_callable_borrows
                        .get_mut(cap.binding.index())
                    {
                        *slot_cb = cap_cb;
                    }
                    let cap_invals = self.closure_invalidations_of_expr(state, cap.initializer);
                    if let Some(slot_ci) = closure_state
                        .local_closure_invalidations
                        .get_mut(cap.binding.index())
                    {
                        *slot_ci = cap_invals;
                    }
                    if let Some(&nid) = closure_state.local_nodes.get(cap.binding.index()) {
                        closure_cap_nodes.push(nid);
                    }
                    closure_inner_locals.push(cap.binding);
                }
                let mut closure_param_nodes: SmallVec<[ResourceNodeId; 4]> = SmallVec::new();
                let mut closure_param_nodes_indexed: SmallVec<[(u32, ResourceNodeId); 4]> =
                    SmallVec::new();
                for (pi, ploc) in parameters.iter().enumerate() {
                    closure_state.declare_local(ploc, expr);
                    closure_inner_locals.push(ploc);
                    let pty = self
                        .body
                        .locals
                        .get(ploc.index())
                        .map_or(TermId::VOID, |m| m.ty.core);
                    if type_may_carry_view(self.pt.fcu, pty, &self.view_protocol_traits)
                        || type_may_contain_closure(self.pt.fcu, pty, 0)
                    {
                        if let Some(&nid) = closure_state.local_nodes.get(ploc.index())
                            && let Some(node) = closure_state.nodes.get(nid.0 as usize)
                        {
                            let pdep = ViewDep {
                                node: nid,
                                generation: node.generation,
                                interior_generation: None,
                                nested: false,
                                rebind_generation: None,
                                layout_epoch: node.layout_epoch,
                                field: FootprintEntry::WHOLE_SLOT,
                                strength: DepStrength::Alive,
                                origin_expr: expr,
                                indirect_deref: false,
                                from_connect: false,
                                loaded_ptr: false,
                                field_aliased: false,
                                buffer_depth: 0,
                                abstract_view: None,
                                explicit_handle: false,
                            };
                            if let Some(slot_deps) = closure_state.local_deps.get_mut(ploc.index())
                            {
                                slot_deps.clear();
                                insert_dep(slot_deps, pdep);
                            }
                            closure_param_nodes.push(nid);
                            closure_param_nodes_indexed.push((pi as u32, nid));
                        }
                    }
                }
                let closure_pre_node_count = closure_state.nodes.len() as u32;
                let prev_sink = self.closure_return_sink.replace(DepSet::new());
                let prev_param_nodes = std::mem::replace(
                    &mut self.active_closure_param_nodes,
                    closure_param_nodes.iter().copied().collect(),
                );
                let prev_closure_escaped = self.closure_escaped_arg.replace(false);
                let prev_param_nodes_indexed = std::mem::replace(
                    &mut self.active_closure_param_nodes_indexed,
                    closure_param_nodes_indexed.clone(),
                );
                let prev_closure_effects = self.active_closure_effects.replace(Vec::new());
                let prev_fp_len = self.output.footprint.len();
                let prev_clears_no_sync = self.output.clears_no_sync;
                let prev_comp_susp: SmallVec<[bool; 4]> =
                    self.effect_comp_dep_sets.iter().map(|(_, s)| *s).collect();
                self.mark_comp_may_suspend();
                let clos_ret_deps = self.eval_expr(&mut closure_state, body);
                for ((_, s), &p) in self
                    .effect_comp_dep_sets
                    .iter_mut()
                    .zip(prev_comp_susp.iter())
                {
                    *s = p;
                }
                if !closure_state.diverged {
                    self.check_no_borrowing_callable_escape(
                        &closure_state,
                        body,
                        "a closure return value",
                    );
                }
                let closure_escaped = self.closure_escaped_arg.take().unwrap_or(false);
                self.closure_escaped_arg = prev_closure_escaped;
                self.active_closure_param_nodes = prev_param_nodes;
                self.active_closure_param_nodes_indexed = prev_param_nodes_indexed;
                let mut clos_effects = self.active_closure_effects.take().unwrap_or_default();
                self.active_closure_effects = prev_closure_effects;
                // Fold any system/external/sync footprints emitted during closure evaluation.
                if self.output.clears_no_sync
                    && !prev_clears_no_sync
                    && !clos_effects.contains(&CallEffectItem::System)
                {
                    clos_effects.push(CallEffectItem::System);
                }
                for fp in &self.output.footprint[prev_fp_len..] {
                    if fp.kind == FootprintKind::System
                        && !clos_effects.contains(&CallEffectItem::System)
                    {
                        clos_effects.push(CallEffectItem::System);
                    }
                }
                let early_ret_deps = self.closure_return_sink.take().unwrap_or_default();
                self.closure_return_sink = prev_sink;
                let mut all_clos_ret_deps = if !closure_state.diverged {
                    clos_ret_deps
                } else {
                    DepSet::new()
                };
                union_deps(&mut all_clos_ret_deps, &early_ret_deps);

                // Record which closure parameter indices are borrowed into the closure's return
                // value (Option (a) non-borrowing callable contract, Issue 0103).
                let mut borrowed_cb_params: SmallVec<[u32; 4]> = SmallVec::new();
                let clos_sig_ret_ty = extract_callable_ret_ty(
                    self.pt.fcu,
                    if expr.is_some() && expr.index() < self.body.tys.cores.len() {
                        self.body.tys.cores[expr.index()]
                    } else {
                        TermId::ANY_TYPE
                    },
                )
                .unwrap_or_else(|| {
                    if body.is_some() && body.index() < self.body.tys.cores.len() {
                        self.body.tys.cores[body.index()]
                    } else {
                        TermId::VOID
                    }
                });
                if type_may_carry_view(self.pt.fcu, clos_sig_ret_ty, &self.view_protocol_traits)
                    || type_may_contain_closure(self.pt.fcu, clos_sig_ret_ty, 0)
                {
                    for &(pi, pnid) in &closure_param_nodes_indexed {
                        let borrows_param = all_clos_ret_deps.iter().any(|dep| {
                            dep.node == pnid
                                && (!dep.indirect_deref || dep.interior_generation.is_some())
                        });
                        if borrows_param && !borrowed_cb_params.contains(&pi) {
                            borrowed_cb_params.push(pi);
                        }
                    }
                }
                if !borrowed_cb_params.is_empty() {
                    self.expr_callable_borrows.insert(expr, borrowed_cb_params);
                } else if !closure_escaped {
                    self.expr_nonescaping_args.insert(expr);
                }

                // Issue 0049 Defect B (and general closure soundness): reject returning a pointer
                // or view to a local variable declared inside the closure / async task thunk,
                // since its stack frame is destroyed upon returning.
                if body.is_some() && body.index() < self.body.tys.cores.len() {
                    let body_ret_ty = clos_sig_ret_ty;
                    if type_may_carry_view(self.pt.fcu, body_ret_ty, &self.view_protocol_traits)
                        || type_may_contain_closure(self.pt.fcu, body_ret_ty, 0)
                    {
                        for dep in &all_clos_ret_deps {
                            if closure_param_nodes.contains(&dep.node) {
                                continue;
                            }
                            let is_clos_local = dep.node.0 >= closure_pre_node_count
                                || closure_cap_nodes.contains(&dep.node)
                                || closure_state
                                    .nodes
                                    .get(dep.node.0 as usize)
                                    .is_some_and(|n| matches!(n.alive, AliveState::Dead { .. }));
                            if is_clos_local
                                && closure_state
                                    .nodes
                                    .get(dep.node.0 as usize)
                                    .is_some_and(|n| {
                                        matches!(
                                            n.origin,
                                            ResourceOrigin::Local(_) | ResourceOrigin::Temporary(_)
                                        )
                                    })
                                && self.try_mark_reported(
                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                    body,
                                    dep.node.0,
                                )
                            {
                                let target_desc = closure_state
                                    .nodes
                                    .get(dep.node.0 as usize)
                                    .map(|n| self.describe_resource(n.origin))
                                    .unwrap_or_else(|| "closure-local storage".to_string());
                                self.emit_error_with_notes(
                                    body,
                                    None,
                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                    format!(
                                        "cannot return pointer or view to {target_desc} declared inside closure or async task: stack frame does not outlive the invocation"
                                    ),
                                    Vec::new(),
                                );
                            }
                        }
                    }
                }
                // Reject storing any closure parameter or closure-local address into captured
                // outer storage (`|p: *Boxed| { st.* = p; }`, `opt.inspect(|p| { sp.* = p; })`;
                // Issue 0022 E22-C): closure parameters do not outlive the captured environment!
                let param_and_env = ((self.body.header.param_count as usize)
                    + (self.body.header.env_param_count as usize))
                    .min(self.body.locals.len());
                let mut any_param_escaped_outer = false;
                for (loc_idx, after_deps) in closure_state.local_deps.iter().enumerate() {
                    let outer_loc = LocalIdx::new(loc_idx as u32);
                    if closure_inner_locals.contains(&outer_loc) {
                        continue;
                    }
                    let is_outer = loc_idx < param_and_env
                        || state.scopes.iter().any(|f| f.contains(&outer_loc));
                    if !is_outer {
                        continue;
                    }
                    let before_deps = state.local_deps.get(loc_idx);
                    for dep in after_deps {
                        let is_closure_param = closure_param_nodes.contains(&dep.node);
                        let is_closure_local_dead = closure_state
                            .nodes
                            .get(dep.node.0 as usize)
                            .is_some_and(|n| {
                                matches!(n.alive, AliveState::Dead { .. })
                                    && state
                                        .nodes
                                        .get(dep.node.0 as usize)
                                        .is_none_or(|pn| pn.alive == AliveState::Alive)
                            });
                        let already_before =
                            before_deps.is_some_and(|bd| bd.iter().any(|b| b.node == dep.node));
                        if (is_closure_param || is_closure_local_dead) && !already_before {
                            if is_closure_param {
                                any_param_escaped_outer = true;
                                if let Some(&(pi, _)) = closure_param_nodes_indexed
                                    .iter()
                                    .find(|&&(_, pnid)| pnid == dep.node)
                                {
                                    let conn = CallEffectItem::Connect {
                                        src: ViewTerm::param(pi),
                                        dst: ViewTerm::Root(MemoryRootKind::External),
                                    };
                                    if !clos_effects.contains(&conn) {
                                        clos_effects.push(conn);
                                    }
                                }
                            }
                            if self.try_mark_reported(
                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                expr,
                                dep.node.0,
                            ) {
                                let dst_desc =
                                    self.describe_resource(ResourceOrigin::Local(outer_loc));
                                let mut notes = Vec::new();
                                self.push_help(
                                    &mut notes,
                                    format!(
                                        "help: extract an owned value from the closure parameter instead of storing a borrowed pointer into captured {dst_desc}"
                                    ),
                                );
                                self.emit_error_with_notes(
                                    body,
                                    None,
                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                    format!(
                                        "cannot store closure parameter or local view into captured outer {dst_desc}: borrowed view does not outlive the closure call"
                                    ),
                                    notes,
                                );
                            }
                        }
                    }
                }
                // Build and publish HO-DOSL `CallSpec` for this closure expression.
                let mut ret_view_terms: Vec<ViewTerm> = Vec::new();
                let mut ret_outer_deps = DepSet::new();
                if type_may_carry_view(self.pt.fcu, clos_sig_ret_ty, &self.view_protocol_traits)
                    || type_may_contain_closure(self.pt.fcu, clos_sig_ret_ty, 0)
                {
                    for dep in &all_clos_ret_deps {
                        if let Some(&(pi, _)) = closure_param_nodes_indexed
                            .iter()
                            .find(|&&(_, pnid)| pnid == dep.node)
                        {
                            ret_view_terms.push(ViewTerm::param(pi));
                        } else if dep.node.0 < closure_pre_node_count
                            && !closure_cap_nodes.contains(&dep.node)
                        {
                            insert_dep(&mut ret_outer_deps, dep.clone());
                            if let Some(node) = closure_state.nodes.get(dep.node.0 as usize) {
                                ret_view_terms.push(Self::view_term_for_origin(node.origin));
                            }
                        }
                    }
                }
                let captures_all_copy = captures.iter().all(|cap| {
                    let cty = self
                        .body
                        .locals
                        .get(cap.binding.index())
                        .map_or(TermId::VOID, |m| m.ty.core);
                    crate::affine_cleanup::is_copy_with_proven_rigids(
                        self.pt,
                        cty,
                        self.provider,
                        &self.proven_copy_rigids,
                        0,
                    )
                });
                let any_param_returned = ret_view_terms
                    .iter()
                    .any(|t| matches!(t, ViewTerm::Reach(ViewSlot::Param(_))));
                let immortal_reach = cap_deps.iter().all(|d| {
                    state.nodes.get(d.node.0 as usize).is_some_and(|n| {
                        self.view_rel
                            .entails_immortal(&Self::view_term_for_origin(n.origin))
                    })
                });
                let clos_spec = CallSpec {
                    mode: if captures_all_copy {
                        CallMode::Repeatable
                    } else {
                        CallMode::Once
                    },
                    returns_only: !closure_escaped && !any_param_escaped_outer,
                    nonescaping_args: !closure_escaped
                        && !any_param_escaped_outer
                        && !any_param_returned,
                    immortal_reach,
                    required_caps: SmallVec::new(),
                    outcomes: clos_effects,
                    ret_view: ViewTerm::union(ret_view_terms),
                    is_known: true,
                };
                self.closure_call_specs.insert(expr, clos_spec);
                if !ret_outer_deps.is_empty() {
                    self.closure_ret_outer_deps.insert(expr, ret_outer_deps);
                }
                self.exit_top_scope_with_dropck(&mut closure_state, body);
                // Issue 0282: record exact captured-resource invalidations (whole/interior/layout)
                // performed by this closure body so any non-pure HOF receiving it invalidates
                // affected outer views precisely with zero false positives for read-only closures.
                let mut clos_invals: SmallVec<[(ResourceNodeId, ArmInvalidationKind); 4]> =
                    SmallVec::new();
                for (ni, (before, after)) in state
                    .nodes
                    .iter()
                    .zip(closure_state.nodes.iter())
                    .enumerate()
                {
                    let nid = ResourceNodeId(ni as u32);
                    if after.generation != before.generation {
                        clos_invals.push((nid, ArmInvalidationKind::Whole));
                    } else if after.interior_generation != before.interior_generation {
                        clos_invals.push((nid, ArmInvalidationKind::Interior));
                    }
                    if after.layout_epoch != before.layout_epoch {
                        clos_invals.push((nid, ArmInvalidationKind::Layout));
                    }
                }
                self.expr_closure_invalidations.insert(expr, clos_invals);
                cap_deps
            }

            ExprView::UnaryConv { operand: e, .. } => {
                let mut deps = self.eval_expr(state, e);
                if self.value_receiver && self.body.ty(e).core != self.body.ty(expr).core {
                    // A reinterpreted address no longer proves a typed subobject.
                    for dep in &mut deps {
                        dep.indirect_deref = true;
                    }
                }
                deps
            }

            ExprView::DynCast {
                value: e,
                by_pointer,
                env_arguments,
                ..
            } => {
                let mut deps = self.eval_expr(state, e);
                for ea in env_arguments.iter() {
                    let edeps = self.eval_expr(state, ea);
                    union_deps(&mut deps, &edeps);
                }
                if self.value_receiver && self.body.ty(e).core != self.body.ty(expr).core {
                    // A reinterpreted address no longer proves a typed subobject.
                    for dep in &mut deps {
                        dep.indirect_deref = true;
                    }
                }
                // Issue 0061: by-value `x.dyn(Trait)` (`by_pointer == false`) packs a stack-allocated
                // `dyn_box` slot whose lifetime is bounded by the enclosing lexical block/loop
                // iteration, so it cannot escape the function or outlive a loop iteration (`E7306`).
                if !by_pointer {
                    let nid = state.alloc_scoped_stack_node(expr);
                    insert_dep(
                        &mut deps,
                        ViewDep {
                            node: nid,
                            generation: 0,
                            interior_generation: None,
                            nested: false,
                            rebind_generation: None,
                            layout_epoch: 0,
                            field: FootprintEntry::WHOLE_SLOT,
                            strength: DepStrength::Alive,
                            origin_expr: expr,
                            indirect_deref: false,
                            from_connect: false,
                            loaded_ptr: false,
                            field_aliased: false,
                            buffer_depth: 0,
                            abstract_view: None,
                            explicit_handle: false,
                        },
                    );
                    self.record_comp_deps(&deps);
                }
                deps
            }

            // ── Arithmetic, Logic, BitVec & Misc ────────────────────────────
            ExprView::IntNeg(e)
            | ExprView::FloatNeg(e)
            | ExprView::Not(e)
            | ExprView::BitSlice { value: e, .. }
            | ExprView::Predicate { condition: e, .. } => {
                self.eval_expr(state, e);
                DepSet::new()
            }

            ExprView::TextQuery { subject: e, .. } => {
                // Issue 0082: reading `str` metadata/content (`.len()`, byte/char queries)
                // accesses the backing buffer; validate view liveness/generation (E7302).
                let sub_deps = self.eval_expr(state, e);
                for dep in &sub_deps {
                    self.check_dep_valid(state, dep, expr);
                }
                DepSet::new()
            }

            ExprView::And(left, right) | ExprView::Or(left, right) => {
                // Issue 0077: short-circuit `and`/`or` executes `right` conditionally; never leak
                // `rhs_state.diverged = true` onto `state` or let a conditional strong update in
                // `right` erase pre-existing dependencies in `state`!
                self.eval_expr(state, left);
                if !state.diverged {
                    let mut rhs_state = state.clone();
                    self.eval_expr(&mut rhs_state, right);
                    if !rhs_state.diverged {
                        state.join_from(&rhs_state);
                    }
                }
                DepSet::new()
            }

            ExprView::FloatBinary { left, right, .. }
            | ExprView::BitEq(left, right)
            | ExprView::BitIndex(left, right)
            | ExprView::BitConcat(left, right) => {
                self.eval_expr(state, left);
                self.eval_expr(state, right);
                DepSet::new()
            }

            ExprView::IntBinary { left, right, .. }
            | ExprView::ScalarEq(left, right)
            | ExprView::TemplateEq(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right) => {
                // Issue 0082: `str` comparisons read the backing UTF-8 buffer of each `str`
                // operand; validate carried dependencies so invalidated `String.as_str()` views
                // fail with E7302 instead of silently comparing freed bytes.
                let l_deps = self.eval_expr(state, left);
                let r_deps = self.eval_expr(state, right);
                let l_is_str = left.is_some()
                    && left.index() < self.body.node_count()
                    && matches!(
                        self.pt.fcu.pool.view(self.body.ty(left).core),
                        semantic_pool::TermData::Primitive(semantic_pool::Primitive::Str)
                    );
                let r_is_str = right.is_some()
                    && right.index() < self.body.node_count()
                    && matches!(
                        self.pt.fcu.pool.view(self.body.ty(right).core),
                        semantic_pool::TermData::Primitive(semantic_pool::Primitive::Str)
                    );
                if l_is_str {
                    for dep in &l_deps {
                        self.check_dep_valid(state, dep, expr);
                    }
                }
                if r_is_str {
                    for dep in &r_deps {
                        self.check_dep_valid(state, dep, expr);
                    }
                }
                DepSet::new()
            }

            ExprView::BitWindow { value, start, end } => {
                self.eval_expr(state, value);
                self.eval_expr(state, start);
                self.eval_expr(state, end);
                DepSet::new()
            }

            ExprView::BitAssign { place, value, .. } => {
                self.eval_expr(state, value);
                self.record_comp_local_node(state, place.root, expr);
                DepSet::new()
            }

            ExprView::BitUpdate {
                place,
                value,
                selections,
                ..
            } => {
                self.eval_expr(state, value);
                for operand in selections.operands() {
                    self.eval_expr(state, operand);
                }
                self.record_comp_local_node(state, place.root, expr);
                DepSet::new()
            }

            ExprView::BitWritePtr {
                pointer,
                value,
                selections,
            } => {
                let ptr_deps = self.eval_expr(state, pointer);
                self.eval_expr(state, value);
                for operand in selections.operands() {
                    self.eval_expr(state, operand);
                }
                for dep in &ptr_deps {
                    self.check_dep_valid(state, dep, expr);
                    self.record_access_for_dep(state, dep, FootprintKind::Read, expr);
                    self.record_access_for_dep(state, dep, FootprintKind::Write, expr);
                    // Issue 0087: reject unsynchronized pointer writes to captured outer storage
                    // inside an `async effect` handler arm (`async-algebraic-effect.md:45`).
                    if self.unsafe_depth == 0
                        && let Some((outer_limit, depth, op_decl)) =
                            self.async_arm_outer_write_limit
                        && Self::is_outer_resource(state, dep.node, outer_limit, depth)
                        && self.try_mark_reported(
                            diag_code::MUTABLE_BORROW_CONFLICT,
                            expr,
                            dep.node.0,
                        )
                    {
                        let op_name = self.decl_short_name(op_decl);
                        let target_desc = state
                            .nodes
                            .get(dep.node.0 as usize)
                            .map(|n| self.describe_resource(n.origin))
                            .unwrap_or_else(|| "captured storage".to_string());
                        self.emit_error_with_notes(
                            expr,
                            None,
                            diag_code::MUTABLE_BORROW_CONFLICT,
                            format!(
                                "cannot perform unsynchronized write to captured outer {target_desc} inside async effect `{op_name}` handler arm: concurrent subtasks may race on writes"
                            ),
                            Vec::new(),
                        );
                    }
                }
                DepSet::new()
            }

            // ── Comptime / Reflection / Type-level / CMTT expressions (no runtime memory effects) ──
            ExprView::ComptimeFnInstance { .. }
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
            | ExprView::TupleAppend { .. }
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
            | ExprView::CompileError(_)
            | ExprView::EmitDiagnostic(_)
            | ExprView::BuildNominal { .. }
            | ExprView::PublishLocalDef { .. }
            | ExprView::QuoteExpr { .. }
            | ExprView::SpliceExpr { .. } => DepSet::new(),
        };
        // Propagate any local runtime-dependent `TypeRef.env` atoms (e.g. `Res<e.ref>`)
        // onto value-producing expressions so escaping a `quote`-dependent value past its
        // local environment's scope is caught at use, drop, and return (Issue 0023).
        let mut out = out;
        if expr.is_some() && expr.index() < self.body.tys.envs.len() {
            let env_id = self.body.tys.envs[expr.index()];
            if env_id != semantic_pool::RuntimeEnvId::EMPTY
                && self
                    .pt
                    .fcu
                    .pool
                    .env_flags(env_id)
                    .contains(semantic_pool::RuntimeEnvFlags::HAS_LOCAL)
            {
                self.collect_runtime_env_deps(state, env_id, expr, &mut out);
            }
        }
        // Any diverging (`NoReturn` / `TermId::NEVER`) expression terminates the current path
        // so `let ... else { fail() }` never merges the diverging branch back into subsequent
        // live view-borrow state (Issue 0005 #4).
        if self.body.ty(expr).core == TermId::NEVER {
            state.diverged = true;
        }
        out
    }

    fn apply_atomic_mem_effect(
        &mut self,
        state: &mut TwoGraphState,
        kind: AtomicMemoryEffectKind,
        view_deps: &[ViewDep],
        target_deps: &[ViewDep],
        expr: ExprId,
    ) {
        match kind {
            AtomicMemoryEffectKind::Empty => {}
            AtomicMemoryEffectKind::System => {
                self.record_footprint_guarded(
                    FootprintEntry {
                        kind: FootprintKind::System,
                        root_kind: FootprintRootKind::RootRegion,
                        slot: MemoryRootKind::External as u32,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    },
                    &state.path_facts,
                    FootprintSite {
                        expr,
                        ..Default::default()
                    },
                );
            }
            AtomicMemoryEffectKind::Read => {
                for dep in view_deps {
                    self.check_dep_valid(state, dep, expr);
                    self.record_access_for_dep(state, dep, FootprintKind::Read, expr);
                }
            }
            AtomicMemoryEffectKind::Write => {
                for dep in view_deps {
                    self.check_dep_valid(state, dep, expr);
                    self.record_access_for_dep(state, dep, FootprintKind::Write, expr);
                    let is_enum = state
                        .nodes
                        .get(dep.node.0 as usize)
                        .is_some_and(|n| n.is_enum);
                    if is_enum
                        && dep.strength != DepStrength::LayoutStable
                        && dep.field == FootprintEntry::WHOLE_SLOT
                    {
                        state.invalidate_layout(dep.node, expr);
                    }
                }
            }
            AtomicMemoryEffectKind::Kill => {
                for dep in view_deps {
                    self.check_dep_valid(state, dep, expr);
                    self.record_access_for_dep(state, dep, FootprintKind::Kill, expr);
                    state.kill_node(dep.node, expr, KillReason::ExplicitKill);
                }
            }
            AtomicMemoryEffectKind::Move => {
                for dep in view_deps {
                    self.record_access_for_dep(state, dep, FootprintKind::Move, expr);
                }
            }
            AtomicMemoryEffectKind::Connect => {
                for src in view_deps {
                    for dst in target_deps {
                        if let Some(snode) = state.nodes.get(src.node.0 as usize) {
                            if let ResourceOrigin::Param(s_idx) = snode.origin {
                                let dst_slot =
                                    match state.nodes.get(dst.node.0 as usize).map(|n| n.origin) {
                                        Some(ResourceOrigin::Param(d_idx)) => {
                                            Projection::ConnectTarget(d_idx)
                                        }
                                        _ => FootprintEntry::WHOLE_SLOT,
                                    };
                                self.record_footprint_guarded(
                                    FootprintEntry {
                                        kind: FootprintKind::Connect,
                                        root_kind: FootprintRootKind::Param,
                                        slot: s_idx,
                                        field_or_target: dst_slot,
                                    },
                                    &state.path_facts,
                                    FootprintSite {
                                        expr,
                                        ..Default::default()
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn rigid_env_slot(&self, decl: DeclId) -> Option<u32> {
        self.rigid_env_slot_for(self.body.header.decl, decl)
    }

    fn rigid_env_slot_for(&self, owner: DeclId, decl: DeclId) -> Option<u32> {
        let sig = self.pt.fcu.decls.sigs.get(owner.0)?;
        fcu_tyres::decode_param_decls(&self.pt.fcu.pool, sig.type_params)
            .iter()
            .enumerate()
            .filter(|(_, p)| p.sort == fcu::Sort::Runtime)
            .position(|(i, _)| decl == fcu::runtime_env::clause_rigid(owner, i))
            .map(|slot| slot as u32)
    }

    // The open definition has symbolic quote parameters. Callee holes can
    // be numbered from zero again, so recover their identities by matching
    // the declared domain against the argument carrying the dependency.
    fn carried_rigid_slot(
        &self,
        owner: DeclId,
        formal: TermId,
        actual: TermId,
        index: usize,
    ) -> Option<u32> {
        use semantic_pool::TermData::*;
        let pool = &self.pt.fcu.pool;
        match (pool.view(formal), pool.view(actual)) {
            (
                Bound {
                    depth: 0 | 1,
                    index: i,
                    ..
                },
                Rigid {
                    decl,
                    sort: fcu::Sort::Runtime,
                },
            ) if i as usize == index => self.rigid_env_slot_for(owner, decl),
            (Pointer(a), Pointer(b)) | (Lift(a), Lift(b)) | (Optional(a), Optional(b)) => {
                self.carried_rigid_slot(owner, a, b, index)
            }
            (Nominal { decl: a, args: x }, Nominal { decl: b, args: y }) if a == b => x
                .iter()
                .zip(y.iter())
                .find_map(|(&t, &v)| self.carried_rigid_slot(owner, t, v, index)),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    // Compare the callable and each formal in order. Never treat an
    // unrepresentable argument (including the sentinel) as a wildcard.
    fn projected_invocation(&self, state: &TwoGraphState, callee: ExprId, args: &[ExprId]) -> bool {
        let Some(sig) = self.pt.fcu.decls.sigs.get(self.body.header.decl.0) else {
            return false;
        };
        let ExprView::Local(cb) = self.body.expr_view(callee) else {
            return false;
        };
        let words = self.pt.fcu.pool.extra_slice(sig.result_guarantees);
        SignatureGuarantee::decode(words).any(|g| {
            let SignatureGuarantee::CallOutcomesParam(slot, formals) = g else {
                return false;
            };
            cb.0 == slot
                && formals.len() == args.len()
                && args.iter().zip(formals).all(|(&expr, &expected)| {
                    if expected == u32::MAX || expr.is_none() {
                        return false;
                    }
                    let ExprView::Local(local) = self.body.expr_view(expr) else {
                        return false;
                    };
                    if local.0 < self.body.header.param_count as u32 {
                        return local.0 == expected;
                    }
                    state.local_deps.get(local.index()).is_some_and(|deps| {
                        !deps.is_empty()
                            && deps.iter().all(|d| {
                                matches!(
                            state.nodes.get(d.node.0 as usize).map(|n| n.origin),
                            Some(ResourceOrigin::Param(p)) if p == expected)
                            })
                    })
                })
        })
    }

    fn eval_call(
        &mut self,
        state: &mut TwoGraphState,
        call_expr: ExprId,
        callee_expr: ExprId,
        arg_deps: &[DepSet],
        arg_exprs: &[ExprId],
        env_deps: &[DepSet],
        env_arg_exprs: &[ExprId],
    ) -> DepSet {
        if !self.effect_comp_borrowed.is_empty() {
            for deps in arg_deps {
                for dep in deps {
                    for set in &mut self.effect_comp_borrowed {
                        set.insert(dep.node);
                    }
                }
            }
        }
        if !self.effect_comp_dep_sets.is_empty() {
            for deps in arg_deps {
                self.record_comp_deps(deps);
            }
            for deps in env_deps {
                self.record_comp_deps(deps);
            }
        }
        let Some(callee_decl) = extract_direct_callee_decl(self.body, callee_expr) else {
            // Indirect / closure function-value call: inspect static function type!
            // A value typed `pure fn(...) -> ...` is statically guaranteed pure (no `system()`,
            // no global writes — at most `ArgMemRead` / `P4` over its pointer/view arguments).
            let projected =
                callee_expr.is_some() && self.projected_invocation(state, callee_expr, arg_exprs);
            let callee_deps = self.eval_expr(state, callee_expr);
            if !self.effect_comp_borrowed.is_empty() {
                for dep in &callee_deps {
                    for set in &mut self.effect_comp_borrowed {
                        set.insert(dep.node);
                    }
                }
            }
            if !callee_deps.is_empty() {
                self.record_comp_deps(&callee_deps);
            }
            // Validate all captured views held by the closure / indirect callee (`Alive` & `LayoutStable`).
            for dep in &callee_deps {
                self.check_dep_valid(state, dep, call_expr);
            }
            // Validate all argument views passed into the indirect/closure call.
            for deps in arg_deps {
                for dep in deps {
                    self.check_dep_valid(state, dep, call_expr);
                }
            }
            let callee_ty =
                if callee_expr.is_some() && callee_expr.index() < self.body.tys.cores.len() {
                    self.body.tys.cores[callee_expr.index()]
                } else {
                    TermId::ANY_TYPE
                };
            let is_pure_callee = is_pure_callable_type(self.pt.fcu, callee_ty);
            self.output.has_dynamic_call = true;
            self.output.clears_terminates = true;
            self.output.clears_no_trap = true;
            self.output.callee_stack_bound = StackBoundKind::Unbounded;
            // Issue 0162: an indirect `fn` pointer or `%c fn` closure call receiving a pointer
            // parameter (directly or via a local view carrier) may read through it even when
            // `pure`, and may read, write, or capture it when impure. Never emit false LLVM
            // `ptr readonly` / `ptr writeonly` / `captures(none)`!
            for deps in std::iter::once(&callee_deps)
                .chain(arg_deps.iter())
                .chain(env_deps.iter())
            {
                for dep in deps {
                    let Some(node) = state.nodes.get(dep.node.0 as usize) else {
                        continue;
                    };
                    match node.origin {
                        ResourceOrigin::Param(p_slot) => {
                            if let Some(rd) = self.param_read.get_mut(p_slot as usize) {
                                *rd = true;
                            }
                            if !is_pure_callee {
                                if let Some(wr) = self.param_written.get_mut(p_slot as usize) {
                                    *wr = true;
                                }
                                if let Some(cap) = self.param_captured.get_mut(p_slot as usize) {
                                    *cap = true;
                                }
                            }
                        }
                        ResourceOrigin::Local(loc) => {
                            if let Some(carried) = state.local_deps.get(loc.index()) {
                                for cdep in carried {
                                    if let Some(ResourceOrigin::Param(p_slot)) =
                                        state.nodes.get(cdep.node.0 as usize).map(|n| n.origin)
                                    {
                                        if let Some(rd) = self.param_read.get_mut(p_slot as usize) {
                                            *rd = true;
                                        }
                                        if !is_pure_callee {
                                            if let Some(wr) =
                                                self.param_written.get_mut(p_slot as usize)
                                            {
                                                *wr = true;
                                            }
                                            if let Some(cap) =
                                                self.param_captured.get_mut(p_slot as usize)
                                            {
                                                *cap = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            if is_pure_callee {
                let has_arg_views = arg_deps.iter().any(|d| !d.is_empty());
                let mem = if has_arg_views {
                    MemoryEffect::ArgMemRead
                } else {
                    MemoryEffect::None
                };
                self.output.memory_effect = join_memory_effect(self.output.memory_effect, mem);
                self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P4);
            } else {
                self.output.memory_effect = MemoryEffect::Unknown;
                self.output.purity_tier = PurityTier::P0;
                if self.impure_call_site.is_none() {
                    self.impure_call_site = Some((call_expr, None));
                }
                // Conservative memory-effect upper bound for unannotated impure indirect calls
                // (`docs/resource-management/memory-effects.md`):
                // 1. Any mutable pointer argument may be mutated/reallocated (and may alias other
                //    unseparated pointer parameters).
                // 2. Any resource captured by a local closure (`callee_deps`) may be mutated/reallocated.
                // 3. Any `GlobalStatic` may be mutated/reallocated.
                // 4. An opaque impure closure (`%c fn(...)`) may hold captured pointers aliasing
                //    any external `Param` passed into this function.
                let mut writes = CallWrites::default();
                for (ai, deps) in arg_deps.iter().enumerate() {
                    let arg_ty = arg_exprs
                        .get(ai)
                        .and_then(|&ae| {
                            (ae.is_some() && ae.index() < self.body.node_count())
                                .then(|| self.body.ty(ae).core)
                        })
                        .unwrap_or(TermId::ANY_TYPE);
                    if !type_may_mutate_via_arg(self.pt.fcu, arg_ty, 0, &self.view_protocol_traits)
                    {
                        continue;
                    }
                    let arg_may_own_interior_buffer = match self.pt.fcu.pool.view(arg_ty) {
                        semantic_pool::TermData::Pointer(pointee) => {
                            (!crate::affine_cleanup::is_copy_with_proven_rigids(
                                self.pt,
                                pointee,
                                self.provider,
                                &self.proven_copy_rigids,
                                0,
                            ) && (self.provider.needs_drop_type(self.pt, pointee)
                                || type_may_own_drop_resource(self.pt.fcu, pointee, 0)))
                                || type_is_enum(self.pt.fcu, pointee)
                        }
                        _ => {
                            (!crate::affine_cleanup::is_copy_with_proven_rigids(
                                self.pt,
                                arg_ty,
                                self.provider,
                                &self.proven_copy_rigids,
                                0,
                            ) && (self.provider.needs_drop_type(self.pt, arg_ty)
                                || type_may_own_drop_resource(self.pt.fcu, arg_ty, 0)))
                                || type_is_enum(self.pt.fcu, arg_ty)
                        }
                    };
                    for adep in deps {
                        writes.opaque_arg(adep);
                        // An opaque call's conservative clobber set is not
                        // evidence of an actual store. The contract of an
                        // unsafe function pointer may specify a read-only
                        // input. Keep the clobber for flow analysis.
                        let is_read_only_global = match state.nodes[adep.node.0 as usize].origin {
                            ResourceOrigin::Constant => true,
                            ResourceOrigin::GlobalStatic(decl) => {
                                self.classify_static_read(decl) == StaticReadKind::Immutable
                            }
                            _ => false,
                        };
                        if is_read_only_global
                            && crate::provider::inspect_fn_signature(self.pt.fcu, callee_ty).4
                        {
                            continue;
                        }
                        // An opaque call may replace owned storage (#0128). Preserve the
                        // direct inline argument path in the exported footprint, just as
                        // for a known callee. Loaded targets can alias sibling fields.
                        if !projected && arg_may_own_interior_buffer {
                            let target =
                                if adep.loaded_ptr || adep.field_aliased || adep.indirect_deref {
                                    INTERIOR_SUBVIEW_FIELD
                                } else {
                                    adep.field.with_interior()
                                };
                            self.record_access_for_dep_with_field(
                                state,
                                adep,
                                FootprintKind::Kill,
                                target,
                                call_expr,
                                None,
                            );
                        }
                        // A possible interior kill does not subsume a write
                        // to the tagged storage in the caller.
                        if !projected {
                            self.record_access_for_dep(
                                state,
                                adep,
                                FootprintKind::Write,
                                call_expr,
                            );
                        }
                        if let Some(ResourceOrigin::Param(p_slot)) =
                            state.nodes.get(adep.node.0 as usize).map(|n| n.origin)
                        {
                            let p_ty = self
                                .body
                                .locals
                                .get(p_slot as usize)
                                .map_or(TermId::ANY_TYPE, |m| m.ty.core);
                            for (ni, other_node) in state.nodes.iter().enumerate() {
                                let ResourceOrigin::Param(q_slot) = other_node.origin else {
                                    continue;
                                };
                                if q_slot == p_slot {
                                    continue;
                                }
                                let is_sep = SeparatedPair::canonical(p_slot as u16, q_slot as u16)
                                    .is_some_and(|pair| {
                                        self.assumed_separated.contains(&pair)
                                            || self.output.separated_pairs.contains(&pair)
                                    });
                                if is_sep {
                                    continue;
                                }
                                let q_ty = self
                                    .body
                                    .locals
                                    .get(q_slot as usize)
                                    .map_or(TermId::ANY_TYPE, |m| m.ty.core);
                                if pointer_params_may_alias(self.pt.fcu, p_ty, q_ty) {
                                    let q_nid = ResourceNodeId(ni as u32);
                                    writes.unknown_alias(q_nid);
                                }
                            }
                        }
                    }
                }
                for cdep in &callee_deps {
                    // Issue 0103: calling an opaque closure parameter (`f: %c fn(usize) -> T` in
                    // `Array.from_fn`) or a closure moved out of an owned by-value adapter struct
                    // (`TakeWhileIterator`, `FilterIterator`, `MapIterator`, `SuccessorsIter`, etc.)
                    // does not reallocate or kill that non-mutable `Param`'s own storage; skip
                    // bumping `interior_generation` on a callable or non-mutably-aliasing `Param`
                    // node while still invalidating any captured `Local` or mutable pointer `Param`.
                    let skip_param_inval = state
                        .nodes
                        .get(cdep.node.0 as usize)
                        .and_then(|n| match n.origin {
                            ResourceOrigin::Param(p_slot) => {
                                self.body.locals.get(p_slot as usize).map(|m| {
                                    is_callable_param_ty(self.pt.fcu, m.ty.core)
                                        || !type_may_mutate_via_arg(
                                            self.pt.fcu,
                                            m.ty.core,
                                            0,
                                            &self.view_protocol_traits,
                                        )
                                })
                            }
                            _ => None,
                        })
                        .unwrap_or(false);
                    if !skip_param_inval {
                        writes.opaque_arg(cdep);
                    }
                }
                let may_have_env = callable_may_have_closure_env(self.pt.fcu, callee_ty);
                for (ni, node) in state.nodes.iter().enumerate() {
                    let should_inval = match node.origin {
                        ResourceOrigin::GlobalStatic(_) => true,
                        ResourceOrigin::Param(p_slot) if may_have_env => {
                            // Any non-callable pointer parameter or by-value struct/aggregate
                            // holding a pointer can be aliased by an opaque closure's captured
                            // environment. Callable parameters (`%c fn(...)`) are not reallocatable
                            // containers of themselves.
                            let p_ty = self
                                .body
                                .locals
                                .get(p_slot as usize)
                                .map_or(TermId::ANY_TYPE, |m| m.ty.core);
                            !is_callable_param_ty(self.pt.fcu, p_ty)
                                && type_may_mutate_via_arg(
                                    self.pt.fcu,
                                    p_ty,
                                    0,
                                    &self.view_protocol_traits,
                                )
                        }
                        _ => false,
                    };
                    if should_inval {
                        let nid = ResourceNodeId(ni as u32);
                        writes.unknown_alias(nid);
                    }
                }
                writes.apply_layouts(state, call_expr);
                for &nid in &writes.owners {
                    state.bump_interior_generation(nid, call_expr);
                }
            }
            self.output.callsite_behaviors.push(CallsiteBehaviorEntry {
                expr_id: call_expr.0,
                flags: CallsiteBehaviorFlags::INDIRECT_OR_DYN,
                target_id: u32::MAX,
            });
            // If an indirect/closure call returns a view- or closure-carrying type,
            // conservatively propagate captured and argument view provenance so a closure
            // cannot launder a local pointer past its scope (Issue 0022). Refresh each
            // carried dep's generation/epoch to the post-call state of any still-alive
            // node since the returned value is produced *after* the call completes.
            let call_ret_ty = self.body.ty(call_expr).core;
            if type_may_carry_view(self.pt.fcu, call_ret_ty, &self.view_protocol_traits)
                || type_may_contain_closure(self.pt.fcu, call_ret_ty, 0)
            {
                let callee_known_borrows = self.callable_borrows_of_expr(state, callee_expr);
                let callee_param_tys = extract_callable_param_tys(self.pt.fcu, callee_ty);
                let ret_is_concrete_view = type_can_hold_concrete_pointer_or_view(
                    self.pt.fcu,
                    call_ret_ty,
                    0,
                    &self.view_protocol_traits,
                );
                let mut ret_deps = callee_deps;
                let mut ptr_arg_nodes: SmallVec<[ResourceNodeId; 4]> = SmallVec::new();
                for (ai, deps) in arg_deps.iter().enumerate() {
                    let arg_ty = arg_exprs
                        .get(ai)
                        .and_then(|&ae| {
                            (ae.is_some() && ae.index() < self.body.node_count())
                                .then(|| self.body.ty(ae).core)
                        })
                        .unwrap_or(TermId::ANY_TYPE);
                    let declared_param_ty = callee_param_tys
                        .as_ref()
                        .and_then(|ps| ps.get(ai).copied())
                        .unwrap_or(arg_ty);
                    // Option (a) non-borrowing callable contract (Issue 0103):
                    // An unannotated opaque callable parameter `f: %c fn(*T) -> R` promises NOT to
                    // return a view derived from its pointer parameter (enforced at every call site
                    // passing a closure/fn-ptr to such a callback!). Only omit `arg_deps[ai]` when
                    // the callable is opaque (not a known local borrowing closure), the parameter
                    // is a borrowed pointer (`*T`), and the return type is generic (`R` / `?R` /
                    // `!E R`) rather than a concrete pointer/view (`0101` Defect B).
                    let callee_is_confined = self.is_expr_nonescaping_args(state, callee_expr);
                    let callee_borrows_this_arg = callee_known_borrows.contains(&(ai as u32));
                    let is_unannotated_scoped_ptr_param = callee_is_confined
                        || (!callee_borrows_this_arg
                            && type_is_pointer(self.pt.fcu, declared_param_ty)
                            && !ret_is_concrete_view);
                    if !is_unannotated_scoped_ptr_param {
                        if type_is_pointer(self.pt.fcu, arg_ty) {
                            for d in deps {
                                if !ptr_arg_nodes.contains(&d.node) {
                                    ptr_arg_nodes.push(d.node);
                                }
                            }
                        }
                        union_deps(&mut ret_deps, deps);
                    }
                }
                for dep in &mut ret_deps {
                    if let Some(node) = state.nodes.get(dep.node.0 as usize)
                        && node.alive == AliveState::Alive
                    {
                        dep.generation = node.generation;
                        // Issue 0101 Defect B: anchor `interior_generation` on returned views
                        // derived from pointer arguments (`let f: fn(*Vec<i32>) -> Slice<i32> = ...;
                        // let sl = f(v.ref)`), concrete view returns, or already-interior-anchored
                        // captures (`call_thunk(|| sl0)`), without fabricating a spurious buffer
                        // epoch onto by-value extracted elements (`Atomic.fetch_update`'s `f(prev)`).
                        if ret_is_concrete_view
                            || dep.interior_generation.is_some()
                            || ptr_arg_nodes.contains(&dep.node)
                        {
                            dep.interior_generation = Some(node.view_generation(dep));
                        }
                        dep.layout_epoch = node.layout_epoch;
                    }
                    dep.indirect_deref = true;
                    dep.loaded_ptr = true;
                    dep.field_aliased = true;
                }
                return ret_deps;
            }
            return DepSet::new();
        };

        // Issue #0413: `builtin.carried_view(x)` observes the dependencies carried by `x`
        // without performing any runtime effect or introducing a storage-slot borrow.
        if self.pt.fcu.protocols.carried_view == Some(callee_decl) {
            return arg_deps.first().cloned().unwrap_or_default();
        }

        // A `pure comptime fn` folds to a constant at instantiation time and has
        // zero runtime memory/IO side effects (e.g. `Tup.arity()` in a generic `pure fn`).
        if let Some(meta) = self.pt.fcu.decls.meta(callee_decl)
            && meta.flags.contains(fcu::DeclFlags::IS_COMPTIME)
            && meta.flags.contains(fcu::DeclFlags::IS_PURE)
        {
            self.output.purity_tier = join_purity_tier(self.output.purity_tier, PurityTier::P4);
            return DepSet::new();
        }

        // Check if calling `runtime_abort` (DefaultAllocator OOM path).
        if self.pt.fcu.protocols.runtime_abort_fn == Some(callee_decl) {
            self.output.may_abort_oom = true;
            self.output.clears_no_trap = true;
            self.output.clears_terminates = true;
        }

        let ground_impl_decl =
            crate::provider::resolve_ground_trait_method_impl(self.pt.fcu, self.body, callee_expr)
                .or_else(|| {
                    crate::provider::callee_callsite_is_ground_trait_impl(
                        self.pt.fcu,
                        self.body,
                        callee_expr,
                        callee_decl,
                    )
                    .then_some(callee_decl)
                });
        let callee_decl = ground_impl_decl.unwrap_or(callee_decl);
        let contract = match if ground_impl_decl.is_some() {
            self.oracle
                .resolve_concrete_trait_impl_callee(self.pt, self.caller_module, callee_decl)
        } else {
            self.oracle
                .resolve_callee(self.pt, self.caller_module, callee_decl)
        } {
            Ok(c) => c,
            Err(diag) => {
                if self.output.first_error.is_none() {
                    self.output.first_error = Some(diag);
                }
                self.output.clears_no_trap = true;
                return DepSet::new();
            }
        };

        // Option (a) non-borrowing callable contract enforcement (Issue 0103 & 0121):
        // When passing a closure or function pointer to a callback parameter whose signature
        // takes a borrowed pointer/view (`*T`, `*u8`, `*ThreadScope`, `Slice<T>`, `ArcRef<T>`, ...)
        // and the callee does NOT declare explicit `&...` return reachability (e.g. `with_inner`,
        // `pass_through`, `with_cstr`, `thread.scope`, `task.scoped`, `Peekable.peek_with`,
        // `Vec.with_ref`, `SuccessorsIter`), reject any callable whose return value borrows that
        // pointer/view parameter (`E7304`).
        if let Some(sig_data) = self.pt.fcu.decls.sigs.get(callee_decl.0) {
            let callee_declares_explicit_reach = !sig_data.result_guarantees.is_empty()
                && SignatureGuarantee::decode(
                    self.pt.fcu.pool.extra_slice(sig_data.result_guarantees),
                )
                .any(|g| {
                    matches!(
                        g,
                        SignatureGuarantee::Reach(_, _)
                            | SignatureGuarantee::ReachDeref(_, _)
                            | SignatureGuarantee::CallViewParam(_, _)
                    )
                });
            if !callee_declares_explicit_reach
                && let Some(callee_param_tys) =
                    extract_callable_param_tys(self.pt.fcu, sig_data.sig)
            {
                for (ai, &arg_expr) in arg_exprs.iter().enumerate() {
                    let Some(&callee_param_ty) = callee_param_tys.get(ai) else {
                        continue;
                    };
                    // Issue 0127: also inspect `arg_expr`'s own callable type when passing a
                    // borrowing function/closure through a generic `fn pass_fn<F>(f: F) -> F`!
                    let cb_param_tys = extract_callable_param_tys(self.pt.fcu, callee_param_ty)
                        .or_else(|| {
                            if arg_expr.is_some() && arg_expr.index() < self.body.node_count() {
                                extract_callable_param_tys(self.pt.fcu, self.body.ty(arg_expr).core)
                            } else {
                                None
                            }
                        });
                    let Some(cb_param_tys) = cb_param_tys else {
                        continue;
                    };
                    let borrowed_cb_params = self.callable_borrows_of_expr(state, arg_expr);
                    if borrowed_cb_params.is_empty() {
                        continue;
                    }
                    for cb_pi in borrowed_cb_params {
                        let Some(&cb_pty) = cb_param_tys.get(cb_pi as usize) else {
                            continue;
                        };
                        if type_can_hold_concrete_pointer_or_view(
                            self.pt.fcu,
                            cb_pty,
                            0,
                            &self.view_protocol_traits,
                        ) && self.try_mark_reported(
                            diag_code::UNDECLARED_RETURN_REACHABILITY,
                            arg_expr,
                            cb_pi,
                        ) {
                            self.emit_error_with_notes(
                                arg_expr,
                                None,
                                diag_code::UNDECLARED_RETURN_REACHABILITY,
                                format!(
                                    "cannot pass closure or function returning a view borrowed from parameter #{cb_pi} to `{}`: callback signature does not permit returning borrowed parameter views",
                                    self.decl_short_name(callee_decl)
                                ),
                                Vec::new(),
                            );
                        }
                    }
                }
            }
        }

        let guarantees_owned: SmallVec<[u32; 16]> = self
            .pt
            .fcu
            .decls
            .sigs
            .get(callee_decl.0)
            .map(|sig| self.pt.fcu.pool.extra_slice(sig.result_guarantees).into())
            .unwrap_or_default();
        let guarantees: &[u32] = &guarantees_owned;
        let has_call_outcomes_param = SignatureGuarantee::decode(guarantees)
            .any(|g| matches!(g, SignatureGuarantee::CallOutcomesParam(..)));
        let has_call_view_param = SignatureGuarantee::decode(guarantees)
            .any(|g| matches!(g, SignatureGuarantee::CallViewParam(..)));

        // Propagate callee flags, purity, stack bound, and text provenance.
        // Direct self-recursion termination is adjudicated by `flow_behavior`'s well-founded
        // `decreases` prover (and mutually recursive SCCs remain non-terminating via `scc.rs`).
        if !contract.flags.contains(VerifyFlags::TERMINATES) && callee_decl != self.body.header.decl
        {
            self.output.clears_terminates = true;
        }
        if !contract.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND) {
            self.output.clears_no_trap = true;
        }
        if !has_call_outcomes_param {
            if !contract.flags.contains(VerifyFlags::NO_FREE) {
                self.output.clears_no_free = true;
            }
            if !contract.flags.contains(VerifyFlags::NO_SYNC) {
                self.output.clears_no_sync = true;
            }
        }
        if contract.flags.contains(VerifyFlags::MAY_ABORT_OOM) {
            self.output.may_abort_oom = true;
        }
        if contract.flags.contains(VerifyFlags::HAS_NON_DIRECT_EFFECT) {
            self.output.has_non_direct_effect = true;
        }
        if contract.flags.contains(VerifyFlags::HAS_DYNAMIC_CALL) {
            self.output.has_dynamic_call = true;
        }
        if contract.flags.contains(VerifyFlags::HAS_TEXT_PROVENANCE) {
            self.output.has_callee_text_provenance = true;
            self.output
                .callee_text_regions
                .extend(contract.text_regions.iter().copied());
        }

        self.output.callee_stack_bound =
            join_stack_bound_kind(self.output.callee_stack_bound, contract.stack_bound_kind);
        self.output.callee_max_stack_bytes =
            self.output.callee_max_stack_bytes.max(contract.stack_bytes);

        // Record certified per-callsite behavior flags.
        let mut cflags = CallsiteBehaviorFlags::empty();
        if contract.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND) {
            cflags |= CallsiteBehaviorFlags::NO_UNWIND;
        }
        if contract.flags.contains(VerifyFlags::TERMINATES) {
            cflags |= CallsiteBehaviorFlags::WILL_RETURN;
        }
        if matches!(
            contract.memory_effect,
            MemoryEffect::None | MemoryEffect::ArgMemRead | MemoryEffect::ReadOnly
        ) {
            cflags |= CallsiteBehaviorFlags::READ_ONLY;
        }
        if contract.flags.contains(VerifyFlags::NO_FREE) {
            cflags |= CallsiteBehaviorFlags::NO_FREE;
        }
        if contract.flags.contains(VerifyFlags::NO_SYNC) {
            cflags |= CallsiteBehaviorFlags::NO_SYNC;
        }
        self.output.callsite_behaviors.push(CallsiteBehaviorEntry {
            expr_id: call_expr.0,
            flags: cflags,
            target_id: callee_decl.0,
        });

        // Check that no argument passes a previously killed / layout-invalidated view
        // (e.g., `old_view.len()` after `text.ref.push_str(...)` or `old_slice.len()` after `Vec.push`).
        // When an argument passes `local.ref` to a non-writeonly parameter (e.g. `Slice.len(*self)`),
        // also validate any view provenance carried inside `local` (`state.local_deps[local]`)!
        for (slot_idx, deps) in arg_deps.iter().enumerate() {
            let is_writeonly = contract
                .param_contracts
                .get(slot_idx)
                .is_some_and(|pc| pc.ptr_attrs.contains(PointerParamAttrs::WRITEONLY));
            // Issue 0148: never certify LLVM `captures(none)` (`NOCAPTURE`) on a caller parameter
            // `caller_src` unless EVERY callee receiving a pointer/view derived from `caller_src`
            // positively certifies `PointerParamAttrs::NOCAPTURE` on that parameter slot!
            let callee_nocapture = contract
                .param_contracts
                .get(slot_idx)
                .is_some_and(|pc| pc.ptr_attrs.contains(PointerParamAttrs::NOCAPTURE));
            for adep in deps {
                self.check_dep_valid(state, adep, call_expr);
                if let Some(node) = state.nodes.get(adep.node.0 as usize) {
                    match node.origin {
                        ResourceOrigin::Param(caller_src) if !callee_nocapture => {
                            if let Some(cap) = self.param_captured.get_mut(caller_src as usize) {
                                *cap = true;
                            }
                        }
                        ResourceOrigin::Local(loc) => {
                            if let Some(carried) = state.local_deps.get(loc.index()).cloned() {
                                for cdep in &carried {
                                    if !is_writeonly {
                                        self.check_dep_valid(state, cdep, call_expr);
                                    }
                                    if !callee_nocapture
                                        && let Some(ResourceOrigin::Param(caller_src)) =
                                            state.nodes.get(cdep.node.0 as usize).map(|n| n.origin)
                                        && let Some(cap) =
                                            self.param_captured.get_mut(caller_src as usize)
                                    {
                                        *cap = true;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        // Issue #0412: enforce callee `requires nonescaping_args(f)` / refined callback
        // argument guarantees at the call site (`E7306`).
        for (ai, pc) in contract.param_contracts.iter().enumerate() {
            if pc
                .ptr_attrs
                .contains(PointerParamAttrs::CALLABLE_NONESCAPING_ARGS)
                && let Some(&arg_e) = arg_exprs.get(ai)
            {
                self.verify_nonescaping_args_value(state, arg_e, call_expr);
            }
        }

        // If inside a closure body, any non-nonescaping callee that connects a closure parameter
        // to external/captured storage marks the closure as escaping its arguments.
        if let Some(escaped) = self.closure_escaped_arg.as_mut() {
            let has_param_connect = contract.footprint.iter().any(|fp| {
                fp.kind == FootprintKind::Connect && fp.root_kind == FootprintRootKind::Param
            });
            if has_param_connect
                && arg_deps.iter().any(|ds| {
                    ds.iter()
                        .any(|d| self.active_closure_param_nodes.contains(&d.node))
                })
            {
                *escaped = true;
            }
        }

        self.verify_reach_requirements(state, call_expr, callee_decl, arg_deps, arg_exprs, None);

        // Enforce callee `requires separated(a, b)` disjointness obligations at the call site (`E7307`),
        // covering both regular parameters (`0..callee_param_count`) and runtime-dependent `quote`
        // parameters (`callee_param_count..`, Issue #0394).
        if !contract.separated_pairs.is_empty() {
            let callee_param_count = self
                .pt
                .fcu
                .decls
                .sigs
                .get(callee_decl.0)
                .map(|s| {
                    crate::provider::inspect_fn_signature(self.pt.fcu, s.sig)
                        .0
                        .len()
                })
                .unwrap_or(arg_deps.len());
            let resolved_pairs: SmallVec<[(u16, u16, DepSet, ExprId, DepSet, ExprId); 4]> = {
                let resolve_sep_slot = |state: &mut TwoGraphState,
                                        slot: u16|
                 -> Option<(DepSet, ExprId)> {
                    let idx = usize::from(slot);
                    if idx < callee_param_count {
                        return Some((
                            arg_deps.get(idx)?.clone(),
                            arg_exprs.get(idx).copied().unwrap_or(ExprId::NONE),
                        ));
                    }
                    let env_idx = idx - callee_param_count;
                    let pool = &self.pt.fcu.pool;
                    if let ExprView::FunctionInstance { arguments, .. } =
                        self.body.expr_view(callee_expr)
                        && let Some(sig) = self.pt.fcu.decls.sigs.get(callee_decl.0)
                        && let Some((tp_index, _)) =
                            fcu_tyres::decode_param_decls(pool, sig.type_params)
                                .iter()
                                .enumerate()
                                .filter(|(_, p)| p.sort == fcu::Sort::Runtime)
                                .nth(env_idx)
                        && let Some(&term) = pool.term_slice(arguments).get(tp_index)
                    {
                        match pool.view(term) {
                            semantic_pool::TermData::Rigid {
                                decl,
                                sort: fcu::Sort::Runtime,
                            } => {
                                if let Some(caller_env) = self.rigid_env_slot(decl)
                                    && let Some(&nid) =
                                        state.env_param_nodes.get(caller_env as usize)
                                {
                                    let mut ds = DepSet::new();
                                    insert_dep(&mut ds, ViewDep::alive(nid, call_expr));
                                    return Some((ds, ExprId::NONE));
                                }
                            }
                            semantic_pool::TermData::Hole {
                                index: hole,
                                sort: fcu::Sort::Runtime,
                            } => {
                                if let Some(deps) = env_deps.get(hole as usize) {
                                    return Some((
                                        deps.clone(),
                                        env_arg_exprs
                                            .get(hole as usize)
                                            .copied()
                                            .unwrap_or(ExprId::NONE),
                                    ));
                                }
                                if env_deps.is_empty() && self.body.env_params.is_empty() {
                                    let formals =
                                        crate::provider::inspect_fn_signature(self.pt.fcu, sig.sig)
                                            .0;
                                    if let Some(caller_env) =
                                        formals.iter().zip(arg_exprs).find_map(|(&formal, &arg)| {
                                            self.carried_rigid_slot(
                                                self.body.header.decl,
                                                formal,
                                                self.body.ty(arg).core,
                                                tp_index,
                                            )
                                        })
                                        && let Some(&nid) =
                                            state.env_param_nodes.get(caller_env as usize)
                                    {
                                        let mut ds = DepSet::new();
                                        insert_dep(&mut ds, ViewDep::alive(nid, call_expr));
                                        return Some((ds, ExprId::NONE));
                                    }
                                }
                            }
                            semantic_pool::TermData::RuntimeGlobal(gid) => {
                                let static_decl = match self.pt.fcu.runtime_origins.origin(gid) {
                                    Some(fcu::GlobalRuntimeOrigin::StaticAddr(decl)) => Some(decl),
                                    Some(
                                        fcu::GlobalRuntimeOrigin::DefaultAllocator
                                        | fcu::GlobalRuntimeOrigin::ConstAddr { .. },
                                    ) => None,
                                    None => pool.global_runtime_info(gid).map(|info| info.owner),
                                };
                                if let Some(decl) = static_decl {
                                    let nid = state.get_or_alloc_static(decl);
                                    let mut ds = DepSet::new();
                                    insert_dep(&mut ds, ViewDep::alive(nid, call_expr));
                                    return Some((ds, ExprId::NONE));
                                }
                            }
                            _ => {}
                        }
                    }
                    Some((
                        env_deps.get(env_idx)?.clone(),
                        env_arg_exprs.get(env_idx).copied().unwrap_or(ExprId::NONE),
                    ))
                };
                contract
                    .separated_pairs
                    .iter()
                    .filter_map(|pair| {
                        let (la, arg_a_expr) = resolve_sep_slot(state, pair.param_a)?;
                        let (rb, arg_b_expr) = resolve_sep_slot(state, pair.param_b)?;
                        Some((pair.param_a, pair.param_b, la, arg_a_expr, rb, arg_b_expr))
                    })
                    .collect()
            };
            let callee_sig_guarantees: SmallVec<[u32; 8]> = self
                .pt
                .fcu
                .decls
                .sigs
                .get(callee_decl.0)
                .map(|s| {
                    self.pt
                        .fcu
                        .pool
                        .extra_slice(s.result_guarantees)
                        .iter()
                        .copied()
                        .collect()
                })
                .unwrap_or_default();
            for (param_a, param_b, la, arg_a_expr, rb, arg_b_expr) in resolved_pairs {
                let mut carried_a = contract
                    .param_contracts
                    .get(param_a as usize)
                    .is_some_and(|pc| pc.ptr_attrs.contains(PointerParamAttrs::CARRIED_SEPARATED));
                let mut carried_b = contract
                    .param_contracts
                    .get(param_b as usize)
                    .is_some_and(|pc| pc.ptr_attrs.contains(PointerParamAttrs::CARRIED_SEPARATED));
                for g in SignatureGuarantee::decode(&callee_sig_guarantees) {
                    if let SignatureGuarantee::SeparatedCarried(sa, sb, mask) = g {
                        if sa == param_a as u32 && sb == param_b as u32 {
                            carried_a |= (mask & 1) != 0;
                            carried_b |= (mask & 2) != 0;
                        } else if sa == param_b as u32 && sb == param_a as u32 {
                            carried_a |= (mask & 2) != 0;
                            carried_b |= (mask & 1) != 0;
                        }
                    }
                }
                let ctx = SeparatedCallContext {
                    callee: callee_decl,
                    param_a,
                    param_b,
                    arg_a_expr,
                    arg_b_expr,
                    carried_a,
                    carried_b,
                };
                self.verify_separated(state, &la, &rb, call_expr, Some(ctx), None);
            }
        }

        // Relocate callee footprints from `Param(k)` to caller's actual argument `ViewDep`s!
        // Apply all validity checks and access recordings FIRST, and defer generation/layout
        // invalidations (`Kill` / enum `Write`) until after the loop so a single call with both
        // `Kill(Param(0))` and `Read(Param(0))`/`Write(Param(0))` does not self-invalidate!
        let receiver_callee = self
            .provider
            .resolve_decl_sig(self.pt, callee_decl)
            .is_some_and(|s| s.attrs.contains(fcu::DeclAttrBits::VALUE_RECEIVER));
        let mut relocated_any_param_only = false;
        let mut written_param_slots: SmallVec<[u32; 4]> = SmallVec::new();
        let mut nodes_to_bump_gen: SmallVec<[ResourceNodeId; 4]> = SmallVec::new();
        let mut ho_instantiated_effects = false;
        let mut ho_any_opaque_callback = false;
        if has_call_outcomes_param {
            ho_instantiated_effects = true;
            // Instantiate every higher-order `f(args...)'call_outcomes` from the actual callable's `CallSpec`.
            for g in SignatureGuarantee::decode(guarantees) {
                match g {
                    SignatureGuarantee::CallOutcomesParam(fn_slot, arg_slots) => {
                        let fn_expr = arg_exprs
                            .get(fn_slot as usize)
                            .copied()
                            .unwrap_or(ExprId::NONE);
                        let (cb_spec, _) = self.extract_call_spec_for_expr(state, fn_expr);
                        if cb_spec.is_known {
                            for eff in &cb_spec.outcomes {
                                match eff {
                                    CallEffectItem::System => {
                                        self.output.clears_no_sync = true;
                                        self.output.clears_no_free = true;
                                        self.record_footprint_guarded(
                                            FootprintEntry {
                                                kind: FootprintKind::System,
                                                root_kind: FootprintRootKind::RootRegion,
                                                slot: MemoryRootKind::External as u32,
                                                field_or_target: FootprintEntry::WHOLE_SLOT,
                                            },
                                            &state.path_facts,
                                            FootprintSite {
                                                expr: call_expr,
                                                callee: Some(callee_decl),
                                                ..Default::default()
                                            },
                                        );
                                        self.output.memory_effect = join_memory_effect(
                                            self.output.memory_effect,
                                            MemoryEffect::Unknown,
                                        );
                                        self.output.purity_tier = join_purity_tier(
                                            self.output.purity_tier,
                                            PurityTier::P0,
                                        );
                                        if self.impure_call_site.is_none() {
                                            self.impure_call_site =
                                                Some((call_expr, Some(callee_decl)));
                                        }
                                    }
                                    CallEffectItem::Read(vt)
                                    | CallEffectItem::Write(vt)
                                    | CallEffectItem::Kill(vt) => {
                                        let fk = match eff {
                                            CallEffectItem::Read(_) => FootprintKind::Read,
                                            CallEffectItem::Write(_) => FootprintKind::Write,
                                            CallEffectItem::Kill(_) => FootprintKind::Kill,
                                            _ => unreachable!(),
                                        };
                                        match vt.base_slot() {
                                            Some(ViewSlot::Param(pi)) => {
                                                if let Some(&mapped_slot) =
                                                    arg_slots.get(pi as usize)
                                                    && mapped_slot != u32::MAX
                                                    && let Some(actuals) =
                                                        arg_deps.get(mapped_slot as usize)
                                                {
                                                    for adep in actuals {
                                                        self.record_access_for_dep(
                                                            state, adep, fk, call_expr,
                                                        );
                                                        if fk == FootprintKind::Write
                                                            || fk == FootprintKind::Kill
                                                        {
                                                            if !written_param_slots
                                                                .contains(&mapped_slot)
                                                            {
                                                                written_param_slots
                                                                    .push(mapped_slot);
                                                            }
                                                            if fk == FootprintKind::Kill
                                                                && !nodes_to_bump_gen
                                                                    .contains(&adep.node)
                                                            {
                                                                nodes_to_bump_gen.push(adep.node);
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Some(ViewSlot::GlobalStatic(did)) => {
                                                let nid = state.get_or_alloc_static(DeclId(did));
                                                let dep = ViewDep::alive(nid, call_expr);
                                                self.record_access_for_dep(
                                                    state, &dep, fk, call_expr,
                                                );
                                            }
                                            _ => {
                                                if let ViewTerm::Root(root) = vt {
                                                    self.record_footprint_guarded(
                                                        FootprintEntry {
                                                            kind: fk,
                                                            root_kind:
                                                                FootprintRootKind::RootRegion,
                                                            slot: *root as u32,
                                                            field_or_target:
                                                                FootprintEntry::WHOLE_SLOT,
                                                        },
                                                        &state.path_facts,
                                                        FootprintSite {
                                                            expr: call_expr,
                                                            callee: Some(callee_decl),
                                                            ..Default::default()
                                                        },
                                                    );
                                                    if *root != MemoryRootKind::Constant {
                                                        let me = if fk == FootprintKind::Read {
                                                            MemoryEffect::ReadOnly
                                                        } else {
                                                            MemoryEffect::Unknown
                                                        };
                                                        self.output.memory_effect =
                                                            join_memory_effect(
                                                                self.output.memory_effect,
                                                                me,
                                                            );
                                                        self.output.purity_tier = join_purity_tier(
                                                            self.output.purity_tier,
                                                            if fk == FootprintKind::Read {
                                                                PurityTier::P3
                                                            } else {
                                                                PurityTier::P1
                                                            },
                                                        );
                                                        if self.impure_call_site.is_none() {
                                                            self.impure_call_site = Some((
                                                                call_expr,
                                                                Some(callee_decl),
                                                            ));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    CallEffectItem::Connect { src, .. } => {
                                        if let Some(ViewSlot::Param(pi)) = src.base_slot()
                                            && let Some(&mapped_slot) = arg_slots.get(pi as usize)
                                            && mapped_slot != u32::MAX
                                            && let Some(actuals) =
                                                arg_deps.get(mapped_slot as usize)
                                        {
                                            for adep in actuals {
                                                if let Some(node) =
                                                    state.nodes.get(adep.node.0 as usize)
                                                {
                                                    match node.origin {
                                                        ResourceOrigin::Local(l) => {
                                                            if self.try_mark_reported(
                                                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                                                call_expr,
                                                                adep.node.0,
                                                            ) {
                                                                let local_desc = self
                                                                    .describe_resource(
                                                                        ResourceOrigin::Local(l),
                                                                    );
                                                                self.emit_error_with_notes(
                                                                    call_expr,
                                                                    None,
                                                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                                                    format!(
                                                                        "cannot escape pointer or view referencing {local_desc} through callback argument to `{}`",
                                                                        self.decl_short_name(callee_decl)
                                                                    ),
                                                                    Vec::new(),
                                                                );
                                                            }
                                                        }
                                                        ResourceOrigin::Param(caller_src) => {
                                                            self.record_footprint_guarded(
                                                                FootprintEntry {
                                                                    kind: FootprintKind::Connect,
                                                                    root_kind:
                                                                        FootprintRootKind::Param,
                                                                    slot: caller_src,
                                                                    field_or_target:
                                                                        FootprintEntry::WHOLE_SLOT,
                                                                },
                                                                &state.path_facts,
                                                                FootprintSite {
                                                                    expr: call_expr,
                                                                    callee: Some(callee_decl),
                                                                    ..Default::default()
                                                                },
                                                            );
                                                        }
                                                        _ => {}
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            // Opaque unknown callback: conservative sound fallback.
                            ho_any_opaque_callback = true;
                            for fk in [
                                FootprintKind::Read,
                                FootprintKind::Write,
                                FootprintKind::Kill,
                            ] {
                                self.record_footprint_guarded(
                                    FootprintEntry {
                                        kind: fk,
                                        root_kind: FootprintRootKind::RootRegion,
                                        slot: MemoryRootKind::External as u32,
                                        field_or_target: FootprintEntry::WHOLE_SLOT,
                                    },
                                    &state.path_facts,
                                    FootprintSite {
                                        expr: call_expr,
                                        callee: Some(callee_decl),
                                        ..Default::default()
                                    },
                                );
                            }
                            self.record_footprint_guarded(
                                FootprintEntry {
                                    kind: FootprintKind::System,
                                    root_kind: FootprintRootKind::RootRegion,
                                    slot: MemoryRootKind::External as u32,
                                    field_or_target: FootprintEntry::WHOLE_SLOT,
                                },
                                &state.path_facts,
                                FootprintSite {
                                    expr: call_expr,
                                    callee: Some(callee_decl),
                                    ..Default::default()
                                },
                            );
                            for &mapped_slot in arg_slots {
                                if mapped_slot != u32::MAX
                                    && let Some(actuals) = arg_deps.get(mapped_slot as usize)
                                {
                                    for adep in actuals {
                                        self.record_access_for_dep(
                                            state,
                                            adep,
                                            FootprintKind::Read,
                                            call_expr,
                                        );
                                        self.record_access_for_dep(
                                            state,
                                            adep,
                                            FootprintKind::Write,
                                            call_expr,
                                        );
                                        if let Some(node) = state.nodes.get(adep.node.0 as usize)
                                            && let ResourceOrigin::Local(l) = node.origin
                                            && self.try_mark_reported(
                                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                                call_expr,
                                                adep.node.0,
                                            )
                                        {
                                            let local_desc =
                                                self.describe_resource(ResourceOrigin::Local(l));
                                            self.emit_error_with_notes(
                                                call_expr,
                                                None,
                                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                                format!(
                                                    "cannot pass pointer or view referencing {local_desc} to opaque callback via `{}`: callback may escape argument",
                                                    self.decl_short_name(callee_decl)
                                                ),
                                                Vec::new(),
                                            );
                                        }
                                    }
                                }
                            }
                            self.output.clears_no_sync = true;
                            self.output.clears_no_free = true;
                            self.output.memory_effect = join_memory_effect(
                                self.output.memory_effect,
                                MemoryEffect::Unknown,
                            );
                            self.output.purity_tier =
                                join_purity_tier(self.output.purity_tier, PurityTier::P0);
                            if self.impure_call_site.is_none() {
                                self.impure_call_site = Some((call_expr, Some(callee_decl)));
                            }
                        }
                    }
                    SignatureGuarantee::System => {
                        self.output.clears_no_sync = true;
                        self.output.clears_no_free = true;
                        self.record_footprint_guarded(
                            FootprintEntry {
                                kind: FootprintKind::System,
                                root_kind: FootprintRootKind::RootRegion,
                                slot: MemoryRootKind::External as u32,
                                field_or_target: FootprintEntry::WHOLE_SLOT,
                            },
                            &state.path_facts,
                            FootprintSite {
                                expr: call_expr,
                                callee: Some(callee_decl),
                                ..Default::default()
                            },
                        );
                        self.output.memory_effect =
                            join_memory_effect(self.output.memory_effect, MemoryEffect::Unknown);
                        self.output.purity_tier =
                            join_purity_tier(self.output.purity_tier, PurityTier::P0);
                    }
                    _ => {}
                }
            }
        }
        let _ = ho_any_opaque_callback;
        let mut nodes_to_bump_interior_gen: SmallVec<[(ResourceNodeId, Projection, u8, u8); 4]> =
            SmallVec::new();
        let push_interior_bump =
            |list: &mut SmallVec<[(ResourceNodeId, Projection, u8, u8); 4]>,
             nid: ResourceNodeId,
             proj: Projection,
             min_depth: u8,
             max_depth: u8| {
                if let Some(existing) = list.iter_mut().find(|(n, p, lo, hi)| {
                    *n == nid && *p == proj && *lo == min_depth && *hi == max_depth
                }) {
                    let _ = existing;
                } else {
                    list.push((nid, proj, min_depth, max_depth));
                }
            };
        let mut writes = CallWrites::default();
        // Issue 0163: `(view_local, backing_node, pre_bump_interior_gen)` records view-carrier
        // locals (like `var s = v.as_slice()`) that underwent an in-place interior kill
        // (`s.fill(...)` / `s.fill_with(...)`) so sibling views derived from `v` are invalidated
        // while `s` itself stays valid if it was already valid prior to the call!
        let mut carried_interior_reanchors: SmallVec<[(LocalIdx, ResourceNodeId, u32); 4]> =
            SmallVec::new();
        // Issue #0406: snapshot pre-call interior validity of every argument dep and record which
        // parameter slot(s) trigger an interior kill on each `ResourceNodeId` during this call.
        let pre_call_interior_valid: SmallVec<[SmallVec<[bool; 4]>; 6]> = arg_deps
            .iter()
            .map(|deps| {
                deps.iter()
                    .map(|adep| {
                        state
                            .nodes
                            .get(adep.node.0 as usize)
                            .is_some_and(|n| n.interior_invalidation(adep).is_none())
                    })
                    .collect()
            })
            .collect();
        let mut node_kill_slots: FxHashMap<ResourceNodeId, SmallVec<[u32; 2]>> =
            FxHashMap::default();
        let record_node_kill_slot = |map: &mut FxHashMap<ResourceNodeId, SmallVec<[u32; 2]>>,
                                     nid: ResourceNodeId,
                                     slot: u32| {
            let entry = map.entry(nid).or_default();
            if !entry.contains(&slot) {
                entry.push(slot);
            }
        };
        for fp in if ho_instantiated_effects {
            &[][..]
        } else {
            contract.footprint.as_slice()
        } {
            match fp.root_kind {
                FootprintRootKind::Param => {
                    if fp.kind == FootprintKind::Connect {
                        // Relocate `connect(src, dst)` dependency edge onto caller arguments
                        // (Issue 0022):
                        // - If `dst` is a local variable (`Local(dst_loc)`), propagate `src`
                        //   deps into `state.local_deps[dst_loc]` so subsequent use or return
                        //   observes `src`'s lifetime (`E7302` / `E7306`).
                        // - If `dst` is external (`Param`/`GlobalStatic`/`RootRegion`), reject
                        //   connecting a `Local`/`Temporary` `src` immediately (`E7306`) and
                        //   propagate transitive `Param -> dst` `Connect` edges!
                        let src_actuals = arg_deps.get(fp.slot as usize);
                        if let Some(src_deps) = src_actuals {
                            match fp.field_or_target {
                                Projection::ConnectTarget(dst_slot) => {
                                    if let Some(dst_deps) = arg_deps.get(dst_slot as usize) {
                                        // Issue 0050: expand transitive closure over `state.local_deps`
                                        // (with cycle protection) so multi-hop `Connect` helpers such
                                        // as `stash_deep(p1.ref, local.ref)` and `stash_h(h.ref, local.ref)`
                                        // propagate `src_deps` to all transitively reachable local slots
                                        // and catch escapes into transitively reachable external targets.
                                        let expanded_targets =
                                            self.expand_transitive_connect_targets(state, dst_deps);
                                        for dst_nid in expanded_targets {
                                            let Some(dnode_origin) = state
                                                .nodes
                                                .get(dst_nid.0 as usize)
                                                .map(|n| n.origin)
                                            else {
                                                continue;
                                            };
                                            match dnode_origin {
                                                ResourceOrigin::Local(dst_loc) => {
                                                    let dst_ty = self
                                                        .body
                                                        .locals
                                                        .get(dst_loc.index())
                                                        .map_or(TermId::VOID, |m| m.ty.core);
                                                    if (type_may_carry_view(
                                                        self.pt.fcu,
                                                        dst_ty,
                                                        &self.view_protocol_traits,
                                                    ) || type_may_contain_closure(
                                                        self.pt.fcu,
                                                        dst_ty,
                                                        0,
                                                    )) && let Some(slot_deps) =
                                                        state.local_deps.get_mut(dst_loc.index())
                                                    {
                                                        for sd in src_deps {
                                                            let mut connected = sd.clone();
                                                            connected.from_connect = true;
                                                            insert_dep(slot_deps, connected);
                                                        }
                                                    }
                                                }
                                                ResourceOrigin::Param(caller_dst) => {
                                                    for sdep in src_deps {
                                                        let Some(snode) =
                                                            state.nodes.get(sdep.node.0 as usize)
                                                        else {
                                                            continue;
                                                        };
                                                        match snode.origin {
                                                            ResourceOrigin::Local(l) => {
                                                                if self.try_mark_reported(
                                                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                                                    call_expr,
                                                                    sdep.node.0,
                                                                ) {
                                                                    let local_desc = self
                                                                        .describe_resource(
                                                                            ResourceOrigin::Local(
                                                                                l,
                                                                            ),
                                                                        );
                                                                    let dst_desc = self
                                                                        .describe_resource(
                                                                            ResourceOrigin::Param(
                                                                                caller_dst,
                                                                            ),
                                                                        );
                                                                    self.emit_error_with_notes(
                                                                        call_expr,
                                                                        None,
                                                                        diag_code::LOCAL_ADDRESS_ESCAPE,
                                                                        format!(
                                                                            "cannot store pointer or view referencing {local_desc} into external storage ({dst_desc}) via call to `{}`: local address escapes scope",
                                                                            self.decl_short_name(callee_decl)
                                                                        ),
                                                                        Vec::new(),
                                                                    );
                                                                }
                                                            }
                                                            ResourceOrigin::Temporary(_) => {
                                                                if self.try_mark_reported(
                                                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                                                    call_expr,
                                                                    sdep.node.0,
                                                                ) {
                                                                    let dst_desc = self
                                                                        .describe_resource(
                                                                            ResourceOrigin::Param(
                                                                                caller_dst,
                                                                            ),
                                                                        );
                                                                    self.emit_error_with_notes(
                                                                        call_expr,
                                                                        None,
                                                                        diag_code::LOCAL_ADDRESS_ESCAPE,
                                                                        format!(
                                                                            "cannot store temporary pointer or view into external storage ({dst_desc}) via call to `{}`: temporary address escapes scope",
                                                                            self.decl_short_name(callee_decl)
                                                                        ),
                                                                        Vec::new(),
                                                                    );
                                                                }
                                                            }
                                                            ResourceOrigin::Param(caller_src)
                                                                if caller_src != caller_dst =>
                                                            {
                                                                if let Some(cap) = self
                                                                    .param_captured
                                                                    .get_mut(caller_src as usize)
                                                                {
                                                                    *cap = true;
                                                                }
                                                                self.record_footprint_guarded(
                                                                    FootprintEntry {
                                                                        kind: FootprintKind::Connect,
                                                                        root_kind: FootprintRootKind::Param,
                                                                        slot: caller_src,
                                                                        field_or_target: Projection::ConnectTarget(caller_dst),
                                                                    },
                                                                    &state.path_facts,
                                                                    FootprintSite {
                                                                        expr: call_expr,
                                                                        callee: Some(callee_decl),
                                                                        ..Default::default()
                                                                    },
                                                                );
                                                            }
                                                            _ => {}
                                                        }
                                                    }
                                                }
                                                ResourceOrigin::GlobalStatic(_)
                                                | ResourceOrigin::RootRegion(_) => {
                                                    for sdep in src_deps {
                                                        let Some(snode) =
                                                            state.nodes.get(sdep.node.0 as usize)
                                                        else {
                                                            continue;
                                                        };
                                                        match snode.origin {
                                                            ResourceOrigin::Local(l) => {
                                                                if self.try_mark_reported(
                                                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                                                    call_expr,
                                                                    sdep.node.0,
                                                                ) {
                                                                    let local_desc = self
                                                                        .describe_resource(
                                                                            ResourceOrigin::Local(
                                                                                l,
                                                                            ),
                                                                        );
                                                                    let dst_desc = self
                                                                        .describe_resource(
                                                                            dnode_origin,
                                                                        );
                                                                    self.emit_error_with_notes(
                                                                        call_expr,
                                                                        None,
                                                                        diag_code::LOCAL_ADDRESS_ESCAPE,
                                                                        format!(
                                                                            "cannot store pointer or view referencing {local_desc} into {dst_desc} via call to `{}`: local address escapes scope",
                                                                            self.decl_short_name(callee_decl)
                                                                        ),
                                                                        Vec::new(),
                                                                    );
                                                                }
                                                            }
                                                            ResourceOrigin::Temporary(_) => {
                                                                if self.try_mark_reported(
                                                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                                                    call_expr,
                                                                    sdep.node.0,
                                                                ) {
                                                                    self.emit_error_with_notes(
                                                                        call_expr,
                                                                        None,
                                                                        diag_code::LOCAL_ADDRESS_ESCAPE,
                                                                        format!(
                                                                            "cannot store temporary pointer or view into external storage via call to `{}`: temporary address escapes scope",
                                                                            self.decl_short_name(callee_decl)
                                                                        ),
                                                                        Vec::new(),
                                                                    );
                                                                }
                                                            }
                                                            ResourceOrigin::Param(caller_src) => {
                                                                if let Some(cap) = self
                                                                    .param_captured
                                                                    .get_mut(caller_src as usize)
                                                                {
                                                                    *cap = true;
                                                                }
                                                                self.record_footprint_guarded(
                                                                    FootprintEntry {
                                                                        kind: FootprintKind::Connect,
                                                                        root_kind: FootprintRootKind::Param,
                                                                        slot: caller_src,
                                                                        field_or_target: FootprintEntry::WHOLE_SLOT,
                                                                    },
                                                                    &state.path_facts,
                                                                    FootprintSite {
                                                                        expr: call_expr,
                                                                        callee: Some(callee_decl),
                                                                        ..Default::default()
                                                                    },
                                                                );
                                                            }
                                                            _ => {}
                                                        }
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                }
                                _ => {
                                    // `connect(src, external/global)` without a specific param target.
                                    for sdep in src_deps {
                                        let Some(snode) = state.nodes.get(sdep.node.0 as usize)
                                        else {
                                            continue;
                                        };
                                        match snode.origin {
                                            ResourceOrigin::Local(l) => {
                                                if self.try_mark_reported(
                                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                                    call_expr,
                                                    sdep.node.0,
                                                ) {
                                                    let local_desc = self.describe_resource(
                                                        ResourceOrigin::Local(l),
                                                    );
                                                    self.emit_error_with_notes(
                                                        call_expr,
                                                        None,
                                                        diag_code::LOCAL_ADDRESS_ESCAPE,
                                                        format!(
                                                            "cannot pass pointer or view referencing {local_desc} to `{}` which connects it to external/global storage: local address escapes scope",
                                                            self.decl_short_name(callee_decl)
                                                        ),
                                                        Vec::new(),
                                                    );
                                                }
                                            }
                                            ResourceOrigin::Temporary(_) => {
                                                if self.try_mark_reported(
                                                    diag_code::LOCAL_ADDRESS_ESCAPE,
                                                    call_expr,
                                                    sdep.node.0,
                                                ) {
                                                    self.emit_error_with_notes(
                                                        call_expr,
                                                        None,
                                                        diag_code::LOCAL_ADDRESS_ESCAPE,
                                                        format!(
                                                            "cannot pass temporary pointer or view to `{}` which connects it to external/global storage: temporary address escapes scope",
                                                            self.decl_short_name(callee_decl)
                                                        ),
                                                        Vec::new(),
                                                    );
                                                }
                                            }
                                            ResourceOrigin::Param(caller_src) => {
                                                if let Some(cap) =
                                                    self.param_captured.get_mut(caller_src as usize)
                                                {
                                                    *cap = true;
                                                }
                                                self.record_footprint_guarded(
                                                    FootprintEntry {
                                                        kind: FootprintKind::Connect,
                                                        root_kind: FootprintRootKind::Param,
                                                        slot: caller_src,
                                                        field_or_target: FootprintEntry::WHOLE_SLOT,
                                                    },
                                                    &state.path_facts,
                                                    FootprintSite {
                                                        expr: call_expr,
                                                        callee: Some(callee_decl),
                                                        ..Default::default()
                                                    },
                                                );
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    relocated_any_param_only = true;
                    if matches!(fp.kind, FootprintKind::Write | FootprintKind::Kill)
                        && !written_param_slots.contains(&fp.slot)
                    {
                        written_param_slots.push(fp.slot);
                    }
                    if fp.kind == FootprintKind::Read
                        && fp.slot == 0
                        && receiver_callee
                        && arg_deps.first().is_none_or(|deps| deps.is_empty())
                    {
                        // Unknown pointer provenance cannot discharge the value input.
                        self.output.memory_effect =
                            join_memory_effect(self.output.memory_effect, MemoryEffect::ReadOnly);
                        self.output.purity_tier =
                            join_purity_tier(self.output.purity_tier, PurityTier::P3);
                    }
                    if let Some(actuals) = arg_deps.get(fp.slot as usize) {
                        let targets = self.address_origins(
                            state,
                            actuals,
                            arg_exprs.get(fp.slot as usize).copied(),
                        );
                        for adep in &targets {
                            if self.value_receiver
                                && fp.kind == FootprintKind::Read
                                && !(receiver_callee && fp.slot == 0)
                                && state
                                    .nodes
                                    .get(adep.node.0 as usize)
                                    .is_some_and(|n| n.origin == ResourceOrigin::Param(0))
                            {
                                // A pointer callee may follow a stored pointer even
                                // when its footprint only names the argument root.
                                self.output.purity_tier =
                                    join_purity_tier(self.output.purity_tier, PurityTier::P3);
                            }
                            self.check_dep_valid(state, adep, call_expr);
                            let eff_field = adep.field.project(&fp.field_or_target);
                            if fp.kind == FootprintKind::Write {
                                writes.write(adep, &eff_field);
                            }
                            self.record_access_for_dep_with_field(
                                state,
                                adep,
                                fp.kind,
                                eff_field,
                                call_expr,
                                Some(callee_decl),
                            );
                            // Issue 0087: inside an `async effect` handler arm, reject calls that
                            // kill/reallocate captured outer storage (e.g. `vp.push(...)`) or
                            // perform unsynchronized (`NO_SYNC`) writes on captured outer storage
                            // (`async-algebraic-effect.md:45`).
                            if self.unsafe_depth == 0
                                && let Some((outer_limit, depth, op_decl)) =
                                    self.async_arm_outer_write_limit
                                && Self::is_outer_resource(state, adep.node, outer_limit, depth)
                                && (fp.kind == FootprintKind::Kill
                                    || (fp.kind == FootprintKind::Write
                                        && contract.flags.contains(VerifyFlags::NO_SYNC)))
                                && self.try_mark_reported(
                                    diag_code::MUTABLE_BORROW_CONFLICT,
                                    call_expr,
                                    adep.node.0,
                                )
                            {
                                let op_name = self.decl_short_name(op_decl);
                                let target_desc = state
                                    .nodes
                                    .get(adep.node.0 as usize)
                                    .map(|n| self.describe_resource(n.origin))
                                    .unwrap_or_else(|| "captured storage".to_string());
                                self.emit_error_with_notes(
                                    call_expr,
                                    None,
                                    diag_code::MUTABLE_BORROW_CONFLICT,
                                    format!(
                                        "cannot mutate or reallocate captured outer {target_desc} via `{}` inside async effect `{op_name}` handler arm without synchronization: concurrent subtasks may race on writes",
                                        self.decl_short_name(callee_decl)
                                    ),
                                    Vec::new(),
                                );
                            }
                            if fp.kind == FootprintKind::Kill {
                                let is_interior = fp.field_or_target.is_interior();
                                if is_interior {
                                    // `docs/resource-management/memory-effects.md` ("释放分配 vs
                                    // 清空元素"): a pure allocation kill (`KillAllocation`, e.g.
                                    // `kill(self.buffer())` on reallocation) terminates only the
                                    // allocation at depth `d`; elements are moved and their own
                                    // nested allocations survive. Element-value / interior kills
                                    // (`kill(self.sub_view(..))`, `KillInterior`) destroy the
                                    // element values and therefore extend to `[d..=u8::MAX]`.
                                    let is_alloc_only = SignatureGuarantee::decode(guarantees)
                                        .any(|g| {
                                            matches!(
                                                g,
                                                SignatureGuarantee::KillAllocation(slot)
                                                    | SignatureGuarantee::KillAllocationPath(slot, _)
                                                    if slot == fp.slot
                                            )
                                        })
                                        && !SignatureGuarantee::decode(guarantees).any(|g| {
                                            matches!(
                                                g,
                                                SignatureGuarantee::KillInterior(_)
                                                    | SignatureGuarantee::KillInteriorPath(_, _)
                                                    | SignatureGuarantee::Kill(_)
                                            )
                                        });
                                    let arg_pointee_is_owned = arg_exprs
                                        .get(fp.slot as usize)
                                        .copied()
                                        .filter(|ae| {
                                            ae.is_some() && ae.index() < self.body.node_count()
                                        })
                                        .and_then(|ae| {
                                            match self.pt.fcu.pool.view(self.body.ty(ae).core) {
                                                semantic_pool::TermData::Pointer(inner) => {
                                                    Some(inner)
                                                }
                                                _ => None,
                                            }
                                        })
                                        .is_some_and(|inner| {
                                            has_owned_storage(self.pt.fcu, inner, 0)
                                        });
                                    let (kill_min_depth, kill_max_depth) =
                                        if adep.interior_generation.is_none() {
                                            if !adep.indirect_deref && is_alloc_only {
                                                (1u8, 1u8)
                                            } else {
                                                (1u8, u8::MAX)
                                            }
                                        } else if !adep.field_aliased
                                            && !adep.from_connect
                                            && !matches!(adep.field, Projection::DerefPath(_))
                                            && arg_pointee_is_owned
                                            && adep.buffer_depth >= 1
                                        {
                                            let target_depth = adep.buffer_depth.saturating_add(1);
                                            if is_alloc_only {
                                                (target_depth, target_depth)
                                            } else {
                                                (target_depth, u8::MAX)
                                            }
                                        } else {
                                            (1u8, u8::MAX)
                                        };
                                    let kill_proj = if !adep.field_aliased
                                        && !adep.from_connect
                                        && !matches!(adep.field, Projection::DerefPath(_))
                                    {
                                        adep.field.project(&fp.field_or_target.interior_prefix())
                                    } else {
                                        Projection::Whole
                                    };
                                    push_interior_bump(
                                        &mut nodes_to_bump_interior_gen,
                                        adep.node,
                                        kill_proj,
                                        kill_min_depth,
                                        kill_max_depth,
                                    );
                                    record_node_kill_slot(&mut node_kill_slots, adep.node, fp.slot);
                                    // Issue 0163: when `kill(self.*)` runs on a non-owning view
                                    // carrier local (`*Slice<T>`, `*str`, `**T`), `s.ref` carries
                                    // `s_node` while `s`'s backing container (`v_node` / `arr_node`)
                                    // lives in `state.local_deps[s]` with `from_connect == false`.
                                    // Propagate `interior_generation` invalidation (and `Param`
                                    // `Kill(INTERIOR_SUBVIEW_FIELD)`) to every non-`connect`
                                    // carried backing dependency so sibling views derived directly
                                    // from `v` or `arr` are invalidated (`E7302`) — while NEVER
                                    // bumping element-connected views (`from_connect == true`) or
                                    // owning containers (`Vec<str>`, `Box<str>`, `HashMap`)!
                                    if let Some(ResourceOrigin::Local(loc)) =
                                        state.nodes.get(adep.node.0 as usize).map(|n| n.origin)
                                        && let Some(loc_ty) =
                                            self.body.locals.get(loc.index()).map(|m| m.ty.core)
                                        // A generic aggregate can own nested storage even before
                                        // its concrete drop glue has been selected.
                                        && !has_owned_storage(self.pt.fcu, loc_ty, 0)
                                        && !self.provider.needs_drop_type(self.pt, loc_ty)
                                        && type_may_carry_view(
                                            self.pt.fcu,
                                            loc_ty,
                                            &self.view_protocol_traits,
                                        )
                                        && let Some(carried) =
                                            state.local_deps.get(loc.index()).cloned()
                                    {
                                        for cdep in &carried {
                                            if cdep.from_connect {
                                                continue;
                                            }
                                            push_interior_bump(
                                                &mut nodes_to_bump_interior_gen,
                                                cdep.node,
                                                Projection::Whole,
                                                1,
                                                u8::MAX,
                                            );
                                            record_node_kill_slot(
                                                &mut node_kill_slots,
                                                cdep.node,
                                                fp.slot,
                                            );
                                            if let Some(cnode) =
                                                state.nodes.get(cdep.node.0 as usize)
                                                && cdep.interior_generation
                                                    == Some(cnode.interior_generation)
                                            {
                                                carried_interior_reanchors.push((
                                                    loc,
                                                    cdep.node,
                                                    cnode.interior_generation,
                                                ));
                                            }
                                            self.record_access_for_dep_with_field(
                                                state,
                                                cdep,
                                                FootprintKind::Kill,
                                                INTERIOR_SUBVIEW_FIELD,
                                                call_expr,
                                                Some(callee_decl),
                                            );
                                        }
                                    }
                                } else if !nodes_to_bump_gen.contains(&adep.node) {
                                    nodes_to_bump_gen.push(adep.node);
                                }
                                // Cross-pointer-parameter may-alias invalidation
                                // (`docs/resource-management/memory-effects.md` §4):
                                // when `kill(param_p.buffer())` / `kill(param_p)` runs on a pointer
                                // parameter `p`, any other pointer parameter `q != p` not proven
                                // `separated(p, q)` with a potentially aliasing pointee type may
                                // alias `p` and must have its views conservatively invalidated!
                                if let Some(ResourceOrigin::Param(p_slot)) =
                                    state.nodes.get(adep.node.0 as usize).map(|n| n.origin)
                                {
                                    let p_ty = self
                                        .body
                                        .locals
                                        .get(p_slot as usize)
                                        .map_or(TermId::ANY_TYPE, |m| m.ty.core);
                                    for (ni, other_node) in state.nodes.iter().enumerate() {
                                        let ResourceOrigin::Param(q_slot) = other_node.origin
                                        else {
                                            continue;
                                        };
                                        if q_slot == p_slot {
                                            continue;
                                        }
                                        let is_sep =
                                            SeparatedPair::canonical(p_slot as u16, q_slot as u16)
                                                .is_some_and(|pair| {
                                                    self.assumed_separated.contains(&pair)
                                                        || self
                                                            .output
                                                            .separated_pairs
                                                            .contains(&pair)
                                                });
                                        if is_sep {
                                            continue;
                                        }
                                        let q_ty = self
                                            .body
                                            .locals
                                            .get(q_slot as usize)
                                            .map_or(TermId::ANY_TYPE, |m| m.ty.core);
                                        if pointer_params_may_alias(self.pt.fcu, p_ty, q_ty) {
                                            let q_nid = ResourceNodeId(ni as u32);
                                            let kills_whole_q = !is_interior
                                                || pointer_kill_buffer_invalidates_target_slot(
                                                    self.pt.fcu,
                                                    p_ty,
                                                    q_ty,
                                                );
                                            if kills_whole_q {
                                                if !nodes_to_bump_gen.contains(&q_nid) {
                                                    nodes_to_bump_gen.push(q_nid);
                                                }
                                            } else {
                                                push_interior_bump(
                                                    &mut nodes_to_bump_interior_gen,
                                                    q_nid,
                                                    Projection::Whole,
                                                    1,
                                                    u8::MAX,
                                                );
                                                record_node_kill_slot(
                                                    &mut node_kill_slots,
                                                    q_nid,
                                                    u32::MAX,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                FootprintRootKind::EnvParam => {
                    // A signature numbers logical quote parameters. Calls carry a
                    // compact list of physical holes, possibly shared or elided.
                    let mut relocated = fp.clone();
                    let pool = &self.pt.fcu.pool;
                    if let ExprView::FunctionInstance { arguments, .. } =
                        self.body.expr_view(callee_expr)
                        && let Some(sig) = self.pt.fcu.decls.sigs.get(callee_decl.0)
                        && let Some((index, _)) =
                            fcu_tyres::decode_param_decls(pool, sig.type_params)
                                .iter()
                                .enumerate()
                                .filter(|(_, p)| p.sort == fcu::Sort::Runtime)
                                .nth(fp.slot as usize)
                        && let Some(&term) = pool.term_slice(arguments).get(index)
                    {
                        match pool.view(term) {
                            semantic_pool::TermData::Rigid {
                                decl,
                                sort: fcu::Sort::Runtime,
                            } => {
                                if let Some(slot) = self.rigid_env_slot(decl) {
                                    relocated.slot = slot;
                                    self.record_footprint_guarded(
                                        relocated,
                                        &state.path_facts,
                                        FootprintSite {
                                            expr: call_expr,
                                            callee: Some(callee_decl),
                                            ..Default::default()
                                        },
                                    );
                                    continue;
                                }
                            }
                            semantic_pool::TermData::Hole {
                                index: hole,
                                sort: fcu::Sort::Runtime,
                            } => {
                                relocated.slot = hole as u32;
                                if env_deps.is_empty() && self.body.env_params.is_empty() {
                                    let formals =
                                        crate::provider::inspect_fn_signature(self.pt.fcu, sig.sig)
                                            .0;
                                    if let Some(slot) =
                                        formals.iter().zip(arg_exprs).find_map(|(&formal, &arg)| {
                                            self.carried_rigid_slot(
                                                self.body.header.decl,
                                                formal,
                                                self.body.ty(arg).core,
                                                index,
                                            )
                                        })
                                    {
                                        relocated.slot = slot;
                                    }
                                }
                            }
                            semantic_pool::TermData::RuntimeGlobal(gid) => {
                                // A stateless singleton has no mutable environment storage.
                                match self.pt.fcu.runtime_origins.origin(gid) {
                                    Some(fcu::GlobalRuntimeOrigin::DefaultAllocator) => continue,
                                    Some(fcu::GlobalRuntimeOrigin::ConstAddr { .. }) => {
                                        self.check_constant_access(fp.kind, call_expr);
                                        continue;
                                    }
                                    Some(fcu::GlobalRuntimeOrigin::StaticAddr(decl)) => {
                                        if self.classify_static_read(decl)
                                            == StaticReadKind::Immutable
                                        {
                                            self.check_immutable_static_access(
                                                decl, fp.kind, call_expr,
                                            );
                                        }
                                        relocated.root_kind = FootprintRootKind::GlobalStatic;
                                        relocated.slot = decl.0;
                                    }
                                    None => {
                                        if let Some(info) = pool.global_runtime_info(gid) {
                                            relocated.root_kind = FootprintRootKind::GlobalStatic;
                                            relocated.slot = info.owner.0;
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if relocated.root_kind == FootprintRootKind::EnvParam
                        && let Some(actual_envs) = env_deps.get(relocated.slot as usize)
                    {
                        relocated_any_param_only = true;
                        for edep in actual_envs {
                            self.check_dep_valid(state, edep, call_expr);
                            let eff_field = edep.field.project(&fp.field_or_target);
                            if fp.kind == FootprintKind::Write {
                                writes.write(edep, &eff_field);
                            }
                            self.record_access_for_dep_with_field(
                                state,
                                edep,
                                fp.kind,
                                eff_field,
                                call_expr,
                                Some(callee_decl),
                            );
                        }
                    } else {
                        self.record_footprint_guarded(
                            relocated,
                            &state.path_facts,
                            FootprintSite {
                                expr: call_expr,
                                callee: Some(callee_decl),
                                drop_local: None,
                                drop_ty: None,
                            },
                        );
                    }
                }
                FootprintRootKind::RootRegion
                | FootprintRootKind::GlobalStatic
                | FootprintRootKind::ReturnSlot => {
                    self.record_footprint_guarded(
                        fp.clone(),
                        &state.path_facts,
                        FootprintSite {
                            expr: call_expr,
                            callee: Some(callee_decl),
                            drop_local: None,
                            drop_ty: None,
                        },
                    );
                }
            }
        }
        // Issue 0282: apply captured-resource invalidations from impure closure arguments passed
        // to any non-pure HOF (same-module, cross-module, or stdlib), and extend the Issue 0128
        // sibling-argument HOF guard to also invalidate enum layouts.
        let mut nodes_to_inval_layout: SmallVec<[ResourceNodeId; 4]> = SmallVec::new();
        if !contract.flags.contains(VerifyFlags::IS_PURE) {
            let formal_param_tys: Vec<TermId> = self
                .provider
                .resolve_decl_sig(self.pt, callee_decl)
                .map(|s| crate::provider::inspect_fn_signature(self.pt.fcu, s.sig).0)
                .unwrap_or_default();
            for (ci, &cb_expr) in arg_exprs.iter().enumerate() {
                if cb_expr.is_none() || cb_expr.index() >= self.body.node_count() {
                    continue;
                }
                // Only callees whose formal parameter at `ci` is actually a callable type can
                // invoke argument `ci`; polymorphic storage ops (`raw.write(*T, T)`, `Vec.push`)
                // cannot invoke an opaque `T` value.
                if let Some(&formal_ty) = formal_param_tys.get(ci)
                    && extract_callable_param_tys(self.pt.fcu, formal_ty).is_none()
                {
                    continue;
                }
                let cb_ty = self.body.ty(cb_expr).core;
                if is_pure_callable_type(self.pt.fcu, cb_ty) {
                    continue;
                }
                if let Some(invals) = self.closure_invalidations_of_expr(state, cb_expr) {
                    for (nid, kind) in invals {
                        match kind {
                            ArmInvalidationKind::Whole => {
                                if !nodes_to_bump_gen.contains(&nid) {
                                    nodes_to_bump_gen.push(nid);
                                }
                                record_node_kill_slot(&mut node_kill_slots, nid, u32::MAX);
                            }
                            ArmInvalidationKind::Interior => {
                                push_interior_bump(
                                    &mut nodes_to_bump_interior_gen,
                                    nid,
                                    Projection::Whole,
                                    1,
                                    u8::MAX,
                                );
                                record_node_kill_slot(&mut node_kill_slots, nid, u32::MAX);
                            }
                            ArmInvalidationKind::Layout => {
                                if !nodes_to_inval_layout.contains(&nid) {
                                    nodes_to_inval_layout.push(nid);
                                }
                            }
                        }
                    }
                } else if extract_callable_param_tys(self.pt.fcu, cb_ty).is_some()
                    && let Some(cdeps) = arg_deps.get(ci)
                {
                    // Opaque/indirect impure closure argument whose body is not locally known:
                    // conservatively invalidate captured non-callable mutable targets.
                    for adep in cdeps {
                        let skip_param = state
                            .nodes
                            .get(adep.node.0 as usize)
                            .and_then(|n| match n.origin {
                                ResourceOrigin::Param(p_slot) => {
                                    self.body.locals.get(p_slot as usize).map(|m| {
                                        is_callable_param_ty(self.pt.fcu, m.ty.core)
                                            || !type_may_mutate_via_arg(
                                                self.pt.fcu,
                                                m.ty.core,
                                                0,
                                                &self.view_protocol_traits,
                                            )
                                    })
                                }
                                _ => None,
                            })
                            .unwrap_or(false);
                        if !skip_param {
                            push_interior_bump(
                                &mut nodes_to_bump_interior_gen,
                                adep.node,
                                Projection::Whole,
                                1,
                                u8::MAX,
                            );
                            record_node_kill_slot(&mut node_kill_slots, adep.node, u32::MAX);
                            if !nodes_to_inval_layout.contains(&adep.node) {
                                nodes_to_inval_layout.push(adep.node);
                            }
                        }
                    }
                }
            }
        }
        // Issue 0128 (public/cross-module HOF boundary): when calling an interface-only non-pure
        // function that accepts both a `*DropType` / `*Enum` pointer argument (`pi`) and an impure
        // callback argument (`ci`) whose parameter type may alias `pi` (e.g. `pub fn run(v: *Vec<i32>,
        // f: %c fn(*Vec<i32>))`), conservatively bump `interior_generation` / `layout_epoch` on `pi`
        // so callers cannot smuggle reallocations or enum overwrites past `pub fn` boundaries
        // (`E7302`/`E7303`), while keeping `pure` callbacks and element-only callbacks exempt.
        if contract.from_interface_only && !contract.flags.contains(VerifyFlags::IS_PURE) {
            for (ci, &cb_expr) in arg_exprs.iter().enumerate() {
                if cb_expr.is_none() || cb_expr.index() >= self.body.node_count() {
                    continue;
                }
                let cb_ty = self.body.ty(cb_expr).core;
                if is_pure_callable_type(self.pt.fcu, cb_ty) {
                    continue;
                }
                let Some(cb_params) = extract_callable_param_tys(self.pt.fcu, cb_ty) else {
                    continue;
                };
                for (pi, &ptr_expr) in arg_exprs.iter().enumerate() {
                    if pi == ci || ptr_expr.is_none() || ptr_expr.index() >= self.body.node_count()
                    {
                        continue;
                    }
                    let ptr_ty = self.body.ty(ptr_expr).core;
                    let semantic_pool::TermData::Pointer(pointee) = self.pt.fcu.pool.view(ptr_ty)
                    else {
                        continue;
                    };
                    let owns_drop = type_may_own_drop_resource(self.pt.fcu, pointee, 0);
                    let is_enum_like = type_is_enum(self.pt.fcu, pointee);
                    if !owns_drop && !is_enum_like {
                        continue;
                    }
                    if cb_params
                        .iter()
                        .any(|&cb_p| pointer_params_may_alias(self.pt.fcu, ptr_ty, cb_p))
                        && let Some(pdeps) = arg_deps.get(pi)
                    {
                        for adep in pdeps {
                            if owns_drop {
                                push_interior_bump(
                                    &mut nodes_to_bump_interior_gen,
                                    adep.node,
                                    Projection::Whole,
                                    1,
                                    u8::MAX,
                                );
                                record_node_kill_slot(&mut node_kill_slots, adep.node, u32::MAX);
                            }
                            if is_enum_like && !nodes_to_inval_layout.contains(&adep.node) {
                                nodes_to_inval_layout.push(adep.node);
                            }
                        }
                    }
                }
            }
        }
        for nid in nodes_to_bump_gen {
            state.bump_generation(nid, call_expr);
        }
        for (nid, proj, min_depth, max_depth) in nodes_to_bump_interior_gen {
            state.bump_interior_generation_at(nid, &proj, min_depth, max_depth, call_expr);
        }
        // Issue 0163: re-anchor only the view-carrier local (`s`) whose elements were overwritten
        // in place (`s.fill(...)`), and ONLY when its carried dep was already valid prior to the
        // bump, so `s` itself remains usable (`s.fill(9); s.get(0)`) while every other view
        // derived from `v` or `s` (`elem_p`, `inner_p`, sibling `s2`) sees the bumped epoch (`E7302`).
        for (loc, backing_nid, pre_ig) in carried_interior_reanchors {
            if let Some(new_ig) = state
                .nodes
                .get(backing_nid.0 as usize)
                .map(|n| n.interior_generation)
                && let Some(slot_deps) = state.local_deps.get_mut(loc.index())
            {
                for dep in slot_deps.iter_mut() {
                    if dep.node == backing_nid && dep.interior_generation == Some(pre_ig) {
                        dep.interior_generation = Some(new_ig);
                    }
                }
            }
        }
        writes.apply_layouts(state, call_expr);
        for nid in nodes_to_inval_layout {
            state.invalidate_layout(nid, call_expr);
        }

        // Container write provenance propagation (`values.ref.push(local.ref)` -> `E7306`/`E7302`,
        // Issue 0102): when a mutating call writes to ANY container argument (`dst_slot`) that can
        // structurally store `other_idx`'s pointer/view argument (either via shared generic type
        // parameter instantiation like `Vec<T>.push` / `HashMap<K, V>.insert` / `raw.write`, or
        // concrete container/field type compatibility like `push_second` / `Holder { p: *i32 }`),
        // propagate provenance to ALL reachable targets (`Local`, `Param`, `GlobalStatic`, `RootRegion`).
        for &dst_slot in &written_param_slots {
            let Some(dst_deps) = arg_deps.get(dst_slot as usize) else {
                continue;
            };
            if dst_deps.is_empty() {
                continue;
            }
            let dst_arg_pointee_ty = arg_exprs
                .get(dst_slot as usize)
                .and_then(|&ae| {
                    (ae.is_some() && ae.index() < self.body.node_count()).then(|| {
                        let t = self.body.ty(ae).core;
                        match self.pt.fcu.pool.view(t) {
                            semantic_pool::TermData::Pointer(inner) => inner,
                            _ => t,
                        }
                    })
                })
                .unwrap_or(TermId::ANY_TYPE);
            if !type_can_hold_pointer_or_view(
                self.pt.fcu,
                dst_arg_pointee_ty,
                0,
                &self.view_protocol_traits,
            ) {
                continue;
            }
            let expanded_targets = self.expand_transitive_connect_targets(state, dst_deps);
            if expanded_targets.is_empty() {
                continue;
            }
            for (other_idx, other_deps) in arg_deps.iter().enumerate() {
                if other_idx as u32 == dst_slot || other_deps.is_empty() {
                    continue;
                }
                let other_arg_ty = arg_exprs
                    .get(other_idx)
                    .and_then(|&ae| {
                        (ae.is_some() && ae.index() < self.body.node_count())
                            .then(|| self.body.ty(ae).core)
                    })
                    .unwrap_or(TermId::ANY_TYPE);
                let store_kind = classify_container_store(
                    self.pt.fcu,
                    callee_decl,
                    dst_slot,
                    other_idx as u32,
                    dst_arg_pointee_ty,
                    other_arg_ty,
                    &self.view_protocol_traits,
                );
                // A private body summary already relocates each concrete
                // parameter connection above. A write is not a capture.
                if store_kind == ContainerStoreKind::None
                    || (store_kind == ContainerStoreKind::ConcreteView
                        && !contract.from_interface_only)
                {
                    continue;
                }
                // When a destination can contain the pointee but not the
                // pointer itself, transfer the views inside the value rather
                // than connecting the address of its stack slot.
                let mut carried = DepSet::new();
                let other_deps = if let semantic_pool::TermData::Pointer(inner) =
                    self.pt.fcu.pool.view(other_arg_ty)
                    && !container_can_contain_value_type_inner(
                        self.pt.fcu,
                        dst_arg_pointee_ty,
                        other_arg_ty,
                        0,
                        &mut ContainmentSearch::default(),
                        None,
                    )
                    && container_can_contain_value_type_inner(
                        self.pt.fcu,
                        dst_arg_pointee_ty,
                        inner,
                        0,
                        &mut ContainmentSearch::default(),
                        None,
                    ) {
                    for d in other_deps {
                        if let Some(ResourceOrigin::Local(l)) =
                            state.nodes.get(d.node.0 as usize).map(|n| n.origin)
                            && !d.indirect_deref
                            && !d.loaded_ptr
                            && d.interior_generation.is_none()
                        {
                            for dep in &state.local_deps[l.index()] {
                                insert_dep(&mut carried, dep.clone());
                            }
                        } else {
                            insert_dep(&mut carried, d.clone());
                        }
                    }
                    &carried
                } else {
                    other_deps
                };
                let emit_param_connect = store_kind == ContainerStoreKind::ConcreteView;
                for &dst_nid in &expanded_targets {
                    let Some(dnode_origin) = state.nodes.get(dst_nid.0 as usize).map(|n| n.origin)
                    else {
                        continue;
                    };
                    // A receiver and the owners of its existing views can
                    // both appear in the destination closure (including in
                    // the seeds for a borrowed temporary). Only infer a
                    // concrete store into a typed target that could itself
                    // contain the value or the destination. Explicit Connect
                    // edges above still follow all reachable storage.
                    let storage = match dnode_origin {
                        ResourceOrigin::Local(loc) => self.body.locals.get(loc.index()),
                        ResourceOrigin::Param(i) => self.body.locals.get(i as usize),
                        _ => None,
                    };
                    if store_kind == ContainerStoreKind::ConcreteView
                        && let Some(meta) = storage
                        && !self.may_store_in(meta.ty.core, dst_arg_pointee_ty, other_arg_ty)
                    {
                        continue;
                    }
                    match dnode_origin {
                        ResourceOrigin::Local(loc) => {
                            let loc_ty = self
                                .body
                                .locals
                                .get(loc.index())
                                .map_or(TermId::VOID, |m| m.ty.core);
                            if type_can_hold_pointer_or_view(
                                self.pt.fcu,
                                loc_ty,
                                0,
                                &self.view_protocol_traits,
                            ) {
                                let dst_depth = Self::local_scope_depth(state, loc);
                                let dst_desc = self.describe_resource(ResourceOrigin::Local(loc));
                                self.check_scoped_stack_escape(
                                    state, other_deps, dst_depth, call_expr, &dst_desc,
                                );
                                if let Some(slot_deps) = state.local_deps.get_mut(loc.index()) {
                                    for od in other_deps {
                                        let mut connected = od.clone();
                                        connected.from_connect = true;
                                        insert_dep(slot_deps, connected);
                                    }
                                }
                            }
                        }
                        ResourceOrigin::Param(caller_dst) => {
                            for sdep in other_deps {
                                let Some(snode) = state.nodes.get(sdep.node.0 as usize) else {
                                    continue;
                                };
                                match snode.origin {
                                    ResourceOrigin::Local(l) => {
                                        if self.try_mark_reported(
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            call_expr,
                                            sdep.node.0,
                                        ) {
                                            let local_desc =
                                                self.describe_resource(ResourceOrigin::Local(l));
                                            let dst_desc = self.describe_resource(
                                                ResourceOrigin::Param(caller_dst),
                                            );
                                            self.emit_error_with_notes(
                                                call_expr,
                                                None,
                                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                                format!(
                                                    "cannot store pointer or view referencing {local_desc} into external storage ({dst_desc}) via call to `{}`: local address escapes scope",
                                                    self.decl_short_name(callee_decl)
                                                ),
                                                Vec::new(),
                                            );
                                        }
                                    }
                                    ResourceOrigin::Temporary(_) => {
                                        if self.try_mark_reported(
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            call_expr,
                                            sdep.node.0,
                                        ) {
                                            let dst_desc = self.describe_resource(
                                                ResourceOrigin::Param(caller_dst),
                                            );
                                            self.emit_error_with_notes(
                                                call_expr,
                                                None,
                                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                                format!(
                                                    "cannot store temporary pointer or view into external storage ({dst_desc}) via call to `{}`: temporary address escapes scope",
                                                    self.decl_short_name(callee_decl)
                                                ),
                                                Vec::new(),
                                            );
                                        }
                                    }
                                    ResourceOrigin::Param(caller_src)
                                        if emit_param_connect
                                            && caller_src != caller_dst
                                            && !caller_params_share_generic_store_tparam(
                                                self.pt.fcu,
                                                self.body.header.decl,
                                                caller_dst,
                                                caller_src,
                                            ) =>
                                    {
                                        if let Some(cap) =
                                            self.param_captured.get_mut(caller_src as usize)
                                        {
                                            *cap = true;
                                        }
                                        self.record_footprint_guarded(
                                            FootprintEntry {
                                                kind: FootprintKind::Connect,
                                                root_kind: FootprintRootKind::Param,
                                                slot: caller_src,
                                                field_or_target: Projection::ConnectTarget(
                                                    caller_dst,
                                                ),
                                            },
                                            &state.path_facts,
                                            FootprintSite {
                                                expr: call_expr,
                                                callee: Some(callee_decl),
                                                ..Default::default()
                                            },
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                        ResourceOrigin::GlobalStatic(_) | ResourceOrigin::RootRegion(_) => {
                            for sdep in other_deps {
                                let Some(snode) = state.nodes.get(sdep.node.0 as usize) else {
                                    continue;
                                };
                                match snode.origin {
                                    ResourceOrigin::Local(l) => {
                                        if self.try_mark_reported(
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            call_expr,
                                            sdep.node.0,
                                        ) {
                                            let local_desc =
                                                self.describe_resource(ResourceOrigin::Local(l));
                                            let dst_desc = self.describe_resource(dnode_origin);
                                            self.emit_error_with_notes(
                                                call_expr,
                                                None,
                                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                                format!(
                                                    "cannot store pointer or view referencing {local_desc} into {dst_desc} via call to `{}`: local address escapes scope",
                                                    self.decl_short_name(callee_decl)
                                                ),
                                                Vec::new(),
                                            );
                                        }
                                    }
                                    ResourceOrigin::Temporary(_) => {
                                        if self.try_mark_reported(
                                            diag_code::LOCAL_ADDRESS_ESCAPE,
                                            call_expr,
                                            sdep.node.0,
                                        ) {
                                            let dst_desc = self.describe_resource(dnode_origin);
                                            self.emit_error_with_notes(
                                                call_expr,
                                                None,
                                                diag_code::LOCAL_ADDRESS_ESCAPE,
                                                format!(
                                                    "cannot store temporary pointer or view into {dst_desc} via call to `{}`: temporary address escapes scope",
                                                    self.decl_short_name(callee_decl)
                                                ),
                                                Vec::new(),
                                            );
                                        }
                                    }
                                    ResourceOrigin::Param(caller_src) if emit_param_connect => {
                                        if let Some(cap) =
                                            self.param_captured.get_mut(caller_src as usize)
                                        {
                                            *cap = true;
                                        }
                                        self.record_footprint_guarded(
                                            FootprintEntry {
                                                kind: FootprintKind::Connect,
                                                root_kind: FootprintRootKind::Param,
                                                slot: caller_src,
                                                field_or_target: FootprintEntry::WHOLE_SLOT,
                                            },
                                            &state.path_facts,
                                            FootprintSite {
                                                expr: call_expr,
                                                callee: Some(callee_decl),
                                                ..Default::default()
                                            },
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        // If callee has non-param-only memory effect (or no explicit footprint entries),
        // fold callee's aggregate `MemoryEffect` and `PurityTier`. When footprints were NOT
        // relocated onto caller's direct pointer params, never copy callee's `ArgMem*` verbatim
        // onto a caller whose own parameters may differ (Issue 0032).
        if ho_instantiated_effects {
            // Higher-order `CallOutcomesParam` effects and purity have already been
            // instantiated precisely from each actual callback's `CallSpec`.
        } else if !relocated_any_param_only
            || matches!(
                contract.memory_effect,
                MemoryEffect::ReadOnly | MemoryEffect::Unknown
            )
        {
            let folded_mem = if !relocated_any_param_only {
                match contract.memory_effect {
                    MemoryEffect::ArgMemRead => MemoryEffect::ReadOnly,
                    MemoryEffect::ArgMemReadWrite => MemoryEffect::Unknown,
                    other => other,
                }
            } else {
                contract.memory_effect
            };
            self.output.memory_effect = join_memory_effect(self.output.memory_effect, folded_mem);
            self.output.purity_tier =
                join_purity_tier(self.output.purity_tier, contract.purity_tier);
            if (contract.purity_tier as u8) < (PurityTier::P4 as u8)
                && self.impure_call_site.is_none()
            {
                self.impure_call_site = Some((call_expr, Some(callee_decl)));
            }
        } else {
            // Even when all param footprints relocated to private locals, honor callee's purity cap
            // for system/alloc effects if any were not captured in footprint.
            if (contract.purity_tier as u8) <= (PurityTier::P1 as u8) {
                self.output.purity_tier =
                    join_purity_tier(self.output.purity_tier, contract.purity_tier);
                if self.impure_call_site.is_none() {
                    self.impure_call_site = Some((call_expr, Some(callee_decl)));
                }
            }
        }

        // Relocate callee return `ReachabilityEdge`s onto caller argument `ViewDep`s!
        let call_ret_ty = self.body.ty(call_expr).core;
        let mut ret_deps = DepSet::new();
        if has_call_view_param {
            if type_may_carry_view(self.pt.fcu, call_ret_ty, &self.view_protocol_traits)
                || type_may_contain_closure(self.pt.fcu, call_ret_ty, 0)
            {
                for g in SignatureGuarantee::decode(guarantees) {
                    match g {
                        SignatureGuarantee::CallViewParam(fn_slot, arg_slots) => {
                            let fn_expr = arg_exprs
                                .get(fn_slot as usize)
                                .copied()
                                .unwrap_or(ExprId::NONE);
                            let (cb_spec, outer_ret_deps) =
                                self.extract_call_spec_for_expr(state, fn_expr);
                            if cb_spec.is_known {
                                union_deps(&mut ret_deps, &outer_ret_deps);
                                fn collect_param_indices(
                                    vt: &ViewTerm,
                                    out: &mut SmallVec<[u32; 4]>,
                                ) {
                                    match vt {
                                        ViewTerm::Reach(ViewSlot::Param(i))
                                        | ViewTerm::Cell {
                                            slot: ViewSlot::Param(i),
                                            ..
                                        }
                                        | ViewTerm::RefCell {
                                            slot: ViewSlot::Param(i),
                                            ..
                                        } => {
                                            if !out.contains(i) {
                                                out.push(*i);
                                            }
                                        }
                                        ViewTerm::Union(items) => {
                                            for item in items {
                                                collect_param_indices(item, out);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                let mut ret_params = SmallVec::<[u32; 4]>::new();
                                collect_param_indices(&cb_spec.ret_view, &mut ret_params);
                                for pi in ret_params {
                                    if let Some(&mapped_slot) = arg_slots.get(pi as usize)
                                        && mapped_slot != u32::MAX
                                        && let Some(actuals) = arg_deps.get(mapped_slot as usize)
                                    {
                                        union_deps(&mut ret_deps, actuals);
                                    }
                                }
                            } else {
                                // Opaque unknown callback: conservatively propagate callback + arg views.
                                if let Some(fdeps) = arg_deps.get(fn_slot as usize) {
                                    union_deps(&mut ret_deps, fdeps);
                                }
                                for &mapped_slot in arg_slots {
                                    if mapped_slot != u32::MAX
                                        && let Some(actuals) = arg_deps.get(mapped_slot as usize)
                                    {
                                        union_deps(&mut ret_deps, actuals);
                                    }
                                }
                            }
                        }
                        SignatureGuarantee::Reach(slot, _)
                        | SignatureGuarantee::ReachDeref(slot, _) => {
                            if let Some(actuals) = arg_deps.get(slot as usize) {
                                union_deps(&mut ret_deps, actuals);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        for edge in if has_call_view_param {
            &[][..]
        } else {
            contract.reachability.as_slice()
        } {
            match edge.source_kind {
                ReachSourceKind::Param => {
                    let is_parametric = edge.field_index == PARAMETRIC_ELEM_PROVENANCE_FIELD
                        || edge.field_index == PARAMETRIC_VALUE_PROVENANCE_FIELD;
                    if is_parametric
                        && !type_can_hold_pointer_or_view(
                            self.pt.fcu,
                            call_ret_ty,
                            0,
                            &self.view_protocol_traits,
                        )
                    {
                        continue;
                    }
                    // A concrete non-view return value (e.g. `bool`, `Tuple<usize>`, `Simd<u32, 4>`)
                    // cannot carry a borrowed pointer or memory view — EXCEPT when the callee
                    // explicitly declares `&param` reachability on a concrete nominal descriptor
                    // handle (e.g. `StackPool.acquire_stack -> &self !StackPoolErr StackSlot`,
                    // DR-0018 / Issue 0330).
                    let ret_may_carry_view =
                        type_may_carry_view(self.pt.fcu, call_ret_ty, &self.view_protocol_traits);
                    let is_explicit_handle_reach = !ret_may_carry_view
                        && !is_parametric
                        && callee_sig_returns_concrete_nominal(self.pt.fcu, callee_decl);
                    if !ret_may_carry_view && !is_explicit_handle_reach {
                        continue;
                    }
                    // A zero-sized `*void` temporary (e.g. `VariadicCollector` with `Tmp = void`)
                    // carries no backing storage and cannot alias a non-`*void` returned value.
                    let arg_is_void_ptr =
                        arg_exprs.get(edge.param_slot as usize).is_some_and(|&ae| {
                            ae.is_some()
                                && ae.index() < self.body.node_count()
                                && matches!(
                                    self.pt.fcu.pool.view(self.body.ty(ae).core),
                                    semantic_pool::TermData::Pointer(inner) if inner == TermId::VOID
                                )
                        });
                    if arg_is_void_ptr
                        && !matches!(
                            self.pt.fcu.pool.view(call_ret_ty),
                            semantic_pool::TermData::Pointer(inner) if inner == TermId::VOID
                        )
                    {
                        continue;
                    }
                    let is_deref_elem = edge.field_index.is_deref_value()
                        || edge.field_index == PARAMETRIC_ELEM_PROVENANCE_FIELD;
                    let arg_is_rvalue_addr =
                        arg_exprs.get(edge.param_slot as usize).is_some_and(|&ae| {
                            let mut cur = ae;
                            for _ in 0..8 {
                                if cur.is_none() || cur.index() >= self.body.node_count() {
                                    break;
                                }
                                match self.body.expr_view(cur) {
                                    ExprView::Block { result, .. }
                                    | ExprView::CallPrep { result, .. }
                                        if result.is_some() =>
                                    {
                                        cur = result;
                                    }
                                    ExprView::AddressOf(inner) => {
                                        return self.resolve_root_local(inner).is_none();
                                    }
                                    _ => break,
                                }
                            }
                            false
                        });
                    if let Some(actuals) = arg_deps.get(edge.param_slot as usize) {
                        for (adep_idx, adep) in actuals.iter().enumerate() {
                            if is_deref_elem && !arg_is_rvalue_addr {
                                if let Some(node) = state.nodes.get(adep.node.0 as usize) {
                                    if let ResourceOrigin::Local(loc) = node.origin {
                                        if let Some(carried) =
                                            state.local_deps.get(loc.index()).cloned()
                                        {
                                            for cdep in carried {
                                                // Issue 0079: validate carried deps BEFORE
                                                // propagating and NEVER overwrite an existing
                                                // `interior_generation` with a fresher node epoch!
                                                self.check_dep_valid(state, &cdep, call_expr);
                                                let mut propagated = cdep.clone();
                                                if !edge.field_index.is_deref_value()
                                                    && propagated.interior_generation.is_none()
                                                    && let Some(cnode) =
                                                        state.nodes.get(cdep.node.0 as usize)
                                                {
                                                    propagated.interior_generation =
                                                        Some(cnode.interior_generation);
                                                    propagated.buffer_depth = 1;
                                                }
                                                if edge.strength == DepStrength::LayoutStable {
                                                    propagated.strength = DepStrength::LayoutStable;
                                                }
                                                // Issue #0414: preserve abstract symbolic trait views (`&Self.as(Trait).view(self)`)
                                                // across generic trait bounds (`T :- Trait`) so distinct `spec fn` views remain
                                                // distinct even when one has a default implementation.
                                                if cdep.abstract_view.is_none()
                                                    && !cdep.loaded_ptr
                                                    && !cdep.indirect_deref
                                                    && let ExprView::TraitMethod {
                                                        interface: trait_decl,
                                                        subject,
                                                        ..
                                                    } = self.body.expr_view(callee_expr)
                                                    && matches!(
                                                        self.pt.fcu.pool.view(subject.core),
                                                        semantic_pool::TermData::Rigid { .. }
                                                            | semantic_pool::TermData::Bound { .. }
                                                    )
                                                {
                                                    let view_ord =
                                                        SignatureGuarantee::decode(guarantees)
                                                            .find_map(|g| match g {
                                                                SignatureGuarantee::ReachView(
                                                                    slot,
                                                                    ord,
                                                                ) if slot == edge.param_slot => {
                                                                    Some(ord)
                                                                }
                                                                _ => None,
                                                            });
                                                    if let Some(ord) = view_ord {
                                                        propagated.abstract_view =
                                                            Some((trait_decl, ord));
                                                    }
                                                }
                                                insert_dep(&mut ret_deps, propagated);
                                            }
                                        }
                                        continue;
                                    }
                                }
                            }
                            let mut propagated = adep.clone();
                            // An element transferred out of a parameter slot carries its
                            // contents, not the address of that slot. Only discharge a
                            // generation retired by this call. Indexing can reach
                            // the slot indirectly.
                            // Already connected views retain their backing dependencies.
                            if edge.field_index == PARAMETRIC_ELEM_PROVENANCE_FIELD
                                && !adep.from_connect
                                && let Some(node) = state.nodes.get(adep.node.0 as usize)
                                && matches!(node.origin, ResourceOrigin::Param(_))
                                && node.interior_gen_bump_expr == call_expr
                                && SignatureGuarantee::decode(guarantees).any(|g| {
                                    matches!(
                                        g,
                                        SignatureGuarantee::KillInterior(slot)
                                            | SignatureGuarantee::KillAllocation(slot)
                                            | SignatureGuarantee::KillInteriorPath(slot, _)
                                            | SignatureGuarantee::KillAllocationPath(slot, _)
                                            if slot == edge.param_slot
                                    )
                                })
                            {
                                propagated.interior_generation = None;
                                propagated.nested = false;
                                propagated.field = PARAMETRIC_ELEM_PROVENANCE_FIELD;
                            }
                            let actual = arg_exprs
                                .get(edge.param_slot as usize)
                                .copied()
                                .filter(|ae| ae.is_some() && ae.index() < self.body.node_count());
                            let ptr_ty = actual
                                .map(|ae| self.body.ty(ae).core)
                                .filter(|&ty| type_is_pointer(self.pt.fcu, ty));
                            let arg_is_ptr = ptr_ty.is_some();
                            // Issue #0387 / #0406: when a call kills a parameter's own interior
                            // buffer (e.g. `Condvar.wait_while` or `append(wrap(v.ref)) ->
                            // &h.buffer() *u32`) and returns a view anchored in that same
                            // parameter slot, re-anchor the returned view to the post-call
                            // generation ONLY when:
                            // 1. the input dep was valid before this call (no laundering stale views),
                            // 2. this call actually bumped the node's interior generation,
                            // 3. `edge.param_slot` is the SOLE slot that killed this node during
                            //    this call (so aliased sibling arguments cannot be refreshed), and
                            // 4. the callee declared an interior/allocation kill on `edge.param_slot`.
                            let input_was_valid = pre_call_interior_valid
                                .get(edge.param_slot as usize)
                                .and_then(|v| v.get(adep_idx))
                                .copied()
                                .unwrap_or(false);
                            let sole_killing_slot = node_kill_slots
                                .get(&adep.node)
                                .is_some_and(|slots| slots.as_slice() == [edge.param_slot]);
                            let slot_declared_kill =
                                SignatureGuarantee::decode(guarantees).any(|g| {
                                    matches!(
                                        g,
                                        SignatureGuarantee::KillInterior(slot)
                                            | SignatureGuarantee::KillAllocation(slot)
                                            | SignatureGuarantee::KillInteriorPath(slot, _)
                                            | SignatureGuarantee::KillAllocationPath(slot, _)
                                            if slot == edge.param_slot
                                    )
                                }) || contract.footprint.iter().any(|fp| {
                                    fp.kind == FootprintKind::Kill
                                        && fp.root_kind == FootprintRootKind::Param
                                        && fp.slot == edge.param_slot
                                        && fp.field_or_target.is_interior()
                                });
                            if !arg_is_ptr
                                && !adep.from_connect
                                && adep.interior_generation.is_some()
                                && input_was_valid
                                && sole_killing_slot
                                && slot_declared_kill
                                && let Some(node) = state.nodes.get(adep.node.0 as usize)
                                && node.interior_gen_bump_expr == call_expr
                            {
                                propagated.interior_generation = Some(node.view_generation(adep));
                            }
                            let addr_root_local =
                                actual.and_then(|ae| match self.body.expr_view(ae) {
                                    ExprView::AddressOf(inner) => {
                                        self.resolve_root_local(inner).map(|(l, _)| l)
                                    }
                                    _ => None,
                                });
                            let carried_local = addr_root_local.or_else(|| {
                                state
                                    .nodes
                                    .get(adep.node.0 as usize)
                                    .and_then(|n| match n.origin {
                                        ResourceOrigin::Local(loc) => Some(loc),
                                        _ => None,
                                    })
                            });
                            if arg_is_ptr
                                && let Some(loc) = carried_local
                                && self.body.locals.get(loc.index()).is_some_and(|m| {
                                    type_may_carry_view(
                                        self.pt.fcu,
                                        m.ty.core,
                                        &self.view_protocol_traits,
                                    )
                                })
                                && let Some(carried) = state.local_deps.get(loc.index()).cloned()
                            {
                                // Issue 0079: a `*self` method on a view-carrier local (e.g.
                                // `OccupiedEntry.get(*self) -> &self.map.buffer() *V`) borrows
                                // through the view's carried container deps (including enum
                                // variant bindings whose `AddressOf` carries `slot_layout_deps`);
                                // validate and propagate those deps without laundering stale epochs!
                                for cdep in carried {
                                    self.check_dep_valid(state, &cdep, call_expr);
                                    let mut c_prop = cdep.clone();
                                    if c_prop.interior_generation.is_none()
                                        && let Some(cnode) = state.nodes.get(cdep.node.0 as usize)
                                    {
                                        c_prop.interior_generation =
                                            Some(cnode.interior_generation);
                                        c_prop.buffer_depth = 1;
                                    }
                                    if edge.strength == DepStrength::LayoutStable {
                                        c_prop.strength = DepStrength::LayoutStable;
                                    }
                                    insert_dep(&mut ret_deps, c_prop);
                                }
                            }
                            // Per `docs/resource-management/reachability.md:40`:
                            // `PARAMETRIC_ELEM_PROVENANCE_FIELD` transfers the element's external
                            // view provenance without binding the container's own buffer epoch
                            // (so `Atomic.load`, `raw.replace`, `Vec.get` extracted elements are
                            // not invalidated when a closure/mutation touches `*self`!).
                            // A direct slot reborrow from inline storage has no buffer
                            // generation of its own. Never erase a generation already
                            // carried by the input, including one borrowed from a container.
                            let is_direct_inline_root = addr_root_local.is_some_and(|l| {
                                state.local_nodes.get(l.index()) == Some(&adep.node)
                            }) || state
                                .nodes
                                .get(adep.node.0 as usize)
                                .is_some_and(|n| matches!(n.origin, ResourceOrigin::Param(_)));
                            let is_slot_reborrow = ptr_ty.is_some_and(|ptr| {
                                is_inline_slot_reborrow(
                                    self.pt,
                                    ptr,
                                    call_ret_ty,
                                    &self.view_protocol_traits,
                                )
                            });
                            let slot_only = edge.field_index == Projection::Whole
                                && edge.strength == DepStrength::Alive
                                && adep.strength == DepStrength::Alive
                                && !matches!(adep.field, Projection::DerefPath(_))
                                && adep.interior_generation.is_none()
                                && adep.rebind_generation.is_none()
                                && !adep.indirect_deref
                                && !adep.loaded_ptr
                                && !adep.from_connect
                                && is_direct_inline_root
                                && is_slot_reborrow;
                            if slot_only
                                && let Some(ptr) = ptr_ty
                                && let semantic_pool::TermData::Pointer(slot_ty) =
                                    self.pt.fcu.pool.view(ptr)
                                && type_may_own_drop_resource(self.pt.fcu, slot_ty, 0)
                                && let Some(node) = state.nodes.get(adep.node.0 as usize)
                            {
                                propagated.rebind_generation = Some(node.rebind_generation);
                            }
                            if is_explicit_handle_reach {
                                propagated.explicit_handle = true;
                                if let Some(node) = state.nodes.get(adep.node.0 as usize) {
                                    propagated.rebind_generation = Some(node.rebind_generation);
                                }
                            }
                            // Copying/reading a value via `DEREF_VALUE_PROVENANCE_FIELD` (e.g.
                            // `(*T).clone()`, `Slice.clone()`) preserves the dereferenced value's
                            // existing `interior_generation` and `buffer_depth` without entering
                            // an interior buffer level (Issue 0188).
                            if !slot_only
                                && !propagated.explicit_handle
                                && !edge.field_index.is_deref_value()
                                && arg_is_ptr
                                && edge.field_index != PARAMETRIC_ELEM_PROVENANCE_FIELD
                                && let Some(node) = state.nodes.get(adep.node.0 as usize)
                            {
                                if propagated.interior_generation.is_none() {
                                    propagated.nested =
                                        SignatureGuarantee::decode(guarantees).any(|g| {
                                            matches!(g, SignatureGuarantee::ReachNested(slot) if slot == edge.param_slot)
                                        });
                                    propagated.buffer_depth = if propagated.nested { 2 } else { 1 };
                                    propagated.interior_generation =
                                        Some(node.view_generation(&propagated));
                                } else if arg_is_ptr && !is_slot_reborrow && adep.buffer_depth >= 1
                                {
                                    let was_valid = node.interior_invalidation(adep).is_none();
                                    propagated.buffer_depth = adep.buffer_depth.saturating_add(1);
                                    if was_valid && adep.buffer_depth == 1 {
                                        propagated.interior_generation =
                                            Some(node.nested_generation);
                                    }
                                }
                            }
                            if edge.field_index != ReachabilityEdge::WHOLE_SLOT
                                && edge.field_index != DEREF_VALUE_PROVENANCE_FIELD
                                && edge.field_index != PARAMETRIC_ELEM_PROVENANCE_FIELD
                                && edge.field_index != PARAMETRIC_VALUE_PROVENANCE_FIELD
                            {
                                propagated.field = adep.field.project(&edge.field_index);
                            }
                            // Preserve value provenance across inferred helper contracts.
                            // A copied element can carry borrowed data without borrowing
                            // the caller's stack slot. Do not change an existing reborrow.
                            if is_deref_elem
                                && arg_is_ptr
                                && adep.interior_generation.is_none()
                                && !adep.loaded_ptr
                                && !adep.indirect_deref
                                && let Some(ResourceOrigin::Param(slot)) =
                                    state.nodes.get(adep.node.0 as usize).map(|n| n.origin)
                                && type_is_pointer(
                                    self.pt.fcu,
                                    self.body.locals[slot as usize].ty.core,
                                )
                                && let Some(path) = propagated.field.indices()
                            {
                                propagated.field = if path.is_empty()
                                    && edge.field_index == PARAMETRIC_ELEM_PROVENANCE_FIELD
                                {
                                    PARAMETRIC_ELEM_PROVENANCE_FIELD
                                } else {
                                    Projection::deref_fields(path)
                                };
                            }
                            if edge.strength == DepStrength::LayoutStable {
                                propagated.strength = DepStrength::LayoutStable;
                            }
                            // A whole-slot reborrow inherits the source permission.
                            // LLVM argmem classification below also accounts for the
                            // callee's effects and cannot serve as a permission bit.
                            propagated.loaded_ptr |= is_parametric
                                || edge.field_index != ReachabilityEdge::WHOLE_SLOT
                                || !arg_is_ptr;
                            let by_val_is_carried_view = !arg_is_ptr
                                && !adep.field_aliased
                                && !adep.from_connect
                                && actual.is_some_and(|ae| {
                                    let arg_ty = self.body.ty(ae).core;
                                    type_may_carry_view(
                                        self.pt.fcu,
                                        arg_ty,
                                        &self.view_protocol_traits,
                                    ) && !matches!(
                                        state.nodes.get(adep.node.0 as usize).map(|n| n.origin),
                                        Some(ResourceOrigin::Local(loc))
                                            if matches!(self.body.expr_view(ae), ExprView::Local(l) if l == loc)
                                    )
                                });
                            // An inline allocation view retains the owner's field
                            // path for invalidation, not the caller's permissions.
                            let direct_allocation = arg_is_ptr
                                && !is_parametric
                                && !adep.loaded_ptr
                                && !adep.indirect_deref
                                && !adep.field_aliased
                                && !adep.from_connect
                                && SignatureGuarantee::decode(guarantees).any(|g| {
                                    matches!(g, SignatureGuarantee::ReachAllocation(slot, path)
                                        if slot == edge.param_slot
                                            && !edge.field_index.is_deref_value()
                                            && edge.field_index.indices() == Some(path))
                                });
                            if (is_parametric
                                || edge.field_index != ReachabilityEdge::WHOLE_SLOT
                                || !arg_is_ptr)
                                && adep.interior_generation.is_none()
                                && !by_val_is_carried_view
                                && !direct_allocation
                            {
                                propagated.field_aliased = true;
                            }
                            // Reachability alone cannot prove that a returned pointer
                            // still lies within the input object's bounds.
                            if self.value_receiver
                                || contract.memory_effect != MemoryEffect::None
                                || edge.field_index.is_deref_value()
                                || is_parametric
                            {
                                propagated.indirect_deref = true;
                            }
                            // Issue #0414: preserve abstract symbolic trait views (`&Self.as(Trait).view(self)`)
                            // across generic trait bounds (`T :- Trait`) so distinct `spec fn` views remain
                            // distinct even when one has a default implementation. Only tag when the
                            // argument dep is a direct receiver place (not already carrying an outer
                            // abstract view or loaded via pointer dereference).
                            if adep.abstract_view.is_none()
                                && !adep.loaded_ptr
                                && !adep.indirect_deref
                                && let ExprView::TraitMethod {
                                    interface: trait_decl,
                                    subject,
                                    ..
                                } = self.body.expr_view(callee_expr)
                                && matches!(
                                    self.pt.fcu.pool.view(subject.core),
                                    semantic_pool::TermData::Rigid { .. }
                                        | semantic_pool::TermData::Bound { .. }
                                )
                            {
                                let view_ord =
                                    SignatureGuarantee::decode(guarantees).find_map(|g| match g {
                                        SignatureGuarantee::ReachView(slot, ord)
                                            if slot == edge.param_slot =>
                                        {
                                            Some(ord)
                                        }
                                        _ => None,
                                    });
                                if let Some(ord) = view_ord {
                                    propagated.abstract_view = Some((trait_decl, ord));
                                }
                            }
                            insert_dep(&mut ret_deps, propagated);
                        }
                    }
                }
                ReachSourceKind::Constant => {
                    insert_dep(
                        &mut ret_deps,
                        ViewDep {
                            node: state.constant_node,
                            generation: 0,
                            interior_generation: None,
                            nested: false,
                            rebind_generation: None,
                            layout_epoch: 0,
                            field: FootprintEntry::WHOLE_SLOT,
                            strength: DepStrength::Alive,
                            origin_expr: call_expr,
                            indirect_deref: false,
                            from_connect: false,
                            loaded_ptr: false,
                            field_aliased: false,
                            buffer_depth: 0,
                            abstract_view: None,
                            explicit_handle: false,
                        },
                    );
                }
                ReachSourceKind::Global => {
                    let nid = state.get_or_alloc_static(DeclId(edge.param_slot));
                    let node = &state.nodes[nid.0 as usize];
                    insert_dep(
                        &mut ret_deps,
                        ViewDep {
                            node: nid,
                            generation: node.generation,
                            interior_generation: Some(node.interior_generation),
                            nested: false,
                            rebind_generation: None,
                            layout_epoch: node.layout_epoch,
                            field: edge.field_index.clone(),
                            strength: edge.strength,
                            origin_expr: call_expr,
                            indirect_deref: false,
                            from_connect: false,
                            loaded_ptr: false,
                            field_aliased: false,
                            buffer_depth: 0,
                            abstract_view: None,
                            explicit_handle: false,
                        },
                    );
                }
                ReachSourceKind::Heap => {
                    let hid = state.alloc_heap_node(call_expr);
                    insert_dep(
                        &mut ret_deps,
                        ViewDep {
                            node: hid,
                            generation: 0,
                            interior_generation: None,
                            nested: false,
                            rebind_generation: None,
                            layout_epoch: 0,
                            field: edge.field_index.clone(),
                            strength: edge.strength,
                            origin_expr: call_expr,
                            indirect_deref: false,
                            from_connect: false,
                            loaded_ptr: false,
                            field_aliased: false,
                            buffer_depth: 0,
                            abstract_view: None,
                            explicit_handle: false,
                        },
                    );
                }
                ReachSourceKind::EnvParam => {
                    if !type_may_carry_view(self.pt.fcu, call_ret_ty, &self.view_protocol_traits) {
                        continue;
                    }
                    let mut resolved_deps = DepSet::new();
                    let mut resolved_from_term = false;
                    let mut physical_env_slot = edge.param_slot;
                    if let ExprView::FunctionInstance { arguments, .. } =
                        self.body.expr_view(callee_expr)
                        && let Some(sig) = self.pt.fcu.decls.sigs.get(callee_decl.0)
                        && let Some((index, _)) =
                            fcu_tyres::decode_param_decls(&self.pt.fcu.pool, sig.type_params)
                                .iter()
                                .enumerate()
                                .filter(|(_, p)| p.sort == fcu::Sort::Runtime)
                                .nth(edge.param_slot as usize)
                        && let Some(&term) = self.pt.fcu.pool.term_slice(arguments).get(index)
                    {
                        match self.pt.fcu.pool.view(term) {
                            semantic_pool::TermData::RuntimeGlobal(gid) => {
                                resolved_from_term = true;
                                match self.pt.fcu.runtime_origins.origin(gid) {
                                    Some(fcu::GlobalRuntimeOrigin::DefaultAllocator) => {
                                        // Default global heap allocator is immortal mutable
                                        // storage (not read-only `constant_node`), so leaked
                                        // allocations may escape and remain writable.
                                    }
                                    Some(fcu::GlobalRuntimeOrigin::ConstAddr { .. }) => {
                                        insert_dep(
                                            &mut resolved_deps,
                                            ViewDep {
                                                node: state.constant_node,
                                                generation: 0,
                                                interior_generation: None,
                                                nested: false,
                                                rebind_generation: None,
                                                layout_epoch: 0,
                                                field: FootprintEntry::WHOLE_SLOT,
                                                strength: DepStrength::Alive,
                                                origin_expr: call_expr,
                                                indirect_deref: false,
                                                from_connect: false,
                                                loaded_ptr: false,
                                                field_aliased: false,
                                                buffer_depth: 0,
                                                abstract_view: None,
                                                explicit_handle: false,
                                            },
                                        );
                                    }
                                    Some(fcu::GlobalRuntimeOrigin::StaticAddr(decl)) => {
                                        let nid = state.get_or_alloc_static(decl);
                                        let node = &state.nodes[nid.0 as usize];
                                        insert_dep(
                                            &mut resolved_deps,
                                            ViewDep {
                                                node: nid,
                                                generation: node.generation,
                                                interior_generation: Some(node.interior_generation),
                                                nested: false,
                                                rebind_generation: None,
                                                layout_epoch: node.layout_epoch,
                                                field: edge.field_index.clone(),
                                                strength: edge.strength,
                                                origin_expr: call_expr,
                                                indirect_deref: false,
                                                from_connect: false,
                                                loaded_ptr: false,
                                                field_aliased: false,
                                                buffer_depth: 0,
                                                abstract_view: None,
                                                explicit_handle: false,
                                            },
                                        );
                                    }
                                    None => {}
                                }
                            }
                            semantic_pool::TermData::Rigid {
                                decl,
                                sort: fcu::Sort::Runtime,
                            } => {
                                if let Some(slot) = self.rigid_env_slot(decl)
                                    && let Some(&nid) = state.env_param_nodes.get(slot as usize)
                                    && let Some(node) = state.nodes.get(nid.0 as usize)
                                {
                                    resolved_from_term = true;
                                    insert_dep(
                                        &mut resolved_deps,
                                        ViewDep {
                                            node: nid,
                                            generation: node.generation,
                                            interior_generation: Some(node.interior_generation),
                                            nested: false,
                                            rebind_generation: Some(node.rebind_generation),
                                            layout_epoch: node.layout_epoch,
                                            field: edge.field_index.clone(),
                                            strength: edge.strength,
                                            origin_expr: call_expr,
                                            indirect_deref: false,
                                            from_connect: false,
                                            loaded_ptr: false,
                                            field_aliased: false,
                                            buffer_depth: 0,
                                            abstract_view: None,
                                            explicit_handle: false,
                                        },
                                    );
                                }
                            }
                            semantic_pool::TermData::Hole {
                                index: hole,
                                sort: fcu::Sort::Runtime,
                            } => {
                                physical_env_slot = hole as u32;
                            }
                            _ => {}
                        }
                    }
                    if !resolved_from_term {
                        if let Some(actual_envs) = env_deps.get(physical_env_slot as usize) {
                            union_deps(&mut resolved_deps, actual_envs);
                        } else if let Some(&arg0) = arg_exprs.first()
                            && arg0.is_some()
                            && arg0.index() < self.body.tys.envs.len()
                        {
                            let arg0_env = self.body.tys.envs[arg0.index()];
                            if arg0_env != semantic_pool::RuntimeEnvId::EMPTY {
                                self.collect_runtime_env_deps(
                                    state,
                                    arg0_env,
                                    call_expr,
                                    &mut resolved_deps,
                                );
                            }
                        }
                    }
                    for edep in &resolved_deps {
                        let mut propagated = edep.clone();
                        if edge.strength == DepStrength::LayoutStable {
                            propagated.strength = DepStrength::LayoutStable;
                        }
                        // Reachability alone cannot prove that a returned pointer
                        // still lies within the input object's bounds.
                        if self.value_receiver
                            || contract.memory_effect != MemoryEffect::None
                            || edge.field_index.is_deref_value()
                        {
                            propagated.loaded_ptr = true;
                            propagated.field_aliased = true;
                            propagated.indirect_deref = true;
                        }
                        if edge.field_index != FootprintEntry::WHOLE_SLOT
                            && !edge.field_index.is_deref_value()
                        {
                            propagated.field = propagated.field.project(&edge.field_index);
                        }
                        insert_dep(&mut ret_deps, propagated);
                    }
                }
            }
        }
        // Issue 0095: if an effectful callee called inside enclosing `EffectHandle` frames returns
        // a `builtin.Continuation`, that continuation may invoke effects handled by those enclosing
        // frames and must not outlive them!
        if !self.active_handler_frames.is_empty()
            && contract.effect_row != TermId::EMPTY_ROW
            && type_may_contain_continuation(self.pt.fcu, call_ret_ty, 0)
        {
            for &enclosing_nid in &self.active_handler_frames {
                insert_dep(
                    &mut ret_deps,
                    ViewDep {
                        node: enclosing_nid,
                        generation: 0,
                        interior_generation: None,
                        nested: false,
                        rebind_generation: None,
                        layout_epoch: 0,
                        field: FootprintEntry::WHOLE_SLOT,
                        strength: DepStrength::Alive,
                        origin_expr: call_expr,
                        indirect_deref: false,
                        from_connect: false,
                        loaded_ptr: false,
                        field_aliased: false,
                        buffer_depth: 0,
                        abstract_view: None,
                        explicit_handle: false,
                    },
                );
            }
        }
        ret_deps
    }

    fn view_term_for_origin(origin: ResourceOrigin) -> ViewTerm {
        match origin {
            ResourceOrigin::Constant => ViewTerm::Root(MemoryRootKind::Constant),
            ResourceOrigin::GlobalStatic(d) => ViewTerm::Reach(ViewSlot::GlobalStatic(d.0)),
            ResourceOrigin::Param(i) => ViewTerm::param(i),
            ResourceOrigin::EnvParam(i) => ViewTerm::env_param(i),
            ResourceOrigin::Local(l) => ViewTerm::Reach(ViewSlot::Local(l.0)),
            ResourceOrigin::Temporary(e) => ViewTerm::Reach(ViewSlot::Temporary(e.0)),
            ResourceOrigin::HeapAlloc(e) => ViewTerm::Reach(ViewSlot::HeapAlloc(e.0)),
            ResourceOrigin::RootRegion(r) => ViewTerm::Root(r),
        }
    }

    fn extract_call_spec_for_expr(
        &mut self,
        state: &TwoGraphState,
        expr: ExprId,
    ) -> (CallSpec, DepSet) {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return (CallSpec::opaque_default(), DepSet::new());
        }
        if let Some(spec) = self.closure_call_specs.get(&expr).cloned() {
            let outer = self
                .closure_ret_outer_deps
                .get(&expr)
                .cloned()
                .unwrap_or_default();
            return (spec, outer);
        }
        match self.body.expr_view(expr) {
            ExprView::Local(loc) => {
                if let Some(spec) = self
                    .local_call_specs
                    .get(loc.index())
                    .and_then(|s| s.clone())
                {
                    let outer = self
                        .local_closure_ret_outer_deps
                        .get(loc.index())
                        .cloned()
                        .unwrap_or_default();
                    return (spec, outer);
                }
            }
            ExprView::Block {
                statements, result, ..
            } if statements.is_empty() && result.is_some() => {
                return self.extract_call_spec_for_expr(state, result);
            }
            _ => {}
        }
        if let Some(decl) = extract_direct_callee_decl(self.body, expr)
            && let Ok(contract) = self
                .oracle
                .resolve_callee(self.pt, self.caller_module, decl)
        {
            let mut outcomes = Vec::new();
            let mut any_param_connect = false;
            for fp in &contract.footprint {
                let vt = match fp.root_kind {
                    FootprintRootKind::Param => ViewTerm::param(fp.slot),
                    FootprintRootKind::EnvParam => ViewTerm::env_param(fp.slot),
                    FootprintRootKind::RootRegion => {
                        let root = MemoryRootKind::from_u8(fp.slot as u8)
                            .unwrap_or(MemoryRootKind::External);
                        ViewTerm::Root(root)
                    }
                    FootprintRootKind::GlobalStatic => {
                        ViewTerm::Reach(ViewSlot::GlobalStatic(fp.slot))
                    }
                    FootprintRootKind::ReturnSlot => ViewTerm::Empty,
                };
                match fp.kind {
                    FootprintKind::Read => outcomes.push(CallEffectItem::Read(vt)),
                    FootprintKind::Write => outcomes.push(CallEffectItem::Write(vt)),
                    FootprintKind::Kill => outcomes.push(CallEffectItem::Kill(vt)),
                    FootprintKind::System => outcomes.push(CallEffectItem::System),
                    FootprintKind::Connect => {
                        if fp.root_kind == FootprintRootKind::Param {
                            any_param_connect = true;
                        }
                        let dst = match fp.field_or_target {
                            Projection::ConnectTarget(d) => ViewTerm::param(d),
                            _ => ViewTerm::Root(MemoryRootKind::External),
                        };
                        outcomes.push(CallEffectItem::Connect { src: vt, dst });
                    }
                    _ => {}
                }
            }
            let mut ret_terms = Vec::new();
            for edge in &contract.reachability {
                if edge.source_kind == ReachSourceKind::Param {
                    ret_terms.push(ViewTerm::param(edge.param_slot));
                }
            }
            let ret_view = ViewTerm::union(ret_terms);
            let borrows_any_arg = !self.callable_borrows_of_expr(state, expr).is_empty()
                || !matches!(ret_view, ViewTerm::Empty);
            let spec = CallSpec {
                mode: CallMode::Repeatable,
                returns_only: !any_param_connect,
                nonescaping_args: !any_param_connect && !borrows_any_arg,
                immortal_reach: true,
                required_caps: SmallVec::new(),
                outcomes,
                ret_view,
                is_known: true,
            };
            return (spec, DepSet::new());
        }
        let mut spec = CallSpec::opaque_default();
        if let Some(borrows) = self.expr_callable_borrows.get(&expr)
            && !borrows.is_empty()
        {
            spec.nonescaping_args = false;
        }
        (spec, DepSet::new())
    }

    fn check_refined_field_call_contract(
        &mut self,
        state: &TwoGraphState,
        struct_decl: DeclId,
        field_idx: u32,
        init_expr: ExprId,
    ) {
        let bits = self
            .pt
            .fcu
            .field_call_contracts
            .read()
            .get(&(struct_decl, field_idx))
            .copied()
            .unwrap_or(0);
        if bits == 0 {
            return;
        }
        let (actual, _) = self.extract_call_spec_for_expr(state, init_expr);
        let required = CallSpec {
            mode: if bits & FIELD_CALL_REPEATABLE != 0 {
                CallMode::Repeatable
            } else {
                CallMode::Once
            },
            returns_only: bits & crate::ho_dosl::FIELD_CALL_RETURNS_ONLY != 0,
            nonescaping_args: bits & FIELD_CALL_NONESCAPING != 0,
            immortal_reach: bits & FIELD_CALL_IMMORTAL_REACH != 0,
            is_known: false,
            ..CallSpec::default()
        };
        if let Err(violation) = check_sub_contract(&actual, &required, &self.view_rel)
            && self.try_mark_reported(diag_code::LOCAL_ADDRESS_ESCAPE, init_expr, field_idx)
        {
            let detail = match violation {
                SubContractViolation::NotRepeatable => "repeatable",
                SubContractViolation::ArgMayEscape => "nonescaping_args",
                SubContractViolation::NotImmortalReach => "sub_view(itself'reach, .immortal)",
                SubContractViolation::ReturnViewTooWide => "return view bound",
                SubContractViolation::EffectExceedsBound => "outcomes bound",
            };
            self.emit_error_with_notes(
                init_expr,
                None,
                diag_code::LOCAL_ADDRESS_ESCAPE,
                format!(
                    "callable does not satisfy refined field contract `{detail}` on field #{field_idx} of `{}`",
                    self.decl_short_name(struct_decl)
                ),
                Vec::new(),
            );
        }
    }

    // An observation is valid at a join only when every possible origin
    // proves it. Loading an unrelated pointer loses the base's permissions.
    fn proves_ghost_fact(
        &mut self,
        state: &TwoGraphState,
        d: &ViewDep,
        fact: SignatureGuarantee<'_>,
    ) -> bool {
        if d.loaded_ptr || d.from_connect {
            return false;
        }
        let Some(node) = state.nodes.get(d.node.0 as usize) else {
            return false;
        };
        match fact {
            SignatureGuarantee::GhostWritable(_) => match node.origin {
                ResourceOrigin::Param(a) => {
                    self.reach_facts.writable.contains(&a)
                        || self.cap_store.entails(
                            &self.view_rel,
                            &ViewTerm::param(a),
                            CapKind::Writable,
                        )
                }
                ResourceOrigin::Local(l) => self
                    .body
                    .locals
                    .get(l.index())
                    .is_some_and(|m| m.flags.contains(body_ir::LocalFlags::MUTABLE)),
                ResourceOrigin::GlobalStatic(decl) => {
                    self.classify_static_read(decl) != StaticReadKind::Immutable
                }
                _ => false,
            },
            SignatureGuarantee::GhostReadOnly(_) => match node.origin {
                ResourceOrigin::Param(a) => {
                    self.reach_facts.read_only.contains(&a)
                        || self.cap_store.entails(
                            &self.view_rel,
                            &ViewTerm::param(a),
                            CapKind::ReadOnly,
                        )
                }
                ResourceOrigin::Constant => true,
                ResourceOrigin::GlobalStatic(decl) => {
                    self.classify_static_read(decl) == StaticReadKind::Immutable
                }
                ResourceOrigin::Local(l) => self
                    .body
                    .locals
                    .get(l.index())
                    .is_some_and(|m| !m.flags.contains(body_ir::LocalFlags::MUTABLE)),
                _ => false,
            },
            SignatureGuarantee::GhostAlignment(_, n)
                if !d.indirect_deref
                    && d.interior_generation.is_none()
                    && d.field == FootprintEntry::WHOLE_SLOT =>
            {
                match node.origin {
                    ResourceOrigin::Param(a) => {
                        self.reach_facts.alignment.get(&a).is_some_and(|&v| v >= n)
                            || self.cap_store.entails(
                                &self.view_rel,
                                &ViewTerm::param(a),
                                CapKind::Align(n),
                            )
                    }
                    ResourceOrigin::Local(l) => self
                        .body
                        .locals
                        .get(l.index())
                        .and_then(|m| self.provider.stack_layout(self.pt, m.ty.core))
                        .is_some_and(|layout| layout.align >= u64::from(n)),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn verify_reach_requirements(
        &mut self,
        state: &TwoGraphState,
        call: ExprId,
        decl: DeclId,
        args: &[DepSet],
        expressions: &[ExprId],
        receiver: Option<(&DepSet, ExprId)>,
    ) {
        let Some(sig) = self.provider.resolve_decl_sig(self.pt, decl) else {
            return;
        };
        if sig.result_guarantees.is_empty() {
            return;
        }
        let get = |slot: u32| {
            if slot == 0 && receiver.is_some() {
                return receiver;
            }
            let index = slot as usize - usize::from(receiver.is_some());
            Some((args.get(index)?, *expressions.get(index)?))
        };
        let pool = &self.pt.fcu.pool;
        for g in SignatureGuarantee::decode(pool.extra_slice(sig.result_guarantees)) {
            if let SignatureGuarantee::GhostWritable(slot)
            | SignatureGuarantee::GhostReadOnly(slot)
            | SignatureGuarantee::GhostAlignment(slot, _) = g
            {
                let proved = get(slot).is_some_and(|(deps, _)| {
                    !deps.is_empty() && deps.iter().all(|d| self.proves_ghost_fact(state, d, g))
                });
                if !proved
                    && self.try_mark_reported(diag_code::LOCAL_REACHABILITY_VIOLATION, call, slot)
                {
                    let field = if matches!(g, SignatureGuarantee::GhostAlignment(..)) {
                        "alignment"
                    } else {
                        "mutability"
                    };
                    self.emit_error_with_notes(
                        call,
                        None,
                        diag_code::LOCAL_REACHABILITY_VIOLATION,
                        format!(
                            "cannot prove `ghost.{field}` for argument {} of `{}`",
                            slot + 1,
                            self.decl_short_name(decl)
                        ),
                        Vec::new(),
                    );
                }
                continue;
            }
            if let SignatureGuarantee::NonescapingArgs(slot)
            | SignatureGuarantee::ReturnsOnly(slot) = g
            {
                let only = matches!(g, SignatureGuarantee::ReturnsOnly(_));
                if let Some((_, arg_expr)) = get(slot) {
                    let (actual, _) = self.extract_call_spec_for_expr(state, arg_expr);
                    let required = CallSpec {
                        nonescaping_args: !only,
                        returns_only: only,
                        ..CallSpec::default()
                    };
                    let check_res = if only || actual.is_known || actual.nonescaping_args {
                        check_sub_contract(&actual, &required, &self.view_rel)
                    } else {
                        // Opaque callable parameter without `requires nonescaping_args(f)`
                        // cannot satisfy `nonescaping_args` unless proven non-borrowing.
                        let borrows = self.callable_borrows_of_expr(state, arg_expr);
                        if !borrows.is_empty() {
                            Err(SubContractViolation::ArgMayEscape)
                        } else {
                            Ok(())
                        }
                    };
                    if check_res.is_err()
                        && self.try_mark_reported(diag_code::LOCAL_ADDRESS_ESCAPE, call, slot)
                    {
                        self.emit_error_with_notes(
                            call,
                            None,
                            diag_code::LOCAL_ADDRESS_ESCAPE,
                            format!(
                                "cannot prove `{}` for argument {} of `{}`",
                                if only {
                                    "returns_only"
                                } else {
                                    "nonescaping_args"
                                },
                                slot + 1,
                                self.decl_short_name(decl)
                            ),
                            Vec::new(),
                        );
                    }
                }
                continue;
            }
            let (slot, bound, target_root, name) = match g {
                SignatureGuarantee::ReachStatic(a) => {
                    (a, None, Some(MemoryRootKind::Immortal), "reach_static")
                }
                SignatureGuarantee::ReachSubset(a, b) => (a, Some(b), None, "reach_subset"),
                SignatureGuarantee::SubView(a, b) => (a, Some(b), None, "sub_view"),
                SignatureGuarantee::SubViewRoot(a, root_raw) => {
                    let root =
                        MemoryRootKind::from_u8(root_raw as u8).unwrap_or(MemoryRootKind::Immortal);
                    let label = if root == MemoryRootKind::Immortal {
                        "reach_static"
                    } else {
                        "sub_view"
                    };
                    (a, None, Some(root), label)
                }
                _ => continue,
            };
            let proved = get(slot).is_some_and(|(deps, expr)| {
                if bound == Some(slot) {
                    return true;
                }
                if deps.is_empty() {
                    // Missing provenance for a carrier is unknown, not the empty set.
                    return self.body.tys.cores.get(expr.index()).is_some_and(|&ty| {
                        // Concrete closure environments are classified by their
                        // captures, including the empty environment.
                        !type_may_carry_view(self.pt.fcu, ty, &self.view_protocol_traits)
                            && !is_opaque_type_param(self.pt.fcu, ty)
                            && self
                                .body
                                .tys
                                .envs
                                .get(expr.index())
                                .is_none_or(|env| *env == semantic_pool::RuntimeEnvId::EMPTY)
                    });
                }
                // A may-union on the right does not prove that every alternative
                // is present. Only a single definite root can witness containment.
                let rhs = bound.and_then(get).and_then(|(ds, _)| match ds.as_slice() {
                    [d] if !d.loaded_ptr && !d.indirect_deref => Some(d.node),
                    _ => None,
                });
                deps.iter().all(|d| {
                    if d.loaded_ptr || d.indirect_deref {
                        return false;
                    }
                    let Some(node) = state.nodes.get(d.node.0 as usize) else {
                        return false;
                    };
                    let lhs_term = Self::view_term_for_origin(node.origin);
                    match (bound, target_root) {
                        (None, Some(root)) => self
                            .view_rel
                            .entails_sub_view(&lhs_term, &ViewTerm::Root(root)),
                        (Some(_), _) => rhs.is_some_and(|root_node| {
                            if d.node == root_node {
                                return true;
                            }
                            state.nodes.get(root_node.0 as usize).is_some_and(|rn| {
                                let rhs_term = Self::view_term_for_origin(rn.origin);
                                self.view_rel.entails_sub_view(&lhs_term, &rhs_term)
                            })
                        }),
                        _ => false,
                    }
                })
            });
            if !proved && self.try_mark_reported(diag_code::LOCAL_ADDRESS_ESCAPE, call, slot) {
                self.emit_error_with_notes(
                    call,
                    None,
                    diag_code::LOCAL_ADDRESS_ESCAPE,
                    format!(
                        "cannot prove `{name}` for argument {} of `{}`",
                        slot + 1,
                        self.decl_short_name(decl)
                    ),
                    Vec::new(),
                );
            }
        }
    }

    // A direct address designates the local slot. Environment
    // dependencies additionally attached to its TypeRef keep the
    // witnesses alive but are not alternative pointee addresses.
    fn address_origins(
        &self,
        state: &TwoGraphState,
        deps: &[ViewDep],
        arg: Option<ExprId>,
    ) -> DepSet {
        let root = arg
            .filter(|id| id.is_some() && id.index() < self.body.node_count())
            .and_then(|id| match self.body.expr_view(id) {
                ExprView::AddressOf(inner) => self
                    .resolve_root_local(inner)
                    .map(|(l, _)| state.local_nodes[l.index()]),
                _ => None,
            });
        let direct = root.filter(|nid| {
            deps.iter()
                .any(|d| d.node == *nid && d.rebind_generation.is_none())
        });
        deps.iter()
            .filter(|d| direct.is_none() || d.rebind_generation.is_none() || Some(d.node) == direct)
            .cloned()
            .collect()
    }

    fn verify_separated(
        &mut self,
        state: &TwoGraphState,
        left: &[ViewDep],
        right: &[ViewDep],
        expr: ExprId,
        call_ctx: Option<SeparatedCallContext>,
        direct_args: Option<(ExprId, ExprId)>,
    ) {
        let primary_span = self.expr_span(expr);
        let arg_pair = call_ctx
            .map(|c| (c.arg_a_expr, c.arg_b_expr))
            .or(direct_args);
        let callee_info = call_ctx.map(|c| {
            (
                self.decl_short_name(c.callee),
                self.callee_param_name(c.callee, c.param_a),
                self.callee_param_name(c.callee, c.param_b),
            )
        });

        let left = self.address_origins(state, left, arg_pair.map(|(l, _)| l));
        let right = self.address_origins(state, right, arg_pair.map(|(_, r)| r));
        let (left, right) = (left.as_slice(), right.as_slice());

        // Issue 0178 & #0413: `requires separated(a, b)` is a positive must-prove obligation
        // (relied upon for LLVM `noalias`). Empty provenance cannot prove disjointness UNLESS
        // the empty operand is a `carried_view(...)` whose actual value has a provably
        // non-carrying scalar type (empty carried dependencies).
        if left.is_empty() || right.is_empty() {
            let left_empty_carried = left.is_empty()
                && arg_pair.is_some_and(|(ae, _)| {
                    self.is_proven_empty_carried_operand(ae, call_ctx.is_some_and(|c| c.carried_a))
                });
            let right_empty_carried = right.is_empty()
                && arg_pair.is_some_and(|(_, be)| {
                    self.is_proven_empty_carried_operand(be, call_ctx.is_some_and(|c| c.carried_b))
                });
            if left_empty_carried || right_empty_carried {
                return;
            }
            if self.try_mark_reported(diag_code::SEPARATED_UNPROVEN, expr, u32::MAX) {
                let msg = if let Some((ref cname, ref ca, ref cb)) = callee_info {
                    format!(
                        "cannot prove memory separation for `{ca}` and `{cb}` in call to `{cname}`: view provenance is unknown and may alias"
                    )
                } else {
                    "cannot prove memory separation `separated(...)`: view provenance is unknown and may alias"
                        .to_string()
                };
                let mut notes = Vec::new();
                if let Some((ref cname, ref ca, ref cb)) = callee_info {
                    self.push_help(
                        &mut notes,
                        format!(
                            "`{cname}` requires `separated({ca}, {cb})` (arguments must have provably disjoint origins)"
                        ),
                    );
                }
                self.emit_error_with_notes(expr, None, diag_code::SEPARATED_UNPROVEN, msg, notes);
            }
            return;
        }

        for ld in left {
            for rd in right {
                let l_orig = state.nodes.get(ld.node.0 as usize).map(|n| n.origin);
                let r_orig = state.nodes.get(rd.node.0 as usize).map(|n| n.origin);
                let both_direct =
                    !ld.indirect_deref && !rd.indirect_deref && !ld.loaded_ptr && !rd.loaded_ptr;
                match (l_orig, r_orig) {
                    (Some(ResourceOrigin::Local(a)), Some(ResourceOrigin::Local(b)))
                        if a != b && both_direct =>
                    {
                        // Distinct local stack slots with direct addresses are provably disjoint.
                    }
                    (Some(ResourceOrigin::Temporary(a)), Some(ResourceOrigin::Temporary(b)))
                        if a != b && both_direct =>
                    {
                        // Distinct stack temporaries / by-value `dyn_box` slots with direct
                        // addresses are provably disjoint.
                    }
                    (Some(ResourceOrigin::Local(_)), Some(ResourceOrigin::Temporary(_)))
                    | (Some(ResourceOrigin::Temporary(_)), Some(ResourceOrigin::Local(_)))
                        if both_direct =>
                    {
                        // Direct stack locals and fresh stack temporaries occupy disjoint slots.
                    }
                    (
                        Some(ResourceOrigin::GlobalStatic(a)),
                        Some(ResourceOrigin::GlobalStatic(b)),
                    ) if a != b && both_direct => {
                        // Distinct static globals with direct addresses are provably disjoint.
                    }
                    (
                        Some(ResourceOrigin::Local(_) | ResourceOrigin::Temporary(_)),
                        Some(
                            ResourceOrigin::Param(_)
                            | ResourceOrigin::EnvParam(_)
                            | ResourceOrigin::GlobalStatic(_),
                        ),
                    )
                    | (
                        Some(
                            ResourceOrigin::Param(_)
                            | ResourceOrigin::EnvParam(_)
                            | ResourceOrigin::GlobalStatic(_),
                        ),
                        Some(ResourceOrigin::Local(_) | ResourceOrigin::Temporary(_)),
                    ) if both_direct
                        || matches!(l_orig, Some(ResourceOrigin::Local(_)))
                            && !ld.indirect_deref
                            && !ld.loaded_ptr
                            && matches!(
                                r_orig,
                                Some(ResourceOrigin::Param(_) | ResourceOrigin::EnvParam(_))
                            )
                        || matches!(r_orig, Some(ResourceOrigin::Local(_)))
                            && !rd.indirect_deref
                            && !rd.loaded_ptr
                            && matches!(
                                l_orig,
                                Some(ResourceOrigin::Param(_) | ResourceOrigin::EnvParam(_))
                            ) =>
                    {
                        // A caller cannot initially point into a fresh stack local.
                        // Publishing its address through a parameter is itself an
                        // escape error. This also covers loads from caller storage,
                        // but never a pointer loaded from the local itself.
                    }
                    (
                        Some(ResourceOrigin::Param(_) | ResourceOrigin::EnvParam(_)),
                        Some(ResourceOrigin::Param(_) | ResourceOrigin::EnvParam(_)),
                    ) => {
                        let pcount = self.body.header.param_count as u32;
                        let a = match l_orig.unwrap() {
                            ResourceOrigin::Param(i) => i,
                            ResourceOrigin::EnvParam(e) => pcount + e,
                            _ => unreachable!(),
                        };
                        let b = match r_orig.unwrap() {
                            ResourceOrigin::Param(i) => i,
                            ResourceOrigin::EnvParam(e) => pcount + e,
                            _ => unreachable!(),
                        };
                        if a == b {
                            // Same parameter: disjoint ONLY for direct sub-field addresses on
                            // distinct fields (`p.x` vs `p.y`), NEVER loaded pointer fields (`pr.a` vs `pr.b`)!
                            let distinct_fields = both_direct && ld.field.disjoint(&rd.field);
                            if !distinct_fields {
                                let key = ld.node.0.wrapping_mul(31) ^ rd.node.0;
                                if !self.try_mark_reported(diag_code::SEPARATED_UNPROVEN, expr, key)
                                {
                                    continue;
                                }
                                let p_name = self.param_name(a);
                                let msg = if let Some((ref cname, ref ca, ref cb)) = callee_info {
                                    format!(
                                        "memory separation violation: arguments for `{ca}` and `{cb}` in call to `{cname}` alias the same parameter `{p_name}`"
                                    )
                                } else {
                                    format!(
                                        "memory separation `separated({p_name}, {p_name})` falsified: both views refer to the same parameter `{p_name}`"
                                    )
                                };
                                let mut notes = Vec::new();
                                if let Some((ae, be)) = arg_pair {
                                    if let Some(sp) = self.valid_expr_span(ae)
                                        && sp != primary_span
                                    {
                                        self.push_note_span(
                                            &mut notes,
                                            sp,
                                            format!("first aliased view of `{p_name}` passed here"),
                                        );
                                    }
                                    if let Some(sp) = self.valid_expr_span(be)
                                        && sp != primary_span
                                    {
                                        self.push_note_span(
                                            &mut notes,
                                            sp,
                                            format!(
                                                "second view aliases the same parameter `{p_name}` here"
                                            ),
                                        );
                                    }
                                }
                                if let Some((ref cname, ref ca, ref cb)) = callee_info {
                                    self.push_help(
                                        &mut notes,
                                        format!(
                                            "`{cname}` requires `separated({ca}, {cb})` (arguments must point to disjoint memory)"
                                        ),
                                    );
                                }
                                self.emit_error_with_notes(
                                    expr,
                                    None,
                                    diag_code::SEPARATED_UNPROVEN,
                                    msg,
                                    notes,
                                );
                            }
                        } else if let Some(pair) = SeparatedPair::canonical(a as u16, b as u16) {
                            let lhs_term = Self::view_term_for_origin(l_orig.unwrap());
                            let rhs_term = Self::view_term_for_origin(r_orig.unwrap());
                            if both_direct
                                && (self.assumed_separated.contains(&pair)
                                    || self.view_rel.entails_separated(&lhs_term, &rhs_term))
                            {
                                if !self.output.separated_pairs.contains(&pair) {
                                    self.output.separated_pairs.push(pair);
                                }
                            } else {
                                let key = (pair.param_a as u32) << 16 | (pair.param_b as u32);
                                if !self.try_mark_reported(diag_code::SEPARATED_UNPROVEN, expr, key)
                                {
                                    continue;
                                }
                                let pa_name = self.param_name(pair.param_a as u32);
                                let pb_name = self.param_name(pair.param_b as u32);
                                let msg = if let Some((ref cname, ref ca, ref cb)) = callee_info {
                                    format!(
                                        "cannot prove `separated({pa_name}, {pb_name})` required for `{ca}` and `{cb}` in call to `{cname}`: parameters `{pa_name}` and `{pb_name}` may alias"
                                    )
                                } else {
                                    format!(
                                        "cannot prove `separated({pa_name}, {pb_name})`: parameters `{pa_name}` and `{pb_name}` may alias"
                                    )
                                };
                                let mut notes = Vec::new();
                                if let Some((ae, be)) = arg_pair {
                                    if let Some(sp) = self.valid_expr_span(ae)
                                        && sp != primary_span
                                    {
                                        self.push_note_span(
                                            &mut notes,
                                            sp,
                                            format!("view derived from `{pa_name}` passed here"),
                                        );
                                    }
                                    if let Some(sp) = self.valid_expr_span(be)
                                        && sp != primary_span
                                    {
                                        self.push_note_span(
                                            &mut notes,
                                            sp,
                                            format!("view derived from `{pb_name}` passed here"),
                                        );
                                    }
                                }
                                if let Some((ref cname, ref ca, ref cb)) = callee_info {
                                    self.push_help(
                                        &mut notes,
                                        format!(
                                            "callee `{cname}` requires `separated({ca}, {cb})`"
                                        ),
                                    );
                                }
                                self.push_help(
                                    &mut notes,
                                    format!(
                                        "help: add `requires separated({pa_name}, {pb_name})` to the enclosing function's `where` clause"
                                    ),
                                );
                                self.emit_error_with_notes(
                                    expr,
                                    None,
                                    diag_code::SEPARATED_UNPROVEN,
                                    msg,
                                    notes,
                                );
                            }
                        }
                    }
                    (Some(a), Some(b)) if a == b => {
                        // Same root: disjoint ONLY for direct non-indirected sub-field addresses
                        // (e.g. `pt.x.ref` vs `pt.y.ref`), NEVER loaded pointer fields!
                        let distinct_fields = both_direct && ld.field.disjoint(&rd.field);
                        if !distinct_fields {
                            let key = ld.node.0.wrapping_mul(31) ^ rd.node.0;
                            if !self.try_mark_reported(diag_code::SEPARATED_UNPROVEN, expr, key) {
                                continue;
                            }
                            let root_desc = self.describe_resource(a);
                            let msg = if let Some((ref cname, ref ca, ref cb)) = callee_info {
                                format!(
                                    "memory separation violation: arguments for `{ca}` and `{cb}` in call to `{cname}` alias the same {root_desc}"
                                )
                            } else {
                                format!(
                                    "memory separation obligation `separated(...)` falsified: both views refer to the same {root_desc}"
                                )
                            };
                            let mut notes = Vec::new();
                            if let Some((ae, be)) = arg_pair {
                                if let Some(sp) = self.valid_expr_span(ae)
                                    && sp != primary_span
                                {
                                    self.push_note_span(
                                        &mut notes,
                                        sp,
                                        format!("first aliased view of {root_desc} passed here"),
                                    );
                                }
                                if let Some(sp) = self.valid_expr_span(be)
                                    && sp != primary_span
                                {
                                    self.push_note_span(
                                        &mut notes,
                                        sp,
                                        format!("second view aliases the same {root_desc} here"),
                                    );
                                }
                            }
                            if let Some((ref cname, ref ca, ref cb)) = callee_info {
                                self.push_help(
                                    &mut notes,
                                    format!(
                                        "callee `{cname}` requires `separated({ca}, {cb})` (disjoint memory views)"
                                    ),
                                );
                            }
                            self.emit_error_with_notes(
                                expr,
                                None,
                                diag_code::SEPARATED_UNPROVEN,
                                msg,
                                notes,
                            );
                        }
                    }
                    // Issue 0178: strict default-deny! Any other origin pair (`Param` vs
                    // `EnvParam`, `EnvParam` vs `EnvParam`, `GlobalStatic` vs `Param`,
                    // `GlobalStatic` vs `EnvParam`, `RootRegion` vs anything, or any indirected
                    // pointer load) is NOT proven disjoint and MUST be rejected with `E7307`.
                    (l_o, r_o) => {
                        let key = ld.node.0.wrapping_mul(31) ^ rd.node.0;
                        if !self.try_mark_reported(diag_code::SEPARATED_UNPROVEN, expr, key) {
                            continue;
                        }
                        let l_desc = l_o
                            .map(|o| self.describe_resource(o))
                            .unwrap_or_else(|| "unknown storage".to_string());
                        let r_desc = r_o
                            .map(|o| self.describe_resource(o))
                            .unwrap_or_else(|| "unknown storage".to_string());
                        let msg = if let Some((ref cname, ref ca, ref cb)) = callee_info {
                            format!(
                                "cannot prove memory separation for `{ca}` and `{cb}` in call to `{cname}`: views from {l_desc} and {r_desc} may alias"
                            )
                        } else {
                            format!(
                                "cannot prove memory separation `separated(...)`: views from {l_desc} and {r_desc} may alias"
                            )
                        };
                        let mut notes = Vec::new();
                        if let Some((ae, be)) = arg_pair {
                            if let Some(sp) = self.valid_expr_span(ae)
                                && sp != primary_span
                            {
                                self.push_note_span(
                                    &mut notes,
                                    sp,
                                    format!("first view from {l_desc} passed here"),
                                );
                            }
                            if let Some(sp) = self.valid_expr_span(be)
                                && sp != primary_span
                            {
                                self.push_note_span(
                                    &mut notes,
                                    sp,
                                    format!("second view from {r_desc} passed here"),
                                );
                            }
                        }
                        if let Some((ref cname, ref ca, ref cb)) = callee_info {
                            self.push_help(
                                &mut notes,
                                format!(
                                    "callee `{cname}` requires `separated({ca}, {cb})` (arguments must have provably disjoint origins)"
                                ),
                            );
                        }
                        self.emit_error_with_notes(
                            expr,
                            None,
                            diag_code::SEPARATED_UNPROVEN,
                            msg,
                            notes,
                        );
                    }
                }
            }
        }
    }

    fn bind_pattern_deps(
        &mut self,
        state: &mut TwoGraphState,
        pat: PatId,
        scrutinee_deps: &[ViewDep],
        scrutinee_node: Option<&(ResourceNodeId, Projection)>,
        scrutinee_is_ptr: bool,
        inside_variant: bool,
        scrutinee_ty: TermId,
        site: ExprId,
    ) {
        if pat.is_none() || pat.index() >= self.body.patterns.len() {
            return;
        }
        match self.body.pat_view(pat) {
            PatView::Observe { local, inner } | PatView::Binding { local, inner } => {
                let is_observe = matches!(self.body.pat_view(pat), PatView::Observe { .. });
                // Issue 0093 Part B: top-level `PatView::Observe` (`!inside_variant`) binds a
                // non-owning synthetic observer (`s_loc`) aliasing the scrutinee in-place (e.g.
                // `[_, ...rest]` calling `list_pattern_view_rest(s_loc.ref, ...)` on `Vec`/
                // `VecDeque`). Alias `local_nodes[s_loc]` directly to `scrutinee_node` without
                // pushing `s_loc` into `state.scopes` (so exiting the arm never kills the
                // scrutinee), ensuring views borrowed from `s_loc.ref` inherit `scrutinee_node`'s
                // `interior_generation`!
                if is_observe
                    && !inside_variant
                    && !scrutinee_is_ptr
                    && let Some(&(nid, _)) = scrutinee_node
                    && let Some(slot) = state.local_nodes.get_mut(local.index())
                {
                    *slot = nid;
                } else {
                    state.declare_local(local, site);
                }
                let mut deps: DepSet = scrutinee_deps.iter().cloned().collect();
                // A scalar moved out by a value pattern cannot carry a sibling's
                // pointer. The address of the binding still tracks its slot below.
                if !scrutinee_is_ptr
                    && !is_observe
                    && let Some(ty) = self.body.locals.get(local.index()).map(|m| m.ty.core)
                    && !is_opaque_type_param(self.pt.fcu, ty)
                    && !type_may_carry_view(self.pt.fcu, ty, &self.view_protocol_traits)
                    && !type_may_contain_closure(self.pt.fcu, ty, 0)
                {
                    deps.retain(|d| d.explicit_handle);
                }
                let mut slot_layout_deps = DepSet::new();
                // Any pattern binding inside an enum variant has an in-place address tied to the
                // enclosing enum node's `LayoutStable` epoch (`n.ref` -> `E7303` on enum overwrite).
                // When matching through a pointer (`e.ref match { .S(s) => ... }`), the bound
                // value itself views the enum payload in-place so `local_deps` also carries
                // `LayoutStable`; when matching by value (`e match { .v(x) => x }`), moving `x`
                // out detaches it from `e`'s slot while `x.ref` still sees `slot_layout_deps`.
                if inside_variant {
                    if scrutinee_is_ptr {
                        for dep in &mut deps {
                            if let Some(node) = state.nodes.get(dep.node.0 as usize) {
                                dep.strength = DepStrength::LayoutStable;
                                dep.layout_epoch = node.layout_epoch;
                            }
                        }
                        union_deps(&mut slot_layout_deps, &deps);
                    }
                    if let Some(&(nid, ref path)) = scrutinee_node
                        && let Some(node) = state.nodes.get(nid.0 as usize)
                    {
                        let layout_dep = ViewDep {
                            node: nid,
                            generation: node.generation,
                            interior_generation: None,
                            nested: false,
                            rebind_generation: None,
                            layout_epoch: node.layout_epoch,
                            field: path.clone(),
                            strength: DepStrength::LayoutStable,
                            origin_expr: site,
                            indirect_deref: false,
                            from_connect: false,
                            loaded_ptr: false,
                            field_aliased: false,
                            buffer_depth: 0,
                            abstract_view: None,
                            explicit_handle: false,
                        };
                        insert_dep(&mut slot_layout_deps, layout_dep.clone());
                        if scrutinee_is_ptr {
                            insert_dep(&mut deps, layout_dep);
                        }
                    }
                }
                if let Some(slot) = state.local_deps.get_mut(local.index()) {
                    *slot = deps;
                }
                if let Some(slot) = state.local_slot_layout_deps.get_mut(local.index()) {
                    *slot = slot_layout_deps;
                }
                if inner.is_some() {
                    self.bind_pattern_deps(
                        state,
                        inner,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        inside_variant,
                        scrutinee_ty,
                        site,
                    );
                }
            }
            PatView::Variant { fields, .. } => {
                for f in fields.iter() {
                    self.bind_pattern_deps(
                        state,
                        f,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        true,
                        TermId::ANY_TYPE,
                        site,
                    );
                }
            }
            PatView::ErrorResult { label, inner } => {
                let (branch_ty, branch_may_carry_dep) = if let Some(lbl_ty) = label.get() {
                    if lbl_ty != TermId::ANY_TYPE {
                        let carries =
                            type_may_carry_view(self.pt.fcu, lbl_ty, &self.view_protocol_traits)
                                || type_may_contain_closure(self.pt.fcu, lbl_ty, 0)
                                || is_opaque_type_param(self.pt.fcu, lbl_ty);
                        (lbl_ty, carries)
                    } else {
                        // Catch-all `error err => ...`: inspect the scrutinee's error row.
                        let carries = error_result_errors_may_carry_dep(
                            self.pt.fcu,
                            scrutinee_ty,
                            &self.view_protocol_traits,
                        );
                        (TermId::ANY_TYPE, carries)
                    }
                } else {
                    // Success (`Ok`) branch: inspect the scrutinee's `result` type.
                    let unwrapped_scrut = match self.pt.fcu.pool.view(scrutinee_ty) {
                        semantic_pool::TermData::Pointer(inner_p) => inner_p,
                        _ => scrutinee_ty,
                    };
                    let ok_ty = match self.pt.fcu.pool.view(unwrapped_scrut) {
                        semantic_pool::TermData::ErrorResult { result, .. }
                        | semantic_pool::TermData::DeferredErrorResult { result, .. } => result,
                        _ => TermId::ANY_TYPE,
                    };
                    let carries = ok_ty == TermId::ANY_TYPE
                        || type_may_carry_view(self.pt.fcu, ok_ty, &self.view_protocol_traits)
                        || type_may_contain_closure(self.pt.fcu, ok_ty, 0)
                        || is_opaque_type_param(self.pt.fcu, ok_ty);
                    (ok_ty, carries)
                };
                if branch_may_carry_dep {
                    self.bind_pattern_deps(
                        state,
                        inner,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        true,
                        branch_ty,
                        site,
                    );
                } else if label.get().is_none()
                    && scrutinee_deps.iter().any(|d| d.explicit_handle)
                {
                    let handle_deps: DepSet = scrutinee_deps
                        .iter()
                        .filter(|d| d.explicit_handle)
                        .cloned()
                        .collect();
                    self.bind_pattern_deps(
                        state,
                        inner,
                        &handle_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        true,
                        branch_ty,
                        site,
                    );
                } else {
                    // This branch's payload type cannot carry borrowed views or closures
                    // (e.g. `MyErr.Boom` in `&self !MyErr ?*u8`, Issue 0005 #12), so do not
                    // pollute it with view provenance belonging to the other branch.
                    self.bind_pattern_deps(
                        state,
                        inner,
                        &[],
                        scrutinee_node,
                        scrutinee_is_ptr,
                        true,
                        branch_ty,
                        site,
                    );
                }
            }
            PatView::OptionalPresent(inner) => {
                let unwrapped_scrut = match self.pt.fcu.pool.view(scrutinee_ty) {
                    semantic_pool::TermData::Pointer(inner_p) => inner_p,
                    _ => scrutinee_ty,
                };
                let inner_ty = match self.pt.fcu.pool.view(unwrapped_scrut) {
                    semantic_pool::TermData::Optional(t) => t,
                    _ => TermId::ANY_TYPE,
                };
                self.bind_pattern_deps(
                    state,
                    inner,
                    scrutinee_deps,
                    scrutinee_node,
                    scrutinee_is_ptr,
                    true,
                    inner_ty,
                    site,
                );
            }
            PatView::Remap { pattern: inner, .. } => {
                self.bind_pattern_deps(
                    state,
                    inner,
                    scrutinee_deps,
                    scrutinee_node,
                    scrutinee_is_ptr,
                    inside_variant,
                    scrutinee_ty,
                    site,
                );
            }
            PatView::Record { fields, .. }
            | PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            }
            | PatView::Or(fields) => {
                for f in fields.iter() {
                    self.bind_pattern_deps(
                        state,
                        f,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        inside_variant,
                        TermId::ANY_TYPE,
                        site,
                    );
                }
            }
            PatView::AnonRecord(fields) => {
                for (_, p) in fields.iter() {
                    self.bind_pattern_deps(
                        state,
                        p,
                        scrutinee_deps,
                        scrutinee_node,
                        scrutinee_is_ptr,
                        inside_variant,
                        TermId::ANY_TYPE,
                        site,
                    );
                }
            }
            PatView::Guard { pattern, condition } => {
                self.bind_pattern_deps(
                    state,
                    pattern,
                    scrutinee_deps,
                    scrutinee_node,
                    scrutinee_is_ptr,
                    inside_variant,
                    scrutinee_ty,
                    site,
                );
                let saved_guard = self.guard_protected_nodes.len();
                let scrut_loc = scrutinee_node.and_then(|(nid, _)| {
                    state.nodes.get(nid.0 as usize).and_then(|n| match n.origin {
                        ResourceOrigin::Local(loc) => Some(loc),
                        _ => None,
                    })
                });
                self.push_guard_protected_for_pattern(
                    state,
                    pattern,
                    if scrutinee_is_ptr { None } else { scrut_loc },
                    scrutinee_ty,
                );
                self.eval_expr(state, condition);
                self.guard_protected_nodes.truncate(saved_guard);
            }
            PatView::Then { first, value, next } => {
                self.bind_pattern_deps(
                    state,
                    first,
                    scrutinee_deps,
                    scrutinee_node,
                    scrutinee_is_ptr,
                    inside_variant,
                    scrutinee_ty,
                    site,
                );
                let next_deps = self.eval_expr(state, value);
                let next_ty = if value.is_some() && value.index() < self.body.node_count() {
                    self.body.ty(value).core
                } else {
                    TermId::ANY_TYPE
                };
                self.bind_pattern_deps(state, next, &next_deps, None, false, false, next_ty, site);
            }
            _ => {}
        }
    }

    fn resolve_root_local(&self, expr: ExprId) -> Option<(LocalIdx, Projection)> {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return None;
        }
        match self.body.expr_view(expr) {
            ExprView::Local(l) => Some((l, Projection::Whole)),
            ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. } => {
                let (root, path) = self.resolve_root_local(value)?;
                Some((root, path.project(&Projection::Field(index))))
            }
            _ => None,
        }
    }

    fn resolve_expr_local_node(
        &self,
        state: &TwoGraphState,
        expr: ExprId,
    ) -> Option<(ResourceNodeId, Projection)> {
        let (local, path) = self.resolve_root_local(expr)?;
        Some((*state.local_nodes.get(local.index())?, path))
    }

    /// Extract precondition `separated(param_i, param_j)` assumptions before analyzing the body.
    fn collect_precondition_separations(&mut self, state: &TwoGraphState) {
        let preconds: Vec<ExprId> = self
            .body
            .contracts
            .preconditions_slice(self.body.extra)
            .iter()
            .collect();
        for pre in preconds {
            self.scan_separation_assumption(state, pre);
        }
    }

    fn scan_separation_assumption(&mut self, state: &TwoGraphState, expr: ExprId) {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return;
        }
        match self.body.expr_view(expr) {
            ExprView::Predicate { condition, .. } => {
                self.scan_separation_assumption(state, condition);
            }
            ExprView::And(l, r) => {
                self.scan_separation_assumption(state, l);
                self.scan_separation_assumption(state, r);
            }
            ExprView::MemSeparated(l, r) => {
                if let (Some(a), Some(b)) = (
                    self.resolve_param_slot(state, l),
                    self.resolve_param_slot(state, r),
                ) {
                    if self.is_carried_view_expr(l)
                        && let Some(flag) = self.param_carried_separated.get_mut(a as usize)
                    {
                        *flag = true;
                    }
                    if self.is_carried_view_expr(r)
                        && let Some(flag) = self.param_carried_separated.get_mut(b as usize)
                    {
                        *flag = true;
                    }
                    self.view_rel
                        .add_separated(ViewTerm::param(a), ViewTerm::param(b));
                    if let Some(pair) = SeparatedPair::canonical(a as u16, b as u16) {
                        self.assumed_separated.insert(pair);
                        if !self.output.separated_pairs.contains(&pair) {
                            self.output.separated_pairs.push(pair);
                        }
                    }
                }
            }
            ExprView::MemSubView(l, r) => {
                if let Some(a) = self.resolve_param_slot(state, l) {
                    if let Some(b) = self.resolve_param_slot(state, r) {
                        self.view_rel
                            .add_sub_view(ViewTerm::param(a), ViewTerm::param(b));
                        self.reach_facts.subset.insert((a, b));
                    } else if let ExprView::MemoryViewRoot(root) = self.body.expr_view(r) {
                        self.view_rel
                            .add_sub_view(ViewTerm::param(a), ViewTerm::Root(root));
                        if ViewRelationSolver::root_sub_view(root, MemoryRootKind::Immortal) {
                            self.reach_facts.static_params.insert(a);
                        }
                    }
                }
            }
            ExprView::CallSimple { callee, arguments } => {
                if let Some(callee_decl) = extract_direct_callee_decl(self.body, callee) {
                    let callee_name = self
                        .pt
                        .fcu
                        .decls
                        .meta(callee_decl)
                        .map(|m| self.pt.fcu.pool.sym_str(m.name));
                    let args: SmallVec<[ExprId; 2]> = arguments.iter().collect();
                    if callee_name == Some("separated") && args.len() == 2 {
                        if let (Some(a), Some(b)) = (
                            self.resolve_param_slot(state, args[0]),
                            self.resolve_param_slot(state, args[1]),
                        ) {
                            if self.is_carried_view_expr(args[0])
                                && let Some(flag) = self.param_carried_separated.get_mut(a as usize)
                            {
                                *flag = true;
                            }
                            if self.is_carried_view_expr(args[1])
                                && let Some(flag) = self.param_carried_separated.get_mut(b as usize)
                            {
                                *flag = true;
                            }
                            self.view_rel
                                .add_separated(ViewTerm::param(a), ViewTerm::param(b));
                            if let Some(pair) = SeparatedPair::canonical(a as u16, b as u16) {
                                self.assumed_separated.insert(pair);
                                if !self.output.separated_pairs.contains(&pair) {
                                    self.output.separated_pairs.push(pair);
                                }
                            }
                        }
                    } else if matches!(callee_name, Some("sub_view" | "reach_subset"))
                        && args.len() == 2
                    {
                        if let Some(a) = self.resolve_param_slot(state, args[0]) {
                            if let Some(b) = self.resolve_param_slot(state, args[1]) {
                                self.view_rel
                                    .add_sub_view(ViewTerm::param(a), ViewTerm::param(b));
                                self.reach_facts.subset.insert((a, b));
                            } else if let ExprView::MemoryViewRoot(root) =
                                self.body.expr_view(args[1])
                            {
                                self.view_rel
                                    .add_sub_view(ViewTerm::param(a), ViewTerm::Root(root));
                                if ViewRelationSolver::root_sub_view(root, MemoryRootKind::Immortal)
                                {
                                    self.reach_facts.static_params.insert(a);
                                }
                            }
                        }
                    } else if callee_name == Some("reach_static") && args.len() == 1 {
                        if let Some(a) = self.resolve_param_slot(state, args[0]) {
                            self.view_rel.add_sub_view(
                                ViewTerm::param(a),
                                ViewTerm::Root(MemoryRootKind::Immortal),
                            );
                            self.reach_facts.static_params.insert(a);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn resolve_param_slot(&self, state: &TwoGraphState, expr: ExprId) -> Option<u32> {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return None;
        }
        let param_count = self.body.header.param_count as u32;
        let total_params = param_count + self.body.header.env_param_count as u32;
        match self.body.expr_view(expr) {
            ExprView::Local(l) => {
                if l.0 < total_params {
                    Some(l.0)
                } else {
                    state.local_deps.get(l.index()).and_then(|deps| {
                        deps.iter().find_map(|d| {
                            match state.nodes.get(d.node.0 as usize).map(|n| n.origin) {
                                Some(ResourceOrigin::Param(idx)) => Some(idx),
                                Some(ResourceOrigin::EnvParam(idx)) => Some(param_count + idx),
                                _ => None,
                            }
                        })
                    })
                }
            }
            ExprView::ComptimeValue(v) => {
                if let semantic_pool::TermData::Rigid {
                    decl,
                    sort: fcu::Sort::Runtime,
                } = self.pt.fcu.pool.view(v.core)
                {
                    self.rigid_env_slot(decl).map(|e| param_count + e)
                } else {
                    None
                }
            }
            ExprView::MemSpecUnary { operand, .. } => self.resolve_param_slot(state, operand),
            ExprView::MemRefCellView { target, .. } => self.resolve_param_slot(state, target),
            ExprView::Field { value, .. }
            | ExprView::AnonField { value, .. }
            | ExprView::PtrField { pointer: value, .. }
            | ExprView::PtrAnonField { pointer: value, .. } => {
                self.resolve_param_slot(state, value)
            }
            ExprView::CallSimple { callee, .. } | ExprView::Call { callee, .. }
                if extract_direct_callee_decl(self.body, callee)
                    == self.pt.fcu.protocols.carried_view =>
            {
                let args = view_call_args(self.body, expr);
                args.first()
                    .and_then(|&(_, arg)| self.resolve_param_slot(state, arg))
            }
            _ => None,
        }
    }

    /// Collect allowed `FootprintEntry`s from an explicit `outcomes` clause expression.
    fn collect_allowed_outcomes(
        &mut self,
        state: &TwoGraphState,
        expr: ExprId,
        out: &mut Vec<FootprintEntry>,
    ) {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return;
        }
        match self.body.expr_view(expr) {
            ExprView::MemEffectJoin(l, r) | ExprView::And(l, r) => {
                self.collect_allowed_outcomes(state, l, out);
                self.collect_allowed_outcomes(state, r, out);
            }
            ExprView::Block { result, .. } => {
                self.collect_allowed_outcomes(state, result, out);
            }
            ExprView::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.collect_allowed_outcomes(state, then_branch, out);
                self.collect_allowed_outcomes(state, else_branch, out);
            }
            ExprView::Match { arms_raw, .. } => {
                for arm in ExprView::match_arms(arms_raw) {
                    self.collect_allowed_outcomes(state, arm.body, out);
                }
            }
            // Call projections authorize only the matching invocation. They
            // contribute no ambient permission to the wrapper's own code.
            ExprView::MemSpecUnary {
                op: MemSpecUnaryOp::CallOutcomes,
                ..
            } => {}
            ExprView::Call {
                callee, arguments, ..
            } => {
                if let Some(callee_decl) = extract_direct_callee_decl(self.body, callee) {
                    if let Some(meta) = self.pt.fcu.decls.meta(callee_decl) {
                        let name = self.pt.fcu.pool.sym_str(meta.name);
                        if matches!(name, "connect" | "mem_connect" | "mem_connect_eff") {
                            let mut args_iter = arguments.iter();
                            if let (Some(src_arg), Some(dst_arg)) =
                                (args_iter.next(), args_iter.next())
                            {
                                let mut src_views = Vec::new();
                                self.collect_spec_view_roots(state, src_arg.value, &mut src_views);
                                let dst_target = self
                                    .resolve_param_slot(state, dst_arg.value)
                                    .map(Projection::ConnectTarget)
                                    .unwrap_or(FootprintEntry::WHOLE_SLOT);
                                for (rk, slot, _) in src_views {
                                    out.push(FootprintEntry {
                                        kind: FootprintKind::Connect,
                                        root_kind: rk,
                                        slot,
                                        field_or_target: dst_target.clone(),
                                    });
                                }
                            }
                            return;
                        }
                        let mut views = Vec::new();
                        let mut all_subview = true;
                        let is_kill_call = matches!(name, "kill" | "mem_kill_eff");
                        for a in arguments.iter() {
                            if matches!(self.body.expr_view(a.value), ExprView::Local(_)) {
                                all_subview = false;
                            }
                            self.collect_spec_view_roots_inner(
                                state,
                                a.value,
                                is_kill_call,
                                &mut views,
                            );
                        }
                        if !self.push_named_outcome_effect(name, &views, all_subview, out)
                            && self.body.ty(expr).core == TermId::MEMORY_EFFECT
                        {
                            let caller_args: SmallVec<[ExprId; 4]> =
                                arguments.iter().map(|a| a.value).collect();
                            let mut visited = FxHashSet::default();
                            self.expand_spec_effect_call(
                                state,
                                callee,
                                &caller_args,
                                out,
                                &mut visited,
                            );
                        }
                    }
                } else if self.body.ty(expr).core == TermId::MEMORY_EFFECT {
                    let caller_args: SmallVec<[ExprId; 4]> =
                        arguments.iter().map(|a| a.value).collect();
                    let mut visited = FxHashSet::default();
                    self.expand_spec_effect_call(state, callee, &caller_args, out, &mut visited);
                }
            }
            ExprView::CallSimple { callee, arguments } => {
                if let Some(callee_decl) = extract_direct_callee_decl(self.body, callee) {
                    if let Some(meta) = self.pt.fcu.decls.meta(callee_decl) {
                        let name = self.pt.fcu.pool.sym_str(meta.name);
                        if matches!(name, "connect" | "mem_connect" | "mem_connect_eff") {
                            let mut args_iter = arguments.iter();
                            if let (Some(src_arg), Some(dst_arg)) =
                                (args_iter.next(), args_iter.next())
                            {
                                let mut src_views = Vec::new();
                                self.collect_spec_view_roots(state, src_arg, &mut src_views);
                                let dst_target = self
                                    .resolve_param_slot(state, dst_arg)
                                    .map(Projection::ConnectTarget)
                                    .unwrap_or(FootprintEntry::WHOLE_SLOT);
                                for (rk, slot, _) in src_views {
                                    out.push(FootprintEntry {
                                        kind: FootprintKind::Connect,
                                        root_kind: rk,
                                        slot,
                                        field_or_target: dst_target.clone(),
                                    });
                                }
                            }
                            return;
                        }
                        let mut views = Vec::new();
                        let mut all_subview = true;
                        let is_kill_call = matches!(name, "kill" | "mem_kill_eff");
                        for a in arguments.iter() {
                            if matches!(self.body.expr_view(a), ExprView::Local(_)) {
                                all_subview = false;
                            }
                            self.collect_spec_view_roots_inner(state, a, is_kill_call, &mut views);
                        }
                        if !self.push_named_outcome_effect(name, &views, all_subview, out)
                            && self.body.ty(expr).core == TermId::MEMORY_EFFECT
                        {
                            let caller_args: SmallVec<[ExprId; 4]> = arguments.iter().collect();
                            let mut visited = FxHashSet::default();
                            self.expand_spec_effect_call(
                                state,
                                callee,
                                &caller_args,
                                out,
                                &mut visited,
                            );
                        }
                    }
                } else if self.body.ty(expr).core == TermId::MEMORY_EFFECT {
                    let caller_args: SmallVec<[ExprId; 4]> = arguments.iter().collect();
                    let mut visited = FxHashSet::default();
                    self.expand_spec_effect_call(state, callee, &caller_args, out, &mut visited);
                }
            }
            ExprView::MemEffectAtomic { kind, view, target } => match kind {
                AtomicMemoryEffectKind::Empty => {}
                AtomicMemoryEffectKind::System => {
                    out.push(FootprintEntry {
                        kind: FootprintKind::System,
                        root_kind: FootprintRootKind::RootRegion,
                        slot: MemoryRootKind::External as u32,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    });
                }
                _ => {
                    let fk = match kind {
                        AtomicMemoryEffectKind::Read => FootprintKind::Read,
                        AtomicMemoryEffectKind::Write => FootprintKind::Write,
                        AtomicMemoryEffectKind::Kill => FootprintKind::Kill,
                        AtomicMemoryEffectKind::Move => FootprintKind::Move,
                        AtomicMemoryEffectKind::Connect => FootprintKind::Connect,
                        AtomicMemoryEffectKind::System => FootprintKind::System,
                        AtomicMemoryEffectKind::Empty => return,
                    };
                    let mut views = Vec::new();
                    self.collect_spec_view_roots_inner(
                        state,
                        view,
                        fk == FootprintKind::Kill,
                        &mut views,
                    );
                    let is_subview = !matches!(self.body.expr_view(view), ExprView::Local(_));
                    let target_slot = if target.is_some() {
                        self.resolve_param_slot(state, target)
                            .map(Projection::ConnectTarget)
                            .unwrap_or(FootprintEntry::WHOLE_SLOT)
                    } else {
                        FootprintEntry::WHOLE_SLOT
                    };
                    for (rk, slot, field_idx) in views {
                        out.push(FootprintEntry {
                            kind: fk,
                            root_kind: rk,
                            slot,
                            field_or_target: if fk == FootprintKind::Connect {
                                target_slot.clone()
                            } else if fk == FootprintKind::Kill
                                && rk == FootprintRootKind::Param
                                && is_subview
                            {
                                field_idx.with_interior()
                            } else {
                                field_idx
                            },
                        });
                    }
                }
            },
            _ => {}
        }
    }

    fn resolve_spec_effect_callee(&self, body: BodyIrRef<'_>, callee: ExprId) -> Option<DeclId> {
        if callee.is_none() || callee.index() >= body.node_count() {
            return None;
        }
        match body.expr_view(callee) {
            ExprView::Function(d) | ExprView::FunctionInstance { declaration: d, .. } => Some(d),
            ExprView::TraitMethod {
                member, subject, ..
            } => {
                let fcu = self.pt.fcu;
                let trait_decl = fcu.decls.meta(member)?.parent.get()?;
                let subj = subject.core;
                if matches!(
                    fcu.pool.view(subj),
                    semantic_pool::TermData::Rigid { .. }
                        | semantic_pool::TermData::Bound { .. }
                        | semantic_pool::TermData::DomainMarker(_)
                ) {
                    return None;
                }
                let member_name = fcu.decls.meta(member)?.name;
                // First check the enclosing impl if this method belongs to an impl of `trait_decl`.
                let mut impl_decl = fcu
                    .decls
                    .meta(self.body.header.decl)
                    .and_then(|m| m.parent.get())
                    .filter(|&p| {
                        fcu.decls
                            .impls
                            .get(p.0)
                            .is_some_and(|imp| imp.trait_decl == trait_decl)
                    });
                if impl_decl.is_none() {
                    impl_decl = fcu.find_matching_trait_impl(trait_decl, subj, &[], &[]);
                }
                if let Some(imp_id) = impl_decl
                    && let Some(imp) = fcu.decls.impls.get(imp_id.0)
                {
                    if let Some(override_decl) = fcu
                        .pool
                        .extra_slice(imp.methods)
                        .iter()
                        .copied()
                        .map(DeclId)
                        .find(|&m| {
                            fcu.decls
                                .meta(m)
                                .is_some_and(|meta| meta.name == member_name)
                        })
                    {
                        return Some(override_decl);
                    }
                }
                Some(member)
            }
            _ => None,
        }
    }

    fn expand_spec_effect_call(
        &mut self,
        state: &TwoGraphState,
        callee: ExprId,
        caller_args: &[ExprId],
        out: &mut Vec<FootprintEntry>,
        visited: &mut FxHashSet<DeclId>,
    ) {
        let Some(target_decl) = self.resolve_spec_effect_callee(self.body, callee) else {
            return;
        };
        self.expand_spec_effect_decl(state, target_decl, caller_args, out, visited);
    }

    fn expand_spec_effect_decl(
        &mut self,
        state: &TwoGraphState,
        target_decl: DeclId,
        caller_args: &[ExprId],
        out: &mut Vec<FootprintEntry>,
        visited: &mut FxHashSet<DeclId>,
    ) {
        let Some(meta) = self.pt.fcu.decls.meta(target_decl) else {
            return;
        };
        if !meta.flags.contains(DeclFlags::IS_SPEC) || !visited.insert(target_decl) {
            return;
        }
        let Ok(Some(spec_handle)) = self
            .provider
            .body_for(self.pt, VerifyKey::Decl(target_decl))
        else {
            return;
        };
        let spec_body = spec_handle.as_ref().as_ref();
        self.collect_spec_body_outcomes(
            state,
            spec_body,
            spec_body.root,
            caller_args,
            out,
            visited,
        );
    }

    fn collect_spec_body_view_roots(
        &mut self,
        state: &TwoGraphState,
        spec_body: BodyIrRef<'_>,
        spec_expr: ExprId,
        caller_args: &[ExprId],
        is_kill: bool,
        out: &mut Vec<(FootprintRootKind, u32, Projection)>,
    ) {
        if spec_expr.is_none() || spec_expr.index() >= spec_body.node_count() {
            return;
        }
        match spec_body.expr_view(spec_expr) {
            ExprView::Local(l) => {
                if let Some(&caller_arg) = caller_args.get(l.index()) {
                    self.collect_spec_view_roots_inner(state, caller_arg, is_kill, out);
                }
            }
            ExprView::MemoryViewRoot(r) => {
                out.push((
                    FootprintRootKind::RootRegion,
                    r as u32,
                    FootprintEntry::WHOLE_SLOT,
                ));
            }
            ExprView::LitSym(sym) => {
                if let Some(root) = MemoryRootKind::from_symbol(self.pt.fcu.pool.sym_str(sym)) {
                    out.push((
                        FootprintRootKind::RootRegion,
                        root as u32,
                        Projection::Whole,
                    ));
                }
            }
            ExprView::MemViewUnion(items) | ExprView::Tuple(items) => {
                for it in items.iter() {
                    self.collect_spec_body_view_roots(
                        state,
                        spec_body,
                        it,
                        caller_args,
                        is_kill,
                        out,
                    );
                }
            }
            ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. } => {
                let mut base = Vec::new();
                self.collect_spec_body_view_roots(
                    state,
                    spec_body,
                    value,
                    caller_args,
                    is_kill,
                    &mut base,
                );
                for (rk, slot, proj) in base {
                    out.push((rk, slot, proj.project(&Projection::Field(index))));
                }
            }
            ExprView::ReadPtr(inner) | ExprView::AddressOf(inner) => {
                self.collect_spec_body_view_roots(
                    state,
                    spec_body,
                    inner,
                    caller_args,
                    is_kill,
                    out,
                );
            }
            ExprView::MemSpecUnary { operand, .. } => {
                let mut base = Vec::new();
                self.collect_spec_body_view_roots(
                    state,
                    spec_body,
                    operand,
                    caller_args,
                    is_kill,
                    &mut base,
                );
                for (rk, slot, proj) in base {
                    out.push((
                        rk,
                        slot,
                        if is_kill && rk == FootprintRootKind::Param {
                            proj.with_interior()
                        } else {
                            proj
                        },
                    ));
                }
            }
            _ => {
                if let Some((slot, proj)) =
                    self.input_projection(spec_body, spec_expr, &mut FxHashMap::default())
                    && let Some(&caller_arg) = caller_args.get(slot as usize)
                {
                    let mut base = Vec::new();
                    self.collect_spec_view_roots_inner(state, caller_arg, is_kill, &mut base);
                    for (rk, cslot, cproj) in base {
                        out.push((rk, cslot, cproj.project(&proj)));
                    }
                }
            }
        }
    }

    fn collect_spec_body_outcomes(
        &mut self,
        state: &TwoGraphState,
        spec_body: BodyIrRef<'_>,
        expr: ExprId,
        caller_args: &[ExprId],
        out: &mut Vec<FootprintEntry>,
        visited: &mut FxHashSet<DeclId>,
    ) {
        if expr.is_none() || expr.index() >= spec_body.node_count() {
            return;
        }
        match spec_body.expr_view(expr) {
            ExprView::Block { statements, result } if statements.is_empty() => {
                self.collect_spec_body_outcomes(
                    state,
                    spec_body,
                    result,
                    caller_args,
                    out,
                    visited,
                );
            }
            ExprView::Return(val) => {
                self.collect_spec_body_outcomes(state, spec_body, val, caller_args, out, visited);
            }
            ExprView::MemEffectJoin(l, r) | ExprView::And(l, r) => {
                self.collect_spec_body_outcomes(state, spec_body, l, caller_args, out, visited);
                self.collect_spec_body_outcomes(state, spec_body, r, caller_args, out, visited);
            }
            ExprView::MemEffectAtomic { kind, view, target } => match kind {
                AtomicMemoryEffectKind::Empty => {}
                AtomicMemoryEffectKind::System => {
                    out.push(FootprintEntry {
                        kind: FootprintKind::System,
                        root_kind: FootprintRootKind::RootRegion,
                        slot: MemoryRootKind::External as u32,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    });
                }
                _ => {
                    let fk = match kind {
                        AtomicMemoryEffectKind::Read => FootprintKind::Read,
                        AtomicMemoryEffectKind::Write => FootprintKind::Write,
                        AtomicMemoryEffectKind::Kill => FootprintKind::Kill,
                        AtomicMemoryEffectKind::Move => FootprintKind::Move,
                        AtomicMemoryEffectKind::Connect => FootprintKind::Connect,
                        AtomicMemoryEffectKind::System => FootprintKind::System,
                        AtomicMemoryEffectKind::Empty => return,
                    };
                    let mut views = Vec::new();
                    self.collect_spec_body_view_roots(
                        state,
                        spec_body,
                        view,
                        caller_args,
                        fk == FootprintKind::Kill,
                        &mut views,
                    );
                    let is_subview = !matches!(spec_body.expr_view(view), ExprView::Local(_));
                    let target_slot = if target.is_some()
                        && let ExprView::Local(tl) = spec_body.expr_view(target)
                        && let Some(&ca) = caller_args.get(tl.index())
                    {
                        self.resolve_param_slot(state, ca)
                            .map(Projection::ConnectTarget)
                            .unwrap_or(FootprintEntry::WHOLE_SLOT)
                    } else {
                        FootprintEntry::WHOLE_SLOT
                    };
                    for (rk, slot, field_idx) in views {
                        out.push(FootprintEntry {
                            kind: fk,
                            root_kind: rk,
                            slot,
                            field_or_target: if fk == FootprintKind::Connect {
                                target_slot.clone()
                            } else if fk == FootprintKind::Kill
                                && rk == FootprintRootKind::Param
                                && is_subview
                            {
                                field_idx.with_interior()
                            } else {
                                field_idx
                            },
                        });
                    }
                }
            },
            ExprView::Call {
                callee, arguments, ..
            } => {
                let args: SmallVec<[ExprId; 4]> = arguments.iter().map(|a| a.value).collect();
                self.collect_spec_body_call(
                    state,
                    spec_body,
                    callee,
                    &args,
                    caller_args,
                    out,
                    visited,
                );
            }
            ExprView::CallSimple { callee, arguments } => {
                let args: SmallVec<[ExprId; 4]> = arguments.iter().collect();
                self.collect_spec_body_call(
                    state,
                    spec_body,
                    callee,
                    &args,
                    caller_args,
                    out,
                    visited,
                );
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_spec_body_call(
        &mut self,
        state: &TwoGraphState,
        spec_body: BodyIrRef<'_>,
        callee: ExprId,
        args: &[ExprId],
        caller_args: &[ExprId],
        out: &mut Vec<FootprintEntry>,
        visited: &mut FxHashSet<DeclId>,
    ) {
        if let Some(callee_decl) = extract_direct_callee_decl(spec_body, callee)
            && let Some(meta) = self.pt.fcu.decls.meta(callee_decl)
        {
            let name = self.pt.fcu.pool.sym_str(meta.name);
            let mut views = Vec::new();
            let mut all_subview = true;
            let is_kill_call = matches!(name, "kill" | "mem_kill_eff");
            for &a in args {
                if matches!(spec_body.expr_view(a), ExprView::Local(_)) {
                    all_subview = false;
                }
                self.collect_spec_body_view_roots(
                    state,
                    spec_body,
                    a,
                    caller_args,
                    is_kill_call,
                    &mut views,
                );
            }
            if self.push_named_outcome_effect(name, &views, all_subview, out) {
                return;
            }
        }
        if let Some(target_decl) = self.resolve_spec_effect_callee(spec_body, callee) {
            let mut mapped_args: SmallVec<[ExprId; 4]> = SmallVec::new();
            for &a in args {
                if let ExprView::Local(l) = spec_body.expr_view(a)
                    && let Some(&ca) = caller_args.get(l.index())
                {
                    mapped_args.push(ca);
                } else {
                    mapped_args.push(ExprId::NONE);
                }
            }
            self.expand_spec_effect_decl(state, target_decl, &mapped_args, out, visited);
        }
    }

    fn push_named_outcome_effect(
        &self,
        name: &str,
        views: &[(FootprintRootKind, u32, Projection)],
        kill_is_subview: bool,
        out: &mut Vec<FootprintEntry>,
    ) -> bool {
        match name {
            "system" | "mem_system_eff" => {
                out.push(FootprintEntry {
                    kind: FootprintKind::System,
                    root_kind: FootprintRootKind::RootRegion,
                    slot: MemoryRootKind::External as u32,
                    field_or_target: FootprintEntry::WHOLE_SLOT,
                });
                true
            }
            "read" | "mem_read_eff" => {
                for &(rk, slot, ref field_idx) in views {
                    out.push(FootprintEntry {
                        kind: FootprintKind::Read,
                        root_kind: rk,
                        slot,
                        field_or_target: field_idx.clone(),
                    });
                }
                true
            }
            "write" | "mem_write_eff" => {
                for &(rk, slot, ref field_idx) in views {
                    out.push(FootprintEntry {
                        kind: FootprintKind::Write,
                        root_kind: rk,
                        slot,
                        field_or_target: field_idx.clone(),
                    });
                }
                true
            }
            "modify" | "mem_modify_eff" => {
                for &(rk, slot, ref field_idx) in views {
                    out.push(FootprintEntry {
                        kind: FootprintKind::Read,
                        root_kind: rk,
                        slot,
                        field_or_target: field_idx.clone(),
                    });
                    out.push(FootprintEntry {
                        kind: FootprintKind::Write,
                        root_kind: rk,
                        slot,
                        field_or_target: field_idx.clone(),
                    });
                }
                true
            }
            "kill" | "mem_kill_eff" => {
                for &(rk, slot, ref field_idx) in views {
                    out.push(FootprintEntry {
                        kind: FootprintKind::Kill,
                        root_kind: rk,
                        slot,
                        field_or_target: if rk == FootprintRootKind::Param && kill_is_subview {
                            field_idx.with_interior()
                        } else {
                            field_idx.clone()
                        },
                    });
                }
                true
            }
            "alloc" | "mem_alloc_eff" => {
                out.push(FootprintEntry {
                    kind: FootprintKind::Alloc,
                    root_kind: FootprintRootKind::RootRegion,
                    slot: MemoryRootKind::Heap as u32,
                    field_or_target: FootprintEntry::WHOLE_SLOT,
                });
                true
            }
            _ => false,
        }
    }

    // A local spec may expose a structural view. Only follow checked
    // projections of an input, never a pointer loaded from that input.
    // A view may refer to a quote without touching any storage of its
    // receiver. Relocate that logical slot through this call's type inputs.
    fn view_environment(
        &self,
        caller: BodyIrRef<'_>,
        call: ExprId,
        callee: ExprId,
        args: &[(usize, ExprId)],
        slot: u32,
    ) -> Option<ViewRoot<ExprId>> {
        let ExprView::FunctionInstance {
            declaration,
            arguments,
        } = caller.expr_view(callee)
        else {
            return None;
        };
        let fcu = self.pt.fcu;
        let sig = fcu.decls.sigs.get(declaration.0)?;
        let (index, _) = fcu_tyres::decode_param_decls(&fcu.pool, sig.type_params)
            .iter()
            .enumerate()
            .filter(|(_, p)| p.sort == fcu::Sort::Runtime)
            .nth(slot as usize)?;
        let term = *fcu.pool.term_slice(arguments).get(index)?;
        match fcu.pool.view(term) {
            semantic_pool::TermData::Rigid {
                decl,
                sort: fcu::Sort::Runtime,
            } => self
                .rigid_env_slot_for(caller.header.decl, decl)
                .map(ViewRoot::Env),
            semantic_pool::TermData::Hole {
                index: hole,
                sort: fcu::Sort::Runtime,
            } => {
                if let ExprView::Call { env_arguments, .. } = caller.expr_view(call)
                    && let Some(actual) = env_arguments.iter().nth(hole as usize)
                {
                    return Some(ViewRoot::Input(actual));
                }
                let formals = crate::provider::inspect_fn_signature(fcu, sig.sig).0;
                args.iter()
                    .find_map(|&(i, e)| {
                        self.carried_rigid_slot(
                            caller.header.decl,
                            *formals.get(i)?,
                            caller.ty(e).core,
                            index,
                        )
                    })
                    .map(ViewRoot::Env)
            }
            _ => None,
        }
    }

    fn view_arguments(
        &mut self,
        caller: BodyIrRef<'_>,
        call: ExprId,
        callee: ExprId,
        arguments: &[(usize, ExprId)],
        memo: &mut ViewMemo,
    ) -> Option<Vec<(ViewRoot<ExprId>, Projection)>> {
        let decl = extract_direct_callee_decl(caller, callee)?;
        let protocols = &self.pt.fcu.protocols;
        if Some(decl) == protocols.empty_view {
            return Some(Vec::new());
        }
        if Some(decl) == protocols.union_view {
            // The variadic pack is represented by a single tuple.
            let [(_, pack)] = arguments else { return None };
            let ExprView::Tuple(items) = caller.expr_view(*pack) else {
                return None;
            };
            return Some(
                items
                    .iter()
                    .map(|e| (ViewRoot::Input(e), Projection::Whole))
                    .collect(),
            );
        }
        self.local_spec_projection(caller, callee, memo)?
            .into_iter()
            .map(|(slot, path)| {
                let actual = match slot {
                    ViewRoot::Input(i) => {
                        ViewRoot::Input(arguments.iter().find(|(j, _)| *j == i)?.1)
                    }
                    ViewRoot::Env(i) => {
                        self.view_environment(caller, call, callee, arguments, i)?
                    }
                    ViewRoot::GlobalStatic(decl) => ViewRoot::GlobalStatic(decl),
                    ViewRoot::RootRegion(root) => ViewRoot::RootRegion(root),
                };
                Some((actual, path))
            })
            .collect()
    }

    fn local_spec_projection(
        &mut self,
        caller: BodyIrRef<'_>,
        callee: ExprId,
        memo: &mut ViewMemo,
    ) -> Option<ViewInputs> {
        // A trait method may be overridden. Only follow statically selected bodies.
        let decl = match caller.expr_view(callee) {
            ExprView::Function(d) | ExprView::FunctionInstance { declaration: d, .. } => d,
            _ => return None,
        };
        if let Some(known) = memo.get(&decl) {
            return known.clone();
        }
        // Bound the work of a single expansion. Recursive or opaque calls
        // retain the same conservative treatment as other unknown views.
        if memo.len() >= 128 {
            return None;
        }
        memo.insert(decl, None);
        let meta = self.pt.fcu.decls.meta(decl)?;
        if meta.module != self.caller_module
            || !meta.flags.contains(DeclFlags::IS_SPEC)
            || decl == self.body.header.decl
        {
            return None;
        }
        let body = self
            .provider
            .body_for(self.pt, VerifyKey::Decl(decl))
            .ok()??;
        let projection = self.input_projections(body.as_ref().as_ref(), body.root, memo);
        memo.insert(decl, projection.clone());
        projection
    }

    fn input_projection(
        &mut self,
        body: BodyIrRef<'_>,
        e: ExprId,
        memo: &mut ViewMemo,
    ) -> Option<(usize, Projection)> {
        let mut inputs = self.input_projections(body, e, memo)?;
        if inputs.len() != 1 {
            return None;
        }
        let (ViewRoot::Input(slot), path) = inputs.pop()? else {
            return None;
        };
        Some((slot, path))
    }

    fn input_projections(
        &mut self,
        body: BodyIrRef<'_>,
        root: ExprId,
        memo: &mut ViewMemo,
    ) -> Option<ViewInputs> {
        let mut inputs = Vec::new();
        let mut work = vec![(root, Projection::Whole, false)];
        let mut seen = FxHashSet::default();
        while let Some((e, path, cell)) = work.pop() {
            if e.is_none() || e.index() >= body.node_count() {
                return None;
            }
            if !seen.insert((e, path.clone(), cell)) {
                continue;
            }
            match body.expr_view(e) {
                ExprView::Block { statements, result } if statements.is_empty() => {
                    work.push((result, path, cell))
                }
                ExprView::Return(value) => work.push((value, path, cell)),
                ExprView::MemSpecUnary {
                    op: MemSpecUnaryOp::CellView,
                    operand,
                } => work.push((operand, path, true)),
                // Never follow the target of a loaded pointer field as if
                // the target were part of the field's own storage.
                ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. }
                    if cell =>
                {
                    work.push((value, Projection::Field(index).project(&path), cell))
                }
                ExprView::MemRefCellView { target, range } if range.is_none() => {
                    work.push((target, path, cell))
                }
                ExprView::PtrField { pointer, index, .. }
                | ExprView::PtrAnonField { pointer, index, .. } => {
                    work.push((pointer, Projection::Field(index).project(&path), cell))
                }
                ExprView::MemViewUnion(items) => {
                    work.extend(items.iter().map(|item| (item, path.clone(), cell)))
                }
                ExprView::CallSimple { callee, .. } | ExprView::Call { callee, .. } => {
                    let args = view_call_args(body, e);
                    // A symbolic trait observation of a quote supplies an
                    // environment root. It cannot prove a field projection
                    // or a pointer origin within that opaque view.
                    if let ExprView::TraitMethod { subject, .. } = body.expr_view(callee)
                        && body.ty(e).core == TermId::MEMORY_VIEW
                        && matches!(
                            self.pt.fcu.pool.view(subject.core),
                            semantic_pool::TermData::Rigid { .. }
                        )
                        && let [(0, actual)] = args.as_slice()
                        && matches!(body.expr_view(*actual), ExprView::ComptimeValue(_))
                        && path == Projection::Whole
                        && !cell
                    {
                        work.push((*actual, path, cell));
                        continue;
                    }
                    for (actual, prefix) in self.view_arguments(body, e, callee, &args, memo)? {
                        let combined = prefix.project(&path);
                        match actual {
                            ViewRoot::Input(arg) => work.push((arg, combined, cell)),
                            ViewRoot::Env(slot) => inputs.push((ViewRoot::Env(slot), combined)),
                            ViewRoot::GlobalStatic(static_decl) => {
                                inputs.push((ViewRoot::GlobalStatic(static_decl), combined))
                            }
                            ViewRoot::RootRegion(root_kind) => {
                                inputs.push((ViewRoot::RootRegion(root_kind), Projection::Whole))
                            }
                        }
                    }
                }
                ExprView::AddressOf(inner) => work.push((inner, path, true)),
                // Reading a `static` place expression inside `'cell` (e.g. `DEALLOCS'cell`)
                // lowers to `ReadPtr(StaticAddress(DEALLOCS))`; follow only direct static
                // places, never loaded pointer fields.
                ExprView::ReadPtr(inner)
                    if cell && matches!(body.expr_view(inner), ExprView::StaticAddress(_)) =>
                {
                    work.push((inner, path, cell))
                }
                ExprView::StaticAddress(static_decl) => {
                    inputs.push((ViewRoot::GlobalStatic(static_decl), path))
                }
                ExprView::MemoryViewRoot(root_kind) => {
                    inputs.push((ViewRoot::RootRegion(root_kind), Projection::Whole))
                }
                ExprView::LitSym(sym) => {
                    let root_kind = MemoryRootKind::from_symbol(self.pt.fcu.pool.sym_str(sym))?;
                    inputs.push((ViewRoot::RootRegion(root_kind), Projection::Whole));
                }
                ExprView::Local(slot) if slot.index() < body.header.param_count as usize => {
                    inputs.push((ViewRoot::Input(slot.index()), path))
                }
                ExprView::Local(slot)
                    if slot.index()
                        < body.header.param_count as usize
                            + body.header.env_param_count as usize =>
                {
                    inputs.push((ViewRoot::Env(slot.0 - body.header.param_count as u32), path))
                }
                ExprView::ComptimeValue(value) => match self.pt.fcu.pool.view(value.core) {
                    semantic_pool::TermData::Rigid {
                        decl,
                        sort: fcu::Sort::Runtime,
                    } => inputs.push((
                        ViewRoot::Env(self.rigid_env_slot_for(body.header.decl, decl)?),
                        path,
                    )),
                    semantic_pool::TermData::RuntimeGlobal(gid) => {
                        let info = self.pt.fcu.pool.global_runtime_info(gid)?;
                        inputs.push((ViewRoot::GlobalStatic(info.owner), path));
                    }
                    _ => return None,
                },
                _ => return None,
            }
        }
        Some(inputs)
    }

    /// Decompose a `Drop`-owning overwritten value into the structural inline field paths
    /// that actually own drop resources (Issue 0388). Structs/newtypes/tuples without a
    /// direct `impl Drop` expand into their drop-owning fields (`Pair` -> `left.buffer()`,
    /// `right.buffer()`), while types with a direct `impl Drop`, enums, `dyn`, or unknown
    /// generic parameters stop conservatively at `prefix.with_interior()`.
    fn collect_drop_kill_projections(
        &mut self,
        ty: TermId,
        prefix: &Projection,
        depth: u32,
        out: &mut SmallVec<[Projection; 4]>,
    ) {
        let is_copy = crate::affine_cleanup::is_copy_with_proven_rigids(
            self.pt,
            ty,
            self.provider,
            &self.proven_copy_rigids,
            0,
        );
        if is_copy {
            return;
        }
        let needs_drop = self.provider.needs_drop_type(self.pt, ty)
            || type_may_own_drop_resource(self.pt.fcu, ty, 0);
        if !needs_drop {
            return;
        }
        let push_unique = |out: &mut SmallVec<[Projection; 4]>, p: Projection| {
            if !out.contains(&p) {
                out.push(p);
            }
        };
        if depth >= 8 {
            push_unique(out, prefix.with_interior());
            return;
        }
        match self.pt.fcu.pool.view(ty) {
            semantic_pool::TermData::Nominal { decl, args } => {
                let has_direct_drop = self.pt.fcu.protocols.drop_trait.is_some_and(|tr| {
                    !self
                        .pt
                        .fcu
                        .impl_index
                        .lookup_bucket(tr, fcu::TypeHeadKey::nominal(decl))
                        .is_empty()
                });
                if !has_direct_drop
                    && let Some(hdr) = self.pt.fcu.decls.nominals.get(decl.0).copied()
                    && matches!(
                        hdr.kind,
                        fcu::DeclKind::Struct
                            | fcu::DeclKind::SyntheticStruct
                            | fcu::DeclKind::Newtype
                    )
                    && !hdr.fields.is_empty()
                {
                    let field_tys: SmallVec<[TermId; 8]> = self
                        .pt
                        .fcu
                        .pool
                        .extra_slice(hdr.fields)
                        .chunks_exact(2)
                        .map(|pair| {
                            let raw_fty = TermId(pair[1]);
                            if args.is_empty() {
                                raw_fty
                            } else {
                                semantic_pool::subst_term(
                                    &self.pt.fcu.pool,
                                    self.pt.tid,
                                    raw_fty,
                                    0,
                                    &args,
                                )
                            }
                        })
                        .collect();
                    for (idx, fty) in field_tys.into_iter().enumerate() {
                        let field_proj = prefix.project(&Projection::Field(idx as u32));
                        self.collect_drop_kill_projections(fty, &field_proj, depth + 1, out);
                    }
                    return;
                }
                push_unique(out, prefix.with_interior());
            }
            semantic_pool::TermData::Tuple(elems) => {
                let elem_tys: SmallVec<[TermId; 8]> = elems.iter().copied().collect();
                for (idx, ety) in elem_tys.into_iter().enumerate() {
                    let field_proj = prefix.project(&Projection::Field(idx as u32));
                    self.collect_drop_kill_projections(ety, &field_proj, depth + 1, out);
                }
            }
            semantic_pool::TermData::Record(fields) => {
                let field_tys: SmallVec<[TermId; 8]> = fields.iter().map(|&(_, fty)| fty).collect();
                for (idx, fty) in field_tys.into_iter().enumerate() {
                    let field_proj = prefix.project(&Projection::Field(idx as u32));
                    self.collect_drop_kill_projections(fty, &field_proj, depth + 1, out);
                }
            }
            _ => push_unique(out, prefix.with_interior()),
        }
    }

    fn collect_spec_view_roots(
        &mut self,
        state: &TwoGraphState,
        expr: ExprId,
        out: &mut Vec<(FootprintRootKind, u32, Projection)>,
    ) {
        self.collect_spec_view_roots_inner(state, expr, false, out);
    }

    fn collect_spec_view_roots_inner(
        &mut self,
        state: &TwoGraphState,
        expr: ExprId,
        preserve_subview_proj: bool,
        out: &mut Vec<(FootprintRootKind, u32, Projection)>,
    ) {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return;
        }
        match self.body.expr_view(expr) {
            ExprView::ComptimeValue(value) => match self.pt.fcu.pool.view(value.core) {
                semantic_pool::TermData::Rigid {
                    decl,
                    sort: fcu::Sort::Runtime,
                } => {
                    if let Some(slot) = self.rigid_env_slot(decl) {
                        out.push((FootprintRootKind::EnvParam, slot, Projection::Whole));
                    }
                }
                semantic_pool::TermData::Hole {
                    index,
                    sort: fcu::Sort::Runtime,
                } => out.push((FootprintRootKind::EnvParam, index as u32, Projection::Whole)),
                semantic_pool::TermData::RuntimeGlobal(gid) => {
                    if let Some(info) = self.pt.fcu.pool.global_runtime_info(gid) {
                        out.push((
                            FootprintRootKind::GlobalStatic,
                            info.owner.0,
                            Projection::Whole,
                        ));
                    }
                }
                _ => {}
            },
            ExprView::Local(l)
                if (self.body.header.param_count as usize
                    ..self.body.header.param_count as usize
                        + self.body.header.env_param_count as usize)
                    .contains(&l.index()) =>
            {
                out.push((
                    FootprintRootKind::EnvParam,
                    l.0 - self.body.header.param_count as u32,
                    Projection::Whole,
                ));
            }
            ExprView::MemViewUnion(views) | ExprView::Tuple(views) => {
                for v in views.iter() {
                    self.collect_spec_view_roots_inner(state, v, preserve_subview_proj, out);
                }
            }
            ExprView::CallSimple { callee, .. } | ExprView::Call { callee, .. } => {
                let args = view_call_args(self.body, expr);
                if extract_direct_callee_decl(self.body, callee)
                    == self.pt.fcu.protocols.carried_view
                {
                    if let Some(&(_, arg)) = args.first() {
                        self.collect_spec_view_roots_inner(state, arg, preserve_subview_proj, out);
                    }
                    return;
                }
                if self.body.ty(expr).core == TermId::MEMORY_VIEW
                    && let Some(items) = self.view_arguments(
                        self.body,
                        expr,
                        callee,
                        &args,
                        &mut ViewMemo::default(),
                    )
                {
                    for (root, path) in items {
                        let actual = match root {
                            ViewRoot::Input(actual) => actual,
                            ViewRoot::Env(slot) => {
                                out.push((FootprintRootKind::EnvParam, slot, path));
                                continue;
                            }
                            ViewRoot::GlobalStatic(static_decl) => {
                                out.push((FootprintRootKind::GlobalStatic, static_decl.0, path));
                                continue;
                            }
                            ViewRoot::RootRegion(root_kind) => {
                                out.push((
                                    FootprintRootKind::RootRegion,
                                    root_kind as u32,
                                    FootprintEntry::WHOLE_SLOT,
                                ));
                                continue;
                            }
                        };
                        let start = out.len();
                        self.collect_spec_view_roots_inner(
                            state,
                            actual,
                            preserve_subview_proj,
                            out,
                        );
                        for entry in &mut out[start..] {
                            entry.2 = entry.2.project(&path);
                        }
                    }
                    return;
                }
                let start = out.len();
                let keep_receiver_proj = preserve_subview_proj
                    && self.body.ty(expr).core == TermId::MEMORY_VIEW
                    && args.len() == 1;
                for (_, actual) in args {
                    self.collect_spec_view_roots_inner(state, actual, preserve_subview_proj, out);
                }
                if !keep_receiver_proj {
                    for entry in &mut out[start..] {
                        entry.2 = FootprintEntry::WHOLE_SLOT;
                    }
                }
            }
            ExprView::PtrField { pointer, index, .. }
            | ExprView::PtrAnonField { pointer, index, .. } => {
                let start = out.len();
                self.collect_spec_view_roots_inner(state, pointer, preserve_subview_proj, out);
                for entry in &mut out[start..] {
                    entry.2 = entry.2.project(&Projection::Field(index));
                }
            }
            ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. } => {
                let start = out.len();
                self.collect_spec_view_roots_inner(state, value, preserve_subview_proj, out);
                for entry in &mut out[start..] {
                    entry.2 = entry.2.project(&Projection::Field(index));
                }
            }
            ExprView::NamedField { value, .. } | ExprView::ReadPtr(value) => {
                self.collect_spec_view_roots_inner(state, value, preserve_subview_proj, out);
            }
            ExprView::MemSpecUnary { operand, .. } => {
                self.collect_spec_view_roots_inner(state, operand, preserve_subview_proj, out);
            }
            ExprView::MemRefCellView { target, .. } => {
                self.collect_spec_view_roots_inner(state, target, preserve_subview_proj, out);
            }
            // Variadic view arguments may be elaborated before the
            // contextual MemoryView conversion is available.
            ExprView::LitSym(sym) => {
                if let Some(root) = MemoryRootKind::from_symbol(self.pt.fcu.pool.sym_str(sym)) {
                    out.push((
                        FootprintRootKind::RootRegion,
                        root as u32,
                        Projection::Whole,
                    ));
                }
            }
            ExprView::MemoryViewRoot(root) => {
                out.push((
                    FootprintRootKind::RootRegion,
                    root as u32,
                    FootprintEntry::WHOLE_SLOT,
                ));
            }
            ExprView::StaticAddress(decl) => {
                out.push((
                    FootprintRootKind::GlobalStatic,
                    decl.0,
                    FootprintEntry::WHOLE_SLOT,
                ));
            }
            _ => {
                if let Some(p) = self.resolve_param_slot(state, expr) {
                    out.push((FootprintRootKind::Param, p, FootprintEntry::WHOLE_SLOT));
                }
            }
        }
    }

    fn emit_outcome_violation(
        &mut self,
        code: u32,
        actual: FootprintEntry,
        outcomes_source: body_ir::SourceRange,
        failing_case: Option<(Option<String>, body_ir::SourceRange)>,
    ) {
        let fp_text = self.format_footprint_entry(&actual);
        let site = self
            .footprint_sites
            .get(&actual)
            .copied()
            .unwrap_or_default();
        let primary_expr = if site.expr.is_some() {
            site.expr
        } else {
            self.body.root
        };
        let primary_span = if site.drop_local.is_some() {
            self.scope_exit_span(primary_expr)
                .unwrap_or_else(|| self.expr_span(primary_expr))
        } else {
            self.expr_span(primary_expr)
        };

        let msg = if let Some(drop_loc) = site.drop_local {
            let loc_desc = self.describe_resource(ResourceOrigin::Local(drop_loc));
            let ty_suffix = site
                .drop_ty
                .map(|t| format!(" (type `{}`)", self.format_type_short(t)))
                .unwrap_or_default();
            if code == diag_code::TRAIT_CONTRACT_VIOLATION {
                format!(
                    "implicit `Drop` of {loc_desc}{ty_suffix} performs `{fp_text}`, exceeding trait method's declared `outcomes` bound"
                )
            } else {
                format!(
                    "implicit `Drop` of {loc_desc}{ty_suffix} performs `{fp_text}`, exceeding declared `outcomes` bound"
                )
            }
        } else if code == diag_code::TRAIT_CONTRACT_VIOLATION {
            format!(
                "trait method implementation performs `{fp_text}`, exceeding declared `outcomes` bound"
            )
        } else {
            format!("memory effect `{fp_text}` exceeds declared `outcomes` bound")
        };

        let mut notes = Vec::new();
        if let Some((case_label, case_range)) = failing_case {
            if let Some(csp) = self.valid_range_span(case_range) {
                let lbl = match case_label {
                    Some(ref name) => format!(
                        "`outcomes` branch `case:{name}` declared here does not allow `{fp_text}`"
                    ),
                    None => format!("`outcomes` branch declared here does not allow `{fp_text}`"),
                };
                self.push_note_span(&mut notes, csp, lbl);
            }
        } else if let Some(osp) = self.valid_range_span(outcomes_source) {
            self.push_note_span(
                &mut notes,
                osp,
                format!("`outcomes` bound declared here does not include `{fp_text}`"),
            );
        }
        if let Some(callee) = site.callee {
            let cname = self.decl_short_name(callee);
            self.push_help(&mut notes, format!("callee `{cname}` requires `{fp_text}`"));
        }
        if code == diag_code::TRAIT_CONTRACT_VIOLATION {
            self.push_help(
                &mut notes,
                format!("help: avoid `{fp_text}` or revise the trait method's `outcomes` bound"),
            );
        } else if site.drop_local.is_some() {
            self.push_help(
                &mut notes,
                format!(
                    "help: add `{fp_text}` to the function's `outcomes` clause, or avoid dropping values with this effect here"
                ),
            );
        } else {
            self.push_help(
                &mut notes,
                format!("help: add `{fp_text}` to the function's `outcomes` clause"),
            );
        }

        self.emit_error_with_notes(primary_expr, Some(primary_span), code, msg, notes);
    }

    fn classify_static_read(&self, decl: DeclId) -> StaticReadKind {
        if self.pt.fcu.decls.is_static_volatile(decl)
            || self
                .pt
                .fcu
                .decls
                .statics
                .get(decl.0)
                .is_some_and(|st| type_contains_volatile(self.pt.fcu, st.ty, 0))
        {
            return StaticReadKind::Volatile;
        }
        if self.pt.fcu.decls.is_mutable_static(decl) {
            return StaticReadKind::Mutable;
        }
        match self.pt.fcu.decls.statics.get(decl.0) {
            Some(st) if !st.is_mut && !st.volatile && st.init != TermId::ANY_TYPE => {
                if crate::provider::type_has_interior_mutability(self.pt.fcu, st.ty) {
                    StaticReadKind::InteriorMutable
                } else {
                    StaticReadKind::Immutable
                }
            }
            _ => StaticReadKind::Mutable,
        }
    }

    fn trait_view_accesses(
        &mut self,
        ordinal: u32,
        access: &FootprintEntry,
    ) -> Option<Vec<FootprintEntry>> {
        let fcu = self.pt.fcu;
        let parent = fcu.decls.meta(self.body.header.decl)?.parent.get()?;
        let imp = fcu.decls.impls.get(parent.0)?;
        let header = fcu.decls.traits.get(imp.trait_decl.0)?;
        let member = DeclId(*fcu.pool.extra_slice(header.members).get(ordinal as usize)?);
        let name = fcu.decls.meta(member)?.name;
        let decl = fcu
            .pool
            .extra_slice(imp.methods)
            .iter()
            .copied()
            .map(DeclId)
            .find(|&m| fcu.decls.meta(m).is_some_and(|meta| meta.name == name))
            .unwrap_or(member);
        let meta = fcu.decls.meta(decl)?;
        if meta.module != self.caller_module || !meta.flags.contains(DeclFlags::IS_SPEC) {
            return None;
        }
        let body = self
            .provider
            .body_for(self.pt, VerifyKey::Decl(decl))
            .ok()??;
        let body = body.as_ref().as_ref();
        let mut work = vec![body.root];
        let mut result = Vec::new();
        while let Some(e) = work.pop() {
            if e.is_none() {
                return None;
            }
            match body.expr_view(e) {
                ExprView::Block { statements, result } if statements.is_empty() => {
                    work.push(result)
                }
                ExprView::Return(value) => work.push(value),
                ExprView::MemViewUnion(views) | ExprView::Tuple(views) => work.extend(views.iter()),
                ExprView::CallSimple { callee, arguments }
                    if body.ty(e).core == TermId::MEMORY_VIEW =>
                {
                    let args = view_call_args(body, e);
                    if let Some(items) =
                        self.view_arguments(body, e, callee, &args, &mut ViewMemo::default())
                    {
                        for (root, projection) in items {
                            let mut entry = access.clone();
                            match root {
                                ViewRoot::Input(arg_expr) => work.push(arg_expr),
                                ViewRoot::Env(slot) => {
                                    entry.root_kind = FootprintRootKind::EnvParam;
                                    entry.slot = slot;
                                    entry.field_or_target = projection;
                                    result.push(entry);
                                }
                                ViewRoot::GlobalStatic(static_decl) => {
                                    entry.root_kind = FootprintRootKind::GlobalStatic;
                                    entry.slot = static_decl.0;
                                    entry.field_or_target = projection;
                                    result.push(entry);
                                }
                                ViewRoot::RootRegion(root_kind) => {
                                    entry.root_kind = FootprintRootKind::RootRegion;
                                    entry.slot = root_kind as u32;
                                    entry.field_or_target = FootprintEntry::WHOLE_SLOT;
                                    result.push(entry);
                                }
                            }
                        }
                    } else {
                        work.extend(arguments.iter());
                    }
                }
                ExprView::Call { callee, arguments, .. }
                    if body.ty(e).core == TermId::MEMORY_VIEW =>
                {
                    let args = view_call_args(body, e);
                    if let Some(items) =
                        self.view_arguments(body, e, callee, &args, &mut ViewMemo::default())
                    {
                        for (root, projection) in items {
                            let mut entry = access.clone();
                            match root {
                                ViewRoot::Input(arg_expr) => work.push(arg_expr),
                                ViewRoot::Env(slot) => {
                                    entry.root_kind = FootprintRootKind::EnvParam;
                                    entry.slot = slot;
                                    entry.field_or_target = projection;
                                    result.push(entry);
                                }
                                ViewRoot::GlobalStatic(static_decl) => {
                                    entry.root_kind = FootprintRootKind::GlobalStatic;
                                    entry.slot = static_decl.0;
                                    entry.field_or_target = projection;
                                    result.push(entry);
                                }
                                ViewRoot::RootRegion(root_kind) => {
                                    entry.root_kind = FootprintRootKind::RootRegion;
                                    entry.slot = root_kind as u32;
                                    entry.field_or_target = FootprintEntry::WHOLE_SLOT;
                                    result.push(entry);
                                }
                            }
                        }
                    } else {
                        work.extend(arguments.iter().map(|a| a.value));
                    }
                }
                _ => {
                    let items = self.input_projections(body, e, &mut FxHashMap::default())?;
                    for (root, projection) in items {
                        let mut entry = access.clone();
                        match root {
                            ViewRoot::Input(0) => {
                                entry.field_or_target = projection;
                                result.push(entry);
                            }
                            ViewRoot::Input(_) => return None,
                            ViewRoot::Env(slot) => {
                                entry.root_kind = FootprintRootKind::EnvParam;
                                entry.slot = slot;
                                entry.field_or_target = projection;
                                result.push(entry);
                            }
                            ViewRoot::GlobalStatic(static_decl) => {
                                entry.root_kind = FootprintRootKind::GlobalStatic;
                                entry.slot = static_decl.0;
                                entry.field_or_target = projection;
                                result.push(entry);
                            }
                            ViewRoot::RootRegion(root_kind) => {
                                entry.root_kind = FootprintRootKind::RootRegion;
                                entry.slot = root_kind as u32;
                                entry.field_or_target = FootprintEntry::WHOLE_SLOT;
                                result.push(entry);
                            }
                        }
                    }
                }
            }
        }
        Some(result)
    }

    // Issue #0412: check whether a callable expression is statically proven to satisfy `nonescaping_args`.
    fn is_expr_nonescaping_args(&mut self, state: &TwoGraphState, mut expr: ExprId) -> bool {
        for _ in 0..8 {
            if expr.is_none() || expr.index() >= self.body.node_count() {
                return false;
            }
            let ty = self.body.ty(expr).core;
            if self
                .pt
                .fcu
                .pool
                .has_callback_guarantee(ty, semantic_pool::callback_guarantee::NONESCAPING_ARGS)
            {
                return true;
            }
            if self.expr_nonescaping_args.contains(&expr) {
                return true;
            }
            match self.body.expr_view(expr) {
                ExprView::Block { statements, result }
                    if statements.is_empty() && result.is_some() && result.0 < expr.0 =>
                {
                    expr = result;
                }
                ExprView::Local(l) => {
                    return state
                        .local_nonescaping_args
                        .get(l.index())
                        .copied()
                        .unwrap_or(false);
                }
                ExprView::Function(decl)
                | ExprView::FunctionInstance {
                    declaration: decl, ..
                } => {
                    return self.is_decl_nonescaping_args(decl);
                }
                _ => return false,
            }
        }
        false
    }

    fn is_decl_nonescaping_args(&mut self, decl: DeclId) -> bool {
        let Ok(contract) = self
            .oracle
            .resolve_callee(self.pt, self.caller_module, decl)
        else {
            return false;
        };
        let returns_param = contract
            .reachability
            .iter()
            .any(|e| e.source_kind == ReachSourceKind::Param);
        let connects_param = contract.footprint.iter().any(|fp| {
            fp.kind == FootprintKind::Connect && fp.root_kind == FootprintRootKind::Param
        });
        !returns_param && !connects_param
    }

    fn verify_nonescaping_args_value(
        &mut self,
        state: &TwoGraphState,
        operand: ExprId,
        site: ExprId,
    ) {
        let mut actual = operand;
        for _ in 0..8 {
            if actual.is_none() || actual.index() >= self.body.node_count() {
                break;
            }
            if self.is_expr_nonescaping_args(state, actual) {
                return;
            }
            if let ExprView::Block { statements, result } = self.body.expr_view(actual)
                && statements.is_empty()
                && result.is_some()
                && result.0 < actual.0
            {
                actual = result;
                continue;
            }
            break;
        }
        if actual.is_some() && actual.index() < self.body.node_count() {
            if let ExprView::Local(l) = self.body.expr_view(actual)
                && l.index() < self.param_nonescaping_args.len()
            {
                if self.boundary == ContractBoundary::Private {
                    self.param_nonescaping_args[l.index()] = true;
                    return;
                }
                let pname = self.param_name(l.0);
                if self.try_mark_reported(diag_code::LOCAL_ADDRESS_ESCAPE, site, l.0) {
                    self.emit_error_with_notes(
                        site,
                        None,
                        diag_code::LOCAL_ADDRESS_ESCAPE,
                        format!(
                            "public/interface function uses callback parameter `{pname}` as `nonescaping_args` without `requires nonescaping_args({pname})`"
                        ),
                        Vec::new(),
                    );
                }
                return;
            }
        }
        if self.try_mark_reported(diag_code::LOCAL_ADDRESS_ESCAPE, site, u32::MAX - 2) {
            self.emit_error_with_notes(
                site,
                None,
                diag_code::LOCAL_ADDRESS_ESCAPE,
                "cannot prove callback satisfies `nonescaping_args(itself)` refinement".to_string(),
                Vec::new(),
            );
        }
    }

    // Issue #0413: detect `carried_view(x)` expressions and check whether an actual value has a
    // provably non-carrying scalar type (empty carried external dependencies).
    fn is_carried_view_expr(&self, expr: ExprId) -> bool {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return false;
        }
        match self.body.expr_view(expr) {
            ExprView::MemSpecUnary {
                op: MemSpecUnaryOp::ReachView,
                ..
            } => true,
            ExprView::CallSimple { callee, .. } | ExprView::Call { callee, .. } => {
                extract_direct_callee_decl(self.body, callee) == self.pt.fcu.protocols.carried_view
            }
            _ => false,
        }
    }

    fn is_proven_empty_carried_operand(&self, expr: ExprId, is_carried_formal: bool) -> bool {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return false;
        }
        let target = match self.body.expr_view(expr) {
            ExprView::MemSpecUnary {
                op: MemSpecUnaryOp::ReachView,
                operand,
            } => operand,
            ExprView::CallSimple { callee, .. } | ExprView::Call { callee, .. }
                if extract_direct_callee_decl(self.body, callee)
                    == self.pt.fcu.protocols.carried_view =>
            {
                let args = view_call_args(self.body, expr);
                let Some(&(_, arg)) = args.first() else {
                    return false;
                };
                arg
            }
            _ if is_carried_formal => expr,
            _ => return false,
        };
        if target.is_none() || target.index() >= self.body.node_count() {
            return false;
        }
        let ty = self.body.ty(target);
        is_proven_noncarrying_scalar_type(self.pt.fcu, ty)
    }

    // Issue #0414: enforce inherited trait `&Self.as(Trait).view(self)` return contracts across
    // generic trait boundaries, preserving abstract trait views through local `spec fn` bindings
    // without expanding overridable default `spec fn` bodies on generic type parameters.
    fn collect_spec_view_targets(
        &mut self,
        body: BodyIrRef<'_>,
        expr: ExprId,
        locals: &mut FxHashMap<LocalIdx, Vec<(u32, Projection, Option<(DeclId, u32)>)>>,
        visiting: &mut FxHashSet<DeclId>,
        depth: u32,
    ) -> Option<Vec<(u32, Projection, Option<(DeclId, u32)>)>> {
        if depth > 32 || expr.is_none() || expr.index() >= body.node_count() {
            return None;
        }
        match body.expr_view(expr) {
            ExprView::Block { statements, result } => {
                let mut inner_locals = locals.clone();
                for mut stmt in statements.iter() {
                    if stmt.is_none() || stmt.index() >= body.node_count() {
                        continue;
                    }
                    while let ExprView::Discard(inner) | ExprView::UnsafeScope(inner) =
                        body.expr_view(stmt)
                    {
                        if inner.is_none() || inner.index() >= body.node_count() {
                            break;
                        }
                        stmt = inner;
                    }
                    match body.expr_view(stmt) {
                        ExprView::Let { binding, value } => {
                            let is_view = body
                                .locals
                                .get(binding.index())
                                .is_some_and(|m| m.ty.core == TermId::MEMORY_VIEW);
                            if is_view {
                                let vals = self.collect_spec_view_targets(
                                    body,
                                    value,
                                    &mut inner_locals,
                                    visiting,
                                    depth + 1,
                                )?;
                                inner_locals.insert(binding, vals);
                            }
                        }
                        ExprView::AssignLocal { root, value } => {
                            let is_view = body
                                .locals
                                .get(root.index())
                                .is_some_and(|m| m.ty.core == TermId::MEMORY_VIEW);
                            if is_view {
                                let vals = self.collect_spec_view_targets(
                                    body,
                                    value,
                                    &mut inner_locals,
                                    visiting,
                                    depth + 1,
                                )?;
                                inner_locals.insert(root, vals);
                            }
                        }
                        ExprView::AssignPlace { place, value } if place.field_count() == 0 => {
                            let is_view = body
                                .locals
                                .get(place.root.index())
                                .is_some_and(|m| m.ty.core == TermId::MEMORY_VIEW);
                            if is_view {
                                let vals = self.collect_spec_view_targets(
                                    body,
                                    value,
                                    &mut inner_locals,
                                    visiting,
                                    depth + 1,
                                )?;
                                inner_locals.insert(place.root, vals);
                            }
                        }
                        ExprView::Return(v) => {
                            return self.collect_spec_view_targets(
                                body,
                                v,
                                &mut inner_locals,
                                visiting,
                                depth + 1,
                            );
                        }
                        _ => {}
                    }
                }
                if result.is_some() {
                    self.collect_spec_view_targets(
                        body,
                        result,
                        &mut inner_locals,
                        visiting,
                        depth + 1,
                    )
                } else {
                    Some(Vec::new())
                }
            }
            ExprView::Return(value) => {
                self.collect_spec_view_targets(body, value, locals, visiting, depth + 1)
            }
            ExprView::Local(l) => {
                if let Some(bound) = locals.get(&l) {
                    Some(bound.clone())
                } else if l.index() < body.header.param_count as usize {
                    Some(vec![(l.0, Projection::Whole, None)])
                } else {
                    None
                }
            }
            ExprView::PtrField { pointer, index, .. }
            | ExprView::PtrAnonField { pointer, index, .. } => {
                let mut base =
                    self.collect_spec_view_targets(body, pointer, locals, visiting, depth + 1)?;
                for (_, proj, abs) in &mut base {
                    if abs.is_some() {
                        return None;
                    }
                    *proj = proj.project(&Projection::Field(index));
                }
                Some(base)
            }
            ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. } => {
                let mut base =
                    self.collect_spec_view_targets(body, value, locals, visiting, depth + 1)?;
                for (_, proj, abs) in &mut base {
                    if abs.is_some() {
                        return None;
                    }
                    *proj = proj.project(&Projection::Field(index));
                }
                Some(base)
            }
            ExprView::MemSpecUnary { operand, .. } => {
                self.collect_spec_view_targets(body, operand, locals, visiting, depth + 1)
            }
            ExprView::MemRefCellView { target, range } if range.is_none() => {
                self.collect_spec_view_targets(body, target, locals, visiting, depth + 1)
            }
            ExprView::MemViewUnion(items) | ExprView::Tuple(items) => {
                let mut out = Vec::new();
                for item in items.iter() {
                    out.extend(self.collect_spec_view_targets(
                        body,
                        item,
                        locals,
                        visiting,
                        depth + 1,
                    )?);
                }
                Some(out)
            }
            ExprView::CallSimple { callee, .. } | ExprView::Call { callee, .. } => {
                let args = view_call_args(body, expr);
                if let ExprView::TraitMethod {
                    interface: trait_decl,
                    member,
                    subject,
                    ..
                } = body.expr_view(callee)
                    && matches!(
                        self.pt.fcu.pool.view(subject.core),
                        semantic_pool::TermData::Rigid { .. }
                            | semantic_pool::TermData::Bound { .. }
                    )
                {
                    let header = self.pt.fcu.decls.traits.get(trait_decl.0)?;
                    let ord = self
                        .pt
                        .fcu
                        .pool
                        .extra_slice(header.members)
                        .iter()
                        .position(|&m| m == member.0)? as u32;
                    let &(_, recv) = args.first()?;
                    let mut targets =
                        self.collect_spec_view_targets(body, recv, locals, visiting, depth + 1)?;
                    for (_, _, abs) in &mut targets {
                        if abs.is_some() {
                            return None;
                        }
                        *abs = Some((trait_decl, ord));
                    }
                    return Some(targets);
                }
                let decl = extract_direct_callee_decl(body, callee)?;
                if Some(decl) == self.pt.fcu.protocols.empty_view {
                    return Some(Vec::new());
                }
                if Some(decl) == self.pt.fcu.protocols.carried_view {
                    let &(_, arg) = args.first()?;
                    return self.collect_spec_view_targets(body, arg, locals, visiting, depth + 1);
                }
                if Some(decl) == self.pt.fcu.protocols.union_view {
                    let &(_, pack) = args.first()?;
                    return self.collect_spec_view_targets(body, pack, locals, visiting, depth + 1);
                }
                let meta = self.pt.fcu.decls.meta(decl)?;
                if meta.module != self.caller_module
                    || !meta.flags.contains(DeclFlags::IS_SPEC)
                    || !visiting.insert(decl)
                {
                    return None;
                }
                let callee_body = self
                    .provider
                    .body_for(self.pt, VerifyKey::Decl(decl))
                    .ok()??;
                let mut callee_locals = FxHashMap::default();
                let res = self.collect_spec_view_targets(
                    callee_body.as_ref().as_ref(),
                    callee_body.root,
                    &mut callee_locals,
                    visiting,
                    depth + 1,
                );
                visiting.remove(&decl);
                let callee_targets = res?;
                let mut mapped = Vec::new();
                for (c_slot, c_proj, c_abs) in callee_targets {
                    let &(_, actual) = args.iter().find(|(i, _)| *i == c_slot as usize)?;
                    let actual_targets =
                        self.collect_spec_view_targets(body, actual, locals, visiting, depth + 1)?;
                    for (a_slot, a_proj, a_abs) in actual_targets {
                        if a_abs.is_some() && c_abs.is_some() {
                            return None;
                        }
                        mapped.push((a_slot, a_proj.project(&c_proj), a_abs.or(c_abs)));
                    }
                }
                Some(mapped)
            }
            _ => None,
        }
    }

    fn check_trait_return_views(&mut self) {
        if self.returned_abstract_views.is_empty() {
            return;
        }
        let Some(member) =
            crate::flow_behavior::resolve_impl_trait_member(self.pt.fcu, self.body.header.decl)
        else {
            return;
        };
        let Some(sig) = self.provider.resolve_decl_sig(self.pt, member) else {
            return;
        };
        let words: SmallVec<[u32; 8]> = self
            .pt
            .fcu
            .pool
            .extra_slice(sig.result_guarantees)
            .iter()
            .copied()
            .collect();
        let reach_views: SmallVec<[(u32, u32); 4]> = SignatureGuarantee::decode(&words)
            .filter_map(|g| match g {
                SignatureGuarantee::ReachView(slot, ord) => Some((slot, ord)),
                _ => None,
            })
            .collect();
        if reach_views.is_empty() {
            return;
        }
        let Some(parent) = self
            .pt
            .fcu
            .decls
            .meta(self.body.header.decl)
            .and_then(|m| m.parent.get())
        else {
            return;
        };
        let Some(imp) = self.pt.fcu.decls.impls.get(parent.0).copied() else {
            return;
        };
        let Some(tr_hdr) = self.pt.fcu.decls.traits.get(imp.trait_decl.0).copied() else {
            return;
        };

        let mut allowed: Vec<(u32, Projection, Option<(DeclId, u32)>)> = Vec::new();
        for &(slot, ord) in &reach_views {
            let Some(&tr_view_raw) = self
                .pt
                .fcu
                .pool
                .extra_slice(tr_hdr.members)
                .get(ord as usize)
            else {
                return;
            };
            let tr_view_decl = DeclId(tr_view_raw);
            let Some(view_name) = self.pt.fcu.decls.meta(tr_view_decl).map(|m| m.name) else {
                return;
            };
            let impl_view_decl = self
                .pt
                .fcu
                .pool
                .extra_slice(imp.methods)
                .iter()
                .copied()
                .map(DeclId)
                .find(|&m| {
                    self.pt
                        .fcu
                        .decls
                        .meta(m)
                        .is_some_and(|meta| meta.name == view_name)
                })
                .unwrap_or(tr_view_decl);
            let Ok(Some(view_body)) = self
                .provider
                .body_for(self.pt, VerifyKey::Decl(impl_view_decl))
            else {
                return;
            };
            let mut locals = FxHashMap::default();
            let mut visiting = FxHashSet::default();
            visiting.insert(impl_view_decl);
            let Some(targets) = self.collect_spec_view_targets(
                view_body.as_ref().as_ref(),
                view_body.root,
                &mut locals,
                &mut visiting,
                0,
            ) else {
                return;
            };
            for (t_slot, t_proj, t_abs) in targets {
                if t_slot == 0 {
                    allowed.push((slot, t_proj, t_abs));
                }
            }
        }

        let mut parametric_slots: SmallVec<[u32; 4]> = SmallVec::new();
        if allowed.is_empty()
            && let Some(impl_sig) = self.pt.fcu.decls.sigs.get(self.body.header.decl.0)
        {
            let mut param_edges = Vec::new();
            append_parametric_reachability(self.pt.fcu, impl_sig.sig, &mut param_edges);
            for pe in param_edges {
                if pe.source_kind == ReachSourceKind::Param
                    && !parametric_slots.contains(&pe.param_slot)
                {
                    parametric_slots.push(pe.param_slot);
                }
            }
        }

        let has_abstract_allowed = allowed.iter().any(|(_, _, a_abs)| a_abs.is_some());
        let actuals = self.returned_abstract_views.clone();
        for (r_slot, r_field, r_abs, r_loaded_ptr, ret_expr) in actuals {
            // Concrete-vs-concrete return reachability (`r_abs.is_none()` and no abstract
            // trait views in `allowed`) is already enforced by step 3 of
            // `enforce_contract_boundaries`; avoid emitting duplicate diagnostics.
            if r_abs.is_none() && !has_abstract_allowed {
                continue;
            }
            // When the trait's default spec view is `empty_view()` (`allowed.is_empty()`):
            // - transformed parametric values (e.g. `MapIterator.next` via indirect `f(val)` or
            //   `CopiedIterator.next` via `raw.read(p)` returning generic `?U`/`?Inner`) are
            //   governed by parametric value provenance rather than direct abstract view forwarding.
            if allowed.is_empty() && r_loaded_ptr && parametric_slots.contains(&r_slot) {
                continue;
            }
            let covered = allowed.iter().any(|(a_slot, a_field, a_abs)| {
                if *a_slot != r_slot {
                    return false;
                }
                match (a_abs, r_abs) {
                    (Some((at, ao)), Some((rt, ro))) => {
                        *at == rt
                            && *ao == ro
                            && a_field.indices().is_some()
                            && a_field.indices() == r_field.indices()
                    }
                    (None, Some(_)) => false,
                    (_, None) => {
                        a_field.covers(&r_field)
                            || (a_field.indices().is_some()
                                && a_field.indices() == r_field.indices())
                    }
                }
            });
            if !covered {
                let code = diag_code::UNDECLARED_RETURN_REACHABILITY;
                if self.try_mark_reported(code, ret_expr, r_slot) {
                    let pname = self.format_param_view(r_slot, &r_field);
                    self.emit_error_with_notes(
                        ret_expr,
                        None,
                        code,
                        format!(
                            "trait method returns view derived from `{pname}` that does not match the declared abstract return view"
                        ),
                        Vec::new(),
                    );
                }
            }
        }
    }

    // A method's own outcomes do not replace the guarantees visible to
    // generic callers. Use parameter slots, not implementation names.
    fn check_trait_accesses(&mut self) {
        let Some(member) =
            crate::flow_behavior::resolve_impl_trait_member(self.pt.fcu, self.body.header.decl)
        else {
            return;
        };
        let Some(sig) = self.provider.resolve_decl_sig(self.pt, member) else {
            return;
        };
        let Some(contract) = self.provider.resolve_contract(self.pt, member) else {
            return;
        };
        if contract.outcomes.is_empty() {
            return;
        }
        let words = self.pt.fcu.pool.extra_slice(sig.result_guarantees);
        let empty =
            SignatureGuarantee::decode(words).any(|g| matches!(g, SignatureGuarantee::Empty));
        let system =
            SignatureGuarantee::decode(words).any(|g| matches!(g, SignatureGuarantee::System));
        let mut allowed = Vec::new();
        let mut precise = empty;
        for g in SignatureGuarantee::decode(words) {
            let Some(access) = FootprintEntry::from_guarantee(g) else {
                continue;
            };
            precise |= matches!(access.kind, FootprintKind::Read | FootprintKind::Write);
            if let SignatureGuarantee::ReadView(_, ordinal)
            | SignatureGuarantee::WriteView(_, ordinal) = g
                && let Some(roots) = self.trait_view_accesses(ordinal, &access)
            {
                allowed.extend(roots);
            } else {
                allowed.push(access);
            }
        }
        if !precise {
            return;
        }
        for actual in self.output.footprint.clone() {
            if actual.kind == FootprintKind::Read
                && actual.root_kind == FootprintRootKind::RootRegion
                && actual.slot == MemoryRootKind::Constant as u32
            {
                continue;
            }
            let covered = match actual.kind {
                FootprintKind::Read | FootprintKind::Write => footprint_subsumed(&actual, &allowed),
                FootprintKind::System => system,
                // Kill and connect may have only partial signature projections.
                _ => !empty,
            };
            if !covered {
                self.emit_outcome_violation(
                    diag_code::TRAIT_CONTRACT_VIOLATION,
                    actual,
                    body_ir::SourceRange::DUMMY,
                    None,
                );
            }
        }
    }

    /// Enforce `ContractBoundary` (`Private | Public | CaseDef | TraitMethod`), `pure fn`
    /// promises, explicit `outcomes` upper bounds, and `&r T` return reachability declarations.
    fn enforce_contract_boundaries(&mut self, state: &TwoGraphState, declared_pure: bool) {
        // 1. `pure fn` contract enforcement (P4 runtime purity): strictly forbids `system()`,
        //    external reads outside value inputs and all external writes/kills, even in `unsafe`,
        //    mutable/volatile global statics, impure calls, impure `Drop`, and dropping unconstrained generic `T`.
        if declared_pure {
            let system_fp = self
                .output
                .footprint
                .iter()
                .cloned()
                .find(|e| e.kind == FootprintKind::System);
            let external_fp = self.output.footprint.iter().cloned().find(|e| {
                if self.is_receiver_read(e) {
                    return false;
                }
                if e.kind == FootprintKind::Read
                    && e.root_kind == FootprintRootKind::RootRegion
                    && e.slot == MemoryRootKind::Constant as u32
                {
                    return false;
                }
                if e.kind == FootprintKind::Read
                    && e.root_kind == FootprintRootKind::GlobalStatic
                    && self.classify_static_read(DeclId(e.slot)) == StaticReadKind::Immutable
                {
                    return false;
                }
                matches!(
                    e.kind,
                    FootprintKind::Read | FootprintKind::Write | FootprintKind::Kill
                ) && matches!(
                    e.root_kind,
                    FootprintRootKind::Param
                        | FootprintRootKind::GlobalStatic
                        | FootprintRootKind::RootRegion
                )
            });
            if system_fp.is_some()
                || external_fp.is_some()
                || (self.output.purity_tier as u8) < (PurityTier::P4 as u8)
            {
                let mut notes = Vec::new();
                let (primary_expr, span_override, msg) = if let Some(sfp) = system_fp {
                    let site = self.footprint_sites.get(&sfp).copied().unwrap_or_default();
                    let expr = if site.expr.is_some() {
                        site.expr
                    } else {
                        self.body.root
                    };
                    let sp = if site.drop_local.is_some() {
                        self.scope_exit_span(expr)
                    } else {
                        None
                    };
                    if let Some(callee) = site.callee {
                        self.push_help(
                            &mut notes,
                            format!(
                                "callee `{}` performs `system()` side effects",
                                self.decl_short_name(callee)
                            ),
                        );
                    }
                    let msg = if let Some(drop_loc) = site.drop_local {
                        let loc_desc = self.describe_resource(ResourceOrigin::Local(drop_loc));
                        format!(
                            "`pure fn` cannot perform `system()` I/O or external side effects (P4): implicit `Drop` of {loc_desc} is impure"
                        )
                    } else {
                        "`pure fn` cannot perform `system()` I/O or external side effects (P4)"
                            .to_string()
                    };
                    (expr, sp, msg)
                } else if let Some(efp) = external_fp {
                    let site = self.footprint_sites.get(&efp).copied().unwrap_or_default();
                    let expr = if site.expr.is_some() {
                        site.expr
                    } else {
                        self.body.root
                    };
                    let fp_text = self.format_footprint_entry(&efp);
                    if let Some(callee) = site.callee {
                        self.push_help(
                            &mut notes,
                            format!(
                                "callee `{}` performs `{fp_text}`",
                                self.decl_short_name(callee)
                            ),
                        );
                    }
                    (
                        expr,
                        None,
                        format!(
                            "`pure fn` cannot perform `{fp_text}`: external pointer or global memory access violates P4 purity"
                        ),
                    )
                } else if let Some((call_expr, callee_opt)) = self.impure_call_site {
                    let msg = if let Some(callee) = callee_opt {
                        format!(
                            "`pure fn` cannot call impure function `{}` (violates P4 purity contract)",
                            self.decl_short_name(callee)
                        )
                    } else {
                        "`pure fn` violates P4 purity contract (impure call or indirect non-pure function call)"
                            .to_string()
                    };
                    (call_expr, None, msg)
                } else if let Some((ty, drop_site)) = self.impure_drop_site {
                    let ty_str = self.format_type_short(ty);
                    let (expr, sp, loc_part) = match drop_site {
                        Some((loc, de)) => (
                            de,
                            self.scope_exit_span(de),
                            format!(" of {}", self.describe_resource(ResourceOrigin::Local(loc))),
                        ),
                        None => (self.body.root, None, String::new()),
                    };
                    (
                        expr,
                        sp,
                        format!(
                            "`pure fn` violates P4 purity contract: implicit `Drop`{loc_part} of `{ty_str}` may perform impure side effects"
                        ),
                    )
                } else {
                    (
                        self.body.root,
                        None,
                        "`pure fn` violates P4 purity contract (impure call or impure/unknown `Drop`)"
                            .to_string(),
                    )
                };
                self.push_help(
                    &mut notes,
                    "`pure fn` (P4) prohibits `system()` I/O, external pointer reads/writes, global mutable state, and impure `Drop`"
                        .to_string(),
                );
                self.emit_error_with_notes(
                    primary_expr,
                    span_override,
                    diag_code::PURE_VIOLATION,
                    msg,
                    notes,
                );
            }
        }

        self.check_trait_accesses();
        self.check_trait_return_views();
        // 2. Explicit `outcomes` upper-bound check (enforced on ALL boundaries when present!).
        if let Some(outcomes) = self.body.contracts.outcomes {
            let code = if self.boundary == ContractBoundary::TraitMethod {
                diag_code::TRAIT_CONTRACT_VIOLATION
            } else {
                diag_code::OUTCOME_FOOTPRINT_EXCEEDED
            };
            let mut export_allowed = Vec::new();
            match outcomes {
                CompactOutcomesRef::Unconditional { effect, source } => {
                    self.collect_allowed_outcomes(state, effect, &mut export_allowed);
                    let actuals = self.output.footprint.clone();
                    for actual in actuals {
                        // `read(.constant)` is implicitly allowed without surface annotation (`memory-effects.md`).
                        if actual.kind == FootprintKind::Read
                            && actual.root_kind == FootprintRootKind::RootRegion
                            && actual.slot == MemoryRootKind::Constant as u32
                        {
                            continue;
                        }
                        if !footprint_subsumed(&actual, &export_allowed) {
                            self.emit_outcome_violation(code, actual, source, None);
                        }
                    }
                }
                CompactOutcomesRef::Conditional { cases, source } => {
                    let mut case_entries: SmallVec<
                        [(
                            Option<(PathFact, bool)>,
                            bool,
                            Vec<FootprintEntry>,
                            Option<String>,
                            body_ir::SourceRange,
                        ); 4],
                    > = SmallVec::new();
                    let mut has_tracked_bool_cond = false;
                    for c in cases {
                        let is_else = c.condition.is_none();
                        let cond_fact = if is_else {
                            None
                        } else {
                            self.extract_bool_fact(c.condition).or_else(|| {
                                self.matched_conditions
                                    .contains(&c.condition)
                                    .then_some((PathFact::Entry(c.condition), true))
                            })
                        };
                        if cond_fact.is_some() {
                            has_tracked_bool_cond = true;
                        }
                        let mut case_allowed = Vec::new();
                        self.collect_allowed_outcomes(state, c.effect, &mut case_allowed);
                        export_allowed.extend(case_allowed.iter().cloned());
                        let label_name = c
                            .label
                            .get()
                            .map(|sym| self.pt.fcu.pool.sym_str(sym).to_string());
                        case_entries.push((cond_fact, is_else, case_allowed, label_name, c.source));
                    }

                    if has_tracked_bool_cond {
                        let guarded = self.guarded_footprints.clone();
                        let mut reported: SmallVec<[FootprintEntry; 4]> = SmallVec::new();
                        for (actual, facts) in guarded {
                            if actual.kind == FootprintKind::Read
                                && actual.root_kind == FootprintRootKind::RootRegion
                                && actual.slot == MemoryRootKind::Constant as u32
                            {
                                continue;
                            }
                            let mut applicable: SmallVec<
                                [(&[FootprintEntry], Option<String>, body_ir::SourceRange); 4],
                            > = SmallVec::new();
                            for (cond_fact, is_else, case_allowed, lbl, crange) in &case_entries {
                                if *is_else {
                                    applicable.push((
                                        case_allowed.as_slice(),
                                        lbl.clone(),
                                        *crange,
                                    ));
                                    break;
                                }
                                if let Some((clocal, cval)) = cond_fact {
                                    if let Some(&(_, actual_val)) =
                                        facts.iter().find(|(l, _)| l == clocal)
                                    {
                                        if actual_val == *cval {
                                            applicable.push((
                                                case_allowed.as_slice(),
                                                lbl.clone(),
                                                *crange,
                                            ));
                                            break;
                                        } else {
                                            continue;
                                        }
                                    }
                                }
                                applicable.push((case_allowed.as_slice(), lbl.clone(), *crange));
                            }
                            let failing_branch =
                                applicable.iter().find_map(|(allowed, lbl, cr)| {
                                    if !footprint_subsumed(&actual, allowed) {
                                        Some((lbl.clone(), *cr))
                                    } else {
                                        None
                                    }
                                });
                            let subsumed = !applicable.is_empty() && failing_branch.is_none();
                            if !subsumed && !reported.contains(&actual) {
                                reported.push(actual.clone());
                                self.emit_outcome_violation(code, actual, source, failing_branch);
                            }
                        }
                    } else {
                        let actuals = self.output.footprint.clone();
                        for actual in actuals {
                            if actual.kind == FootprintKind::Read
                                && actual.root_kind == FootprintRootKind::RootRegion
                                && actual.slot == MemoryRootKind::Constant as u32
                            {
                                continue;
                            }
                            if !footprint_subsumed(&actual, &export_allowed) {
                                self.emit_outcome_violation(code, actual, source, None);
                            }
                        }
                    }
                }
            }
            // For public/interface boundaries, publish declared `Kill`, `System`, and `Connect`
            // outcomes into the exported summary footprint so downstream callers observe kills
            // and cross-parameter pointer connections!
            if self.boundary != ContractBoundary::Private {
                for a in export_allowed {
                    if matches!(
                        a.kind,
                        FootprintKind::Kill | FootprintKind::System | FootprintKind::Connect
                    ) {
                        self.record_footprint(a);
                    }
                }
            }
        } else if self.boundary != ContractBoundary::Private
            && self.body.header.safety() != Some(body_ir::SafetyLevel::Unsafe)
        {
            // Unannotated `pub fn` / interface boundary (`memory-effects.md`):
            // the mechanical default upper bound does NOT grant `connect(src, dst)` between
            // parameters or into global storage because signature-only callers cannot infer it
            // from the body (Issue 0022).
            let code = if self.boundary == ContractBoundary::TraitMethod {
                diag_code::TRAIT_CONTRACT_VIOLATION
            } else {
                diag_code::OUTCOME_FOOTPRINT_EXCEEDED
            };
            let connects: SmallVec<[FootprintEntry; 4]> = self
                .output
                .footprint
                .iter()
                .filter(|fp| fp.kind == FootprintKind::Connect)
                .cloned()
                .collect();
            for actual in connects {
                let fp_text = self.format_footprint_entry(&actual);
                let site = self
                    .footprint_sites
                    .get(&actual)
                    .copied()
                    .unwrap_or_default();
                let primary_expr = if site.expr.is_some() {
                    site.expr
                } else {
                    self.body.root
                };
                let mut notes = Vec::new();
                self.push_help(
                    &mut notes,
                    format!(
                        "help: declare an explicit `where outcomes ... and {fp_text}` clause on this public/interface signature"
                    ),
                );
                self.emit_error_with_notes(
                    primary_expr,
                    None,
                    code,
                    format!(
                        "undeclared memory connection `{fp_text}` across public/interface boundary: cross-parameter or global pointer storage must be declared in `outcomes`"
                    ),
                    notes,
                );
            }
            // Issue 0126 & Issue 0142: an unannotated public/interface function that invalidates
            // (`kill`) a parameter or its interior buffer — whether via direct pointer overwrite
            // (`pb.* = Box.new(...)`, `p.* = v`) OR via calling a mutating method (`v.push(...)`,
            // `s.push_str(...)`, `m.insert(...)`) — MUST declare an explicit `outcomes kill(...)`
            // clause, because signature-only callers cannot infer `kill` from an unannotated
            // public signature.
            let mut param_kills: SmallVec<[FootprintEntry; 4]> = self
                .output
                .footprint
                .iter()
                .filter(|fp| {
                    fp.kind == FootprintKind::Kill && fp.root_kind == FootprintRootKind::Param
                })
                .cloned()
                .collect();
            for wk in &self.write_ptr_param_kills {
                if !param_kills.contains(wk) {
                    param_kills.push(wk.clone());
                }
            }
            for actual in param_kills {
                let fp_text = self.format_footprint_entry(&actual);
                let site = self
                    .footprint_sites
                    .get(&actual)
                    .copied()
                    .unwrap_or_default();
                let primary_expr = if site.expr.is_some() {
                    site.expr
                } else {
                    self.body.root
                };
                let mut notes = Vec::new();
                self.push_help(
                    &mut notes,
                    format!(
                        "help: declare an explicit `where outcomes ... and {fp_text}` clause on this public/interface signature"
                    ),
                );
                self.emit_error_with_notes(
                    primary_expr,
                    None,
                    code,
                    format!(
                        "undeclared resource invalidation `{fp_text}` across public/interface boundary: killing or reallocating a parameter resource must be declared in `outcomes`"
                    ),
                    notes,
                );
            }
        }

        // 3. Private bodies infer omitted reachability, but explicit targets
        // constrain them just as they constrain public declarations.
        if self.boundary != ContractBoundary::Private
            || !self.body.contracts.result_reachability.is_empty()
        {
            let mut declared: Vec<(u32, Projection)> = Vec::new();
            let mut existing_reach_spans: SmallVec<[body_ir::SourceRange; 4]> = SmallVec::new();
            // Custom `case` pattern views implicitly project views out of `*self` (param 0).
            if self.boundary == ContractBoundary::CaseDef {
                declared.push((0, Projection::Whole));
            }
            let mut declared_any_external = false;
            let signature = self
                .provider
                .resolve_decl_sig(self.pt, self.body.header.decl);
            let direct_allocation = signature.as_ref().is_some_and(|sig| {
                SignatureGuarantee::decode(self.pt.fcu.pool.extra_slice(sig.result_guarantees))
                    .any(|g| matches!(g, SignatureGuarantee::ReachAllocation(..)))
            });
            for entry in self.body.contracts.reachability_targets(self.body.extra) {
                existing_reach_spans.push(entry.source);
                let mut roots = Vec::new();
                self.collect_spec_view_roots_inner(
                    state,
                    entry.view,
                    direct_allocation,
                    &mut roots,
                );
                for (rk, slot, path) in roots {
                    if rk == FootprintRootKind::Param {
                        if !declared.iter().any(|(s, p)| *s == slot && *p == path) {
                            declared.push((slot, path));
                        }
                    } else if rk == FootprintRootKind::RootRegion
                        && slot == MemoryRootKind::External as u32
                    {
                        declared_any_external = true;
                    }
                }
            }
            // Also include signature-level `SignatureGuarantee::Reach` / `ReachDeref` entries
            // (e.g. declared via `meta.FunctionBuilder.add_return_reach`).
            if let Some(sig) = signature
                && !sig.result_guarantees.is_empty()
            {
                let words = self.pt.fcu.pool.extra_slice(sig.result_guarantees);
                for g in SignatureGuarantee::decode(words) {
                    let entry = match g {
                        SignatureGuarantee::Reach(slot, path) => {
                            let proj = Projection::fields(path);
                            Some((slot, proj))
                        }
                        SignatureGuarantee::ReachDeref(slot, path) => {
                            Some((slot, Projection::DerefPath(path.into())))
                        }
                        SignatureGuarantee::CallViewParam(fn_slot, arg_slots) => {
                            if !declared
                                .iter()
                                .any(|(s, p)| *s == fn_slot && *p == Projection::Whole)
                            {
                                declared.push((fn_slot, Projection::Whole));
                            }
                            for &arg_slot in arg_slots {
                                if arg_slot != u32::MAX
                                    && !declared
                                        .iter()
                                        .any(|(s, p)| *s == arg_slot && *p == Projection::Whole)
                                {
                                    declared.push((arg_slot, Projection::Whole));
                                }
                            }
                            None
                        }
                        _ => None,
                    };
                    // A signature can conservatively export a whole slot for
                    // an opaque call. Do not erase a precise local projection
                    // when checking the implementation of that same contract.
                    if let Some((slot, path)) = entry
                        && !(path == Projection::Whole && declared.iter().any(|(s, _)| *s == slot))
                        && !declared.iter().any(|(s, p)| *s == slot && *p == path)
                    {
                        declared.push((slot, path));
                    }
                }
            }
            for (slot, path) in &declared {
                let edge = ReachabilityEdge {
                    source_kind: ReachSourceKind::Param,
                    param_slot: *slot,
                    field_index: path.clone(),
                    strength: DepStrength::Alive,
                };
                if !self.output.reachability.contains(&edge) {
                    self.output.reachability.push(edge);
                }
            }
            if !declared_any_external {
                if let Some(sig) = self.pt.fcu.decls.sigs.get(self.body.header.decl.0) {
                    let mut param_edges: Vec<ReachabilityEdge> = declared
                        .iter()
                        .map(|(slot, path)| ReachabilityEdge {
                            source_kind: ReachSourceKind::Param,
                            param_slot: *slot,
                            field_index: path.clone(),
                            strength: DepStrength::Alive,
                        })
                        .collect();
                    let before_len = param_edges.len();
                    append_parametric_reachability(self.pt.fcu, sig.sig, &mut param_edges);
                    for pe in param_edges.into_iter().skip(before_len) {
                        if pe.source_kind == ReachSourceKind::Param {
                            declared.push((pe.param_slot, Projection::Whole));
                            if !self.output.reachability.contains(&pe) {
                                self.output.reachability.push(pe);
                            }
                        }
                    }
                }
            }
            if !declared_any_external {
                let edges = self.output.reachability.clone();
                let mut missing_params: SmallVec<
                    [((u32, Projection), Option<(ExprId, ExprId)>); 4],
                > = SmallVec::new();
                for edge in edges {
                    if edge.source_kind == ReachSourceKind::Param
                        && !declared
                            .iter()
                            .any(|(s, p)| *s == edge.param_slot && p.covers(&edge.field_index))
                        && !missing_params
                            .iter()
                            .any(|((s, p), _)| *s == edge.param_slot && *p == edge.field_index)
                    {
                        let site = self.reach_sites.get(&edge).copied();
                        missing_params.push(((edge.param_slot, edge.field_index), site));
                    }
                }
                if !missing_params.is_empty() {
                    missing_params.sort_by_key(|((slot, _), _)| *slot);
                    let code = if self.boundary == ContractBoundary::TraitMethod {
                        diag_code::TRAIT_CONTRACT_VIOLATION
                    } else {
                        diag_code::UNDECLARED_RETURN_REACHABILITY
                    };
                    let boundary_desc = match self.boundary {
                        ContractBoundary::Public => "public function",
                        ContractBoundary::TraitMethod => "trait method",
                        ContractBoundary::CaseDef => "case definition",
                        ContractBoundary::Private => "function",
                    };
                    let missing_names: Vec<String> = missing_params
                        .iter()
                        .map(|((slot, path), _)| self.format_param_view(*slot, path))
                        .collect();
                    let missing_quals: String = missing_names
                        .iter()
                        .map(|n| format!("&{n}"))
                        .collect::<Vec<_>>()
                        .join(" ");

                    let primary_expr = missing_params
                        .iter()
                        .find_map(|(_, site)| site.map(|(ret_e, _)| ret_e))
                        .unwrap_or_else(|| self.tail_return_expr(self.body.root));
                    let primary_span = self.expr_span(primary_expr);

                    let msg = if missing_names.len() == 1 {
                        format!(
                            "{boundary_desc} returns view depending on parameter `{}` without declaring `{missing_quals}` in return type",
                            missing_names[0]
                        )
                    } else {
                        let list = missing_names
                            .iter()
                            .map(|n| format!("`{n}`"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!(
                            "{boundary_desc} returns view depending on parameters {list} without declaring `{missing_quals}` in return type"
                        )
                    };

                    let mut notes = Vec::new();
                    for ((slot, path), site) in &missing_params {
                        let pname = self.format_param_view(*slot, path);
                        if let Some((ret_e, orig_e)) = *site {
                            if orig_e != self.body.root
                                && let Some(osp) = self.valid_expr_span(orig_e)
                                && osp != primary_span
                            {
                                self.push_note_span(
                                    &mut notes,
                                    osp,
                                    format!("returned view derives from parameter `{pname}` here"),
                                );
                            } else if ret_e != self.body.root
                                && let Some(rsp) = self.valid_expr_span(ret_e)
                                && rsp != primary_span
                            {
                                self.push_note_span(
                                    &mut notes,
                                    rsp,
                                    format!("view depending on parameter `{pname}` returned here"),
                                );
                            }
                        }
                    }
                    if let Some(&first_existing) = existing_reach_spans.first()
                        && let Some(esp) = self.valid_range_span(first_existing)
                    {
                        let existing_str = declared
                            .iter()
                            .map(|(s, p)| format!("&{}", self.format_param_view(*s, p)))
                            .collect::<Vec<_>>()
                            .join(" ");
                        self.push_note_span(
                            &mut notes,
                            esp,
                            format!("return type only declares `{existing_str}` reachability here"),
                        );
                    }

                    // Build exact combined suggestion (`-> &a &b str`) per `docs/resource-management/reachability.md`!
                    let mut all_slots = declared.clone();
                    for (slot, _) in &missing_params {
                        if !all_slots.contains(slot) {
                            all_slots.push(slot.clone());
                        }
                    }
                    all_slots.sort_unstable();
                    let full_quals: String = all_slots
                        .iter()
                        .map(|(s, p)| format!("&{}", self.format_param_view(*s, p)))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let ret_ty_str = self
                        .body
                        .tys
                        .cores
                        .get(self.body.root.index())
                        .copied()
                        .filter(|&t| t != TermId::ANY_TYPE && t != TermId::VOID)
                        .map(|t| self.format_type_short(t));
                    let sig_hint = match ret_ty_str {
                        Some(ref rt) => format!("-> {full_quals} {rt}"),
                        None => format!("-> {full_quals} ..."),
                    };
                    self.push_help(
                        &mut notes,
                        format!(
                            "help: declare the return reachability on the signature, e.g. `{sig_hint}`"
                        ),
                    );
                    self.push_help(
                        &mut notes,
                        "public and interface functions do not infer return `&r T` reachability from their bodies; only private functions infer it automatically"
                            .to_string(),
                    );
                    self.emit_error_with_notes(primary_expr, None, code, msg, notes);
                }
            }
        }
    }

    /// Certify per-parameter LLVM pointer attributes (`NOALIAS`, `READONLY`, `WRITEONLY`, `NOCAPTURE`).
    fn finalize_param_contracts(&mut self, affine_params: &[ParamContractEntry]) {
        let param_count = (self.body.header.param_count as usize).min(self.body.locals.len());
        let total_param_count =
            (param_count + self.body.header.env_param_count as usize).min(self.body.locals.len());
        // Issue 0171: collect ALL pointer- or view-bearing parameters across BOTH regular params
        // (`0..param_count`) AND `quote` runtime-dependent `env_params`
        // (`param_count..total_param_count`), including `lift *T` and non-pointer aggregates that
        // may transitively carry a pointer/view (`Slice<T>`, `str`, structs/tuples/enums/optionals
        // containing `*T`, `%c fn`, `dyn Trait`, opaque generic `T`).
        let alias_capable_params: Vec<u16> = (0..total_param_count)
            .filter(|&idx| {
                let ty = self.body.locals[idx].ty.core;
                type_is_pointer(self.pt.fcu, ty)
                    || type_may_carry_view(self.pt.fcu, ty, &self.view_protocol_traits)
                    || type_may_contain_closure(self.pt.fcu, ty, 0)
            })
            .map(|idx| idx as u16)
            .collect();

        let mut contracts = Vec::with_capacity(param_count);
        for i in 0..param_count {
            let disposition = affine_params
                .get(i)
                .map(|p| p.disposition)
                .unwrap_or_default();
            let mut attrs = affine_params
                .get(i)
                .map(|p| p.ptr_attrs & PointerParamAttrs::CALLABLE_MULTI)
                .unwrap_or_default();
            attrs |= self.param_indirect[i];
            if self.param_nonescaping_args.get(i).copied().unwrap_or(false)
                || self.pt.fcu.pool.has_callback_guarantee(
                    self.body.locals[i].ty.core,
                    semantic_pool::callback_guarantee::NONESCAPING_ARGS,
                )
            {
                attrs |= PointerParamAttrs::CALLABLE_NONESCAPING_ARGS;
            }
            if self
                .param_carried_separated
                .get(i)
                .copied()
                .unwrap_or(false)
            {
                attrs |= PointerParamAttrs::CARRIED_SEPARATED;
            }
            let is_ptr = type_is_pointer(self.pt.fcu, self.body.locals[i].ty.core);
            if is_ptr {
                let rd = self.param_read.get(i).copied().unwrap_or(false);
                let wr = self.param_written.get(i).copied().unwrap_or(false);
                let cap = self.param_captured.get(i).copied().unwrap_or(false);
                // Issue 0162: NEVER certify LLVM `readonly` or `writeonly` when the pointer
                // parameter may be captured (`cap == true`), because any alias derived from the
                // captured pointer may be read or written by opaque callees, helpers, or effects!
                if !cap {
                    if rd && !wr {
                        attrs |= PointerParamAttrs::READONLY;
                    } else if wr && !rd {
                        attrs |= PointerParamAttrs::WRITEONLY;
                    }
                }
                if !cap && !self.output.has_dynamic_call {
                    attrs |= PointerParamAttrs::NOCAPTURE;
                }
                // Issue 0171: certify LLVM `noalias` iff this pointer param is uncaptured, no
                // global/dynamic/effect aliasing access occurred, AND this param is proven
                // separated from EVERY other pointer- or view-bearing parameter (including `quote`
                // runtime-dependent `env_params` and pointer-carrying aggregates)!
                let no_global_alias = !matches!(
                    self.output.memory_effect,
                    MemoryEffect::ReadOnly | MemoryEffect::Unknown
                ) && !cap
                    && !self.output.has_dynamic_call
                    && self.output.observed_effects.is_empty();
                let separated_from_all_others = alias_capable_params.iter().all(|&other| {
                    other == i as u16
                        || (other < param_count as u16
                            && SeparatedPair::canonical(i as u16, other)
                                .is_some_and(|pair| self.output.separated_pairs.contains(&pair)))
                });
                if separated_from_all_others && no_global_alias {
                    attrs |= PointerParamAttrs::NOALIAS;
                }
            }
            contracts.push(ParamContractEntry {
                param_index: i as u16,
                disposition,
                ptr_attrs: attrs,
            });
        }
        self.output.param_contracts = contracts;
    }
}

/// Run Sub-Verifier 2 (two-graph memory effects, `&r T` reachability, contract boundaries &
/// `separated(param_i, param_j)` alias-disjointness proofs) on a single `BodyIrRef`.
#[allow(clippy::too_many_arguments)]
pub fn verify_memory_effects(
    pt: &mut PerThread<'_>,
    unit: AnalUnit,
    file: FileId,
    caller_module: ModuleId,
    boundary: ContractBoundary,
    declared_pure: bool,
    body: BodyIrRef<'_>,
    affine: &AffineCleanupOutput,
    provider: &dyn VerifyBodyProvider,
    oracle: &mut dyn CalleeOracle,
) -> MemoryEffectOutput {
    let param_count = (body.header.param_count as usize).min(body.locals.len());
    let view_protocol_traits = collect_memory_view_protocol_traits(pt.fcu);
    let sync_trait = find_std_sync_trait(pt.fcu);
    let mut state = TwoGraphState::new(pt.fcu, body, &view_protocol_traits);
    for i in 0..param_count {
        if pt.fcu.pool.has_callback_guarantee(
            body.locals[i].ty.core,
            semantic_pool::callback_guarantee::NONESCAPING_ARGS,
        ) {
            state.local_nonescaping_args[i] = true;
        }
    }

    let mut scheduled_drops: FxHashMap<_, SmallVec<[PointerParamAttrs; 2]>> = FxHashMap::default();
    let mut scheduled_drops_by_expr: FxHashMap<ExprId, SmallVec<[LocalIdx; 4]>> =
        FxHashMap::default();
    for site in &affine.cleanup_sites {
        if matches!(
            site.action,
            CleanupAction::ScopeExitDrop
                | CleanupAction::DropUnconditional
                | CleanupAction::DropConditional
                | CleanupAction::DropPartialField
        ) {
            let site_expr = ExprId(site.expr_id);
            let receivers = scheduled_drops.entry((site_expr, site.local)).or_default();
            let summaries =
                if site.action == CleanupAction::DropPartialField && site.field_index.is_none() {
                    &affine.direct_receivers
                } else {
                    &affine.drop_receivers
                };
            if let Some(&attrs) = summaries.get(&site.drop_ty) {
                receivers.push(attrs);
            }
            let entry = scheduled_drops_by_expr.entry(site_expr).or_default();
            if !entry.contains(&site.local) {
                entry.push(site.local);
            }
        }
    }

    let signature = provider.resolve_decl_sig(pt, body.header.decl);
    let value_receiver =
        signature.is_some_and(|sig| sig.attrs.contains(fcu::DeclAttrBits::VALUE_RECEIVER));
    let mut verifier = MemoryVerifier {
        value_receiver,
        pt,
        unit,
        file,
        caller_module,
        boundary,
        body,
        provider,
        oracle,
        output: MemoryEffectOutput::default(),
        reach_facts: ReachFacts::default(),
        assumed_separated: FxHashSet::default(),
        param_read: vec![false; param_count],
        param_written: vec![false; param_count],
        drop_receivers: &affine.drop_receivers,
        drop_env_footprints: &affine.drop_env_footprints,
        relocated_drop_envs: FxHashSet::default(),
        param_indirect: vec![PointerParamAttrs::empty(); param_count],
        param_captured: vec![false; param_count],
        param_nonescaping_args: vec![false; param_count],
        param_carried_separated: vec![false; param_count],
        expr_nonescaping_args: FxHashSet::default(),
        closure_escaped_arg: None,
        returned_abstract_views: Vec::new(),
        scheduled_drops,
        scheduled_drops_by_expr,
        proven_copy_rigids: affine.proven_copy_rigids.clone(),
        view_protocol_traits,
        guarded_footprints: Vec::new(),
        matched_conditions: FxHashSet::default(),
        footprint_sites: FxHashMap::default(),
        reach_sites: FxHashMap::default(),
        impure_call_site: None,
        impure_drop_site: affine.impure_drop_site,
        reported_diags: FxHashSet::default(),
        reported_diag_spans: FxHashSet::default(),
        active_handler_kills: FxHashMap::default(),
        loop_stack: Vec::new(),
        guard_protected_nodes: Vec::new(),
        direct_ptr_access_exprs: collect_direct_ptr_access_exprs(body),
        effect_comp_borrowed: Vec::new(),
        effect_comp_dep_sets: Vec::new(),
        active_async_scopes: Vec::new(),
        active_handler_arms: Vec::new(),
        unsafe_depth: 0,
        suppress_loop_diags: false,
        expr_callable_borrows: FxHashMap::default(),
        expr_closure_invalidations: FxHashMap::default(),
        closure_return_sink: None,
        active_closure_param_nodes: SmallVec::new(),
        write_ptr_param_kills: SmallVec::new(),
        active_handler_frames: Vec::new(),
        sync_trait,
        async_arm_outer_write_limit: None,
        view_rel: ViewRelationSolver::new(),
        cap_store: CapStore::new(),
        closure_call_specs: FxHashMap::default(),
        closure_ret_outer_deps: FxHashMap::default(),
        local_call_specs: vec![None; body.locals.len()],
        local_closure_ret_outer_deps: vec![DepSet::new(); body.locals.len()],
        active_closure_param_nodes_indexed: SmallVec::new(),
        active_closure_effects: None,
    };

    // 1. Register `separated(param_i, param_j)` preconditions before evaluating body.
    verifier.collect_precondition_separations(&state);

    // 2. Fold implicit `DropGlue` side effects from Sub-Verifier 1 (`memory-effects.md`!).
    verifier.output.memory_effect =
        join_memory_effect(verifier.output.memory_effect, affine.drop_memory_effect);
    verifier.output.purity_tier =
        join_purity_tier(verifier.output.purity_tier, affine.drop_purity_tier);
    verifier.output.clears_no_free |= affine.drop_clears_no_free;
    verifier.output.clears_no_sync |= affine.drop_clears_no_sync;
    verifier.output.clears_no_trap |= affine.drop_clears_no_trap;
    verifier.output.clears_terminates |= affine.drop_clears_terminates;
    verifier.output.may_abort_oom |= affine.drop_may_abort_oom;
    verifier.output.has_callee_text_provenance |= affine.drop_has_text_provenance;
    if !affine.drop_footprint_sources.is_empty() {
        for (fp, drop_ty, drop_site) in affine.drop_footprint_sources.iter().cloned() {
            let (expr, drop_local) = match drop_site {
                Some((loc, de)) => (de, Some(loc)),
                None => (body.root, None),
            };
            verifier.record_footprint_guarded(
                fp,
                &[],
                FootprintSite {
                    expr,
                    callee: None,
                    drop_local,
                    drop_ty: Some(drop_ty),
                },
            );
        }
    } else {
        for fp in affine.drop_footprints.iter().cloned() {
            verifier.record_footprint_guarded(
                fp,
                &[],
                FootprintSite {
                    expr: body.root,
                    ..Default::default()
                },
            );
        }
    }

    // 2b. Propagate inherited trait/interface `system()` outcome guarantees from `DeclSig`
    //     (e.g. open trait `outcomes Self.as(OpenEff).op_effect()` overridden to `system()`).
    let sig_guarantees = signature
        .filter(|sig| !sig.result_guarantees.is_empty())
        .map(|sig| {
            verifier
                .pt
                .fcu
                .pool
                .extra_slice(sig.result_guarantees)
                .to_vec()
        });
    let words = sig_guarantees.as_deref().unwrap_or_default();
    let param_count = body.header.param_count as usize;
    let sig_runtime_clause_count = verifier
        .pt
        .fcu
        .decls
        .sigs
        .get(body.header.decl.0)
        .map(|sig| {
            fcu_tyres::decode_param_decls(&verifier.pt.fcu.pool, sig.type_params)
                .into_iter()
                .filter(|p| p.sort == fcu::Sort::Runtime)
                .count()
        })
        .unwrap_or(0);
    let total_slot_count =
        param_count + (body.header.env_param_count as usize).max(sig_runtime_clause_count);
    for g in SignatureGuarantee::decode(words) {
        match g {
            SignatureGuarantee::GhostWritable(a) => {
                verifier.reach_facts.writable.insert(a);
                verifier
                    .cap_store
                    .add(ViewTerm::param(a), CapKind::Writable);
            }
            SignatureGuarantee::GhostReadOnly(a) => {
                verifier.reach_facts.read_only.insert(a);
                verifier
                    .cap_store
                    .add(ViewTerm::param(a), CapKind::ReadOnly);
            }
            SignatureGuarantee::GhostAlignment(a, n) => {
                let align = verifier.reach_facts.alignment.entry(a).or_default();
                *align = (*align).max(n);
                verifier
                    .cap_store
                    .add(ViewTerm::param(a), CapKind::Align(n));
            }
            SignatureGuarantee::ReachStatic(a) => {
                verifier.reach_facts.static_params.insert(a);
                verifier
                    .view_rel
                    .add_sub_view(ViewTerm::param(a), ViewTerm::Root(MemoryRootKind::Immortal));
                if let Some(slot) = verifier.local_call_specs.get_mut(a as usize) {
                    let spec = slot.get_or_insert_with(CallSpec::opaque_default);
                    spec.immortal_reach = true;
                }
            }
            SignatureGuarantee::ReachSubset(a, b) | SignatureGuarantee::SubView(a, b) => {
                verifier.reach_facts.subset.insert((a, b));
                verifier
                    .view_rel
                    .add_sub_view(ViewTerm::param(a), ViewTerm::param(b));
            }
            SignatureGuarantee::SubViewRoot(a, root_raw) => {
                if let Some(root) = MemoryRootKind::from_u8(root_raw as u8) {
                    verifier
                        .view_rel
                        .add_sub_view(ViewTerm::param(a), ViewTerm::Root(root));
                    if ViewRelationSolver::root_sub_view(root, MemoryRootKind::Immortal) {
                        verifier.reach_facts.static_params.insert(a);
                        if let Some(slot) = verifier.local_call_specs.get_mut(a as usize) {
                            let spec = slot.get_or_insert_with(CallSpec::opaque_default);
                            spec.immortal_reach = true;
                        }
                    }
                }
            }
            SignatureGuarantee::Repeatable(a) => {
                if let Some(slot) = verifier.local_call_specs.get_mut(a as usize) {
                    let spec = slot.get_or_insert_with(CallSpec::opaque_default);
                    spec.mode = CallMode::Repeatable;
                }
            }
            SignatureGuarantee::ReturnsOnly(a) => {
                if let Some(slot) = verifier.local_call_specs.get_mut(a as usize) {
                    slot.get_or_insert_with(CallSpec::opaque_default)
                        .returns_only = true;
                }
            }
            SignatureGuarantee::NonescapingArgs(a) => {
                if (a as usize) < param_count {
                    verifier.param_nonescaping_args[a as usize] = true;
                    state.local_nonescaping_args[a as usize] = true;
                }
                if let Some(slot) = verifier.local_call_specs.get_mut(a as usize) {
                    let spec = slot.get_or_insert_with(CallSpec::opaque_default);
                    spec.nonescaping_args = true;
                }
            }
            SignatureGuarantee::System => {
                verifier.record_footprint(FootprintEntry {
                    kind: FootprintKind::System,
                    root_kind: FootprintRootKind::RootRegion,
                    slot: MemoryRootKind::External as u32,
                    field_or_target: FootprintEntry::WHOLE_SLOT,
                });
            }
            SignatureGuarantee::Separated(a, b)
                if (a as usize) < total_slot_count && (b as usize) < total_slot_count =>
            {
                let term_of = |s: u32| {
                    if (s as usize) < param_count {
                        ViewTerm::param(s)
                    } else {
                        ViewTerm::env_param(s - param_count as u32)
                    }
                };
                verifier.view_rel.add_separated(term_of(a), term_of(b));
                if let Some(pair) = SeparatedPair::canonical(a as u16, b as u16) {
                    verifier.assumed_separated.insert(pair);
                    if !verifier.output.separated_pairs.contains(&pair) {
                        verifier.output.separated_pairs.push(pair);
                    }
                }
            }
            SignatureGuarantee::SeparatedCarried(a, b, mask)
                if (a as usize) < total_slot_count && (b as usize) < total_slot_count =>
            {
                if (mask & 1) != 0
                    && let Some(flag) = verifier.param_carried_separated.get_mut(a as usize)
                {
                    *flag = true;
                }
                if (mask & 2) != 0
                    && let Some(flag) = verifier.param_carried_separated.get_mut(b as usize)
                {
                    *flag = true;
                }
                if let Some(pair) = SeparatedPair::canonical(a as u16, b as u16) {
                    verifier.assumed_separated.insert(pair);
                    if !verifier.output.separated_pairs.contains(&pair) {
                        verifier.output.separated_pairs.push(pair);
                    }
                }
            }
            _ => {}
        }
    }

    // Issue 0180: a trait `impl` method MUST NOT strengthen its precondition by adding
    // `requires separated(a, b)` not declared on the trait method (callers via `dyn Trait` or
    // generic `<T: Trait>` only enforce the trait's declared `separated` pairs, so certifying
    // `NOALIAS` from an impl-only `separated` pair would cause sound-code `-O2` miscompilation).
    if let Some(trait_member) =
        crate::flow_behavior::resolve_impl_trait_member(verifier.pt.fcu, body.header.decl)
        && !verifier.assumed_separated.is_empty()
    {
        let mut trait_sep: FxHashSet<SeparatedPair> = FxHashSet::default();
        if let Some(tsig) = verifier
            .provider
            .resolve_decl_sig(verifier.pt, trait_member)
            && !tsig.result_guarantees.is_empty()
        {
            for g in
                SignatureGuarantee::decode(verifier.pt.fcu.pool.extra_slice(tsig.result_guarantees))
            {
                if let SignatureGuarantee::Separated(a, b)
                | SignatureGuarantee::SeparatedCarried(a, b, _) = g
                    && let Some(pair) = SeparatedPair::canonical(a as u16, b as u16)
                {
                    trait_sep.insert(pair);
                }
            }
        }
        let illegal: SmallVec<[SeparatedPair; 4]> = verifier
            .assumed_separated
            .iter()
            .copied()
            .filter(|p| !trait_sep.contains(p))
            .collect();
        for pair in illegal {
            verifier.assumed_separated.remove(&pair);
            verifier.output.separated_pairs.retain(|p| *p != pair);
            let impl_name = verifier.decl_short_name(body.header.decl);
            let trait_name = verifier.decl_short_name(trait_member);
            let pa = verifier.param_name(pair.param_a as u32);
            let pb = verifier.param_name(pair.param_b as u32);
            verifier.emit_error_with_notes(
                body.root,
                None,
                diag_code::SEPARATED_UNPROVEN,
                format!(
                    "trait implementation `{impl_name}` cannot add `requires separated({pa}, {pb})` not declared by trait method `{trait_name}`"
                ),
                Vec::new(),
            );
        }
    }

    // 3. Forward flow-sensitive two-graph evaluation over `body.root`.
    if body.root.is_some() {
        let tail_deps = verifier.eval_expr(&mut state, body.root);
        if !state.diverged {
            // Parameters live outside the root block. Process their normal
            // return cleanups before checking the returned views.
            for i in (0..param_count).rev() {
                let local = LocalIdx::new(i as u32);
                if verifier.scheduled_drops.contains_key(&(body.root, local)) {
                    verifier.check_dropck_for_local(&mut state, local, body.root);
                }
            }
            verifier.verify_return_deps(&state, &tail_deps, body.root);
        }
        // A `NoReturn` (`TermId::NEVER`) function never returns normally and MUST NOT receive
        // `VerifyFlags::TERMINATES` / LLVM `willreturn` (Issue 0037).
        if body.ty(body.root).core == TermId::NEVER {
            verifier.output.clears_terminates = true;
        }
    }
    verifier.flush_remaining_drop_env_footprints(&state, affine);
    if let Some(sig) = verifier.pt.fcu.decls.sigs.get(body.header.decl.0) {
        let mut sig_ty = sig.sig;
        for _ in 0..4 {
            match verifier.pt.fcu.pool.view(sig_ty) {
                semantic_pool::TermData::PureFunction(inner)
                | semantic_pool::TermData::UnsafeFunction(inner)
                | semantic_pool::TermData::ComptimeFunction(inner)
                | semantic_pool::TermData::AbiFunction { inner, .. }
                | semantic_pool::TermData::NormalFormFunction { inner, .. } => sig_ty = inner,
                _ => break,
            }
        }
        if let semantic_pool::TermData::Function { result, .. } = verifier.pt.fcu.pool.view(sig_ty)
            && result == TermId::NEVER
        {
            verifier.output.clears_terminates = true;
        }
    }

    // 4. Enforce `ContractBoundary`, `pure fn`, explicit `outcomes`, and `&r T` reachability.
    let is_pure_declared = declared_pure || body.header.flags.contains(BodyFlags::PURE);
    verifier.enforce_contract_boundaries(&state, is_pure_declared);

    // Publish the same declared upper bounds used for signature-only calls, including
    // accesses that may not occur on every branch of the implementation.
    for g in SignatureGuarantee::decode(words) {
        if let Some(edge) = ReachabilityEdge::from_guarantee(g)
            && !verifier.output.reachability.contains(&edge)
        {
            verifier.output.reachability.push(edge);
        }
        if verifier.boundary != ContractBoundary::Private {
            if let SignatureGuarantee::Separated(a, b) = g
                && let Some(pair) = SeparatedPair::canonical(a as u16, b as u16)
                && verifier.assumed_separated.contains(&pair)
                && !verifier.output.separated_pairs.contains(&pair)
            {
                verifier.output.separated_pairs.push(pair);
            }
            if let Some(fp) = FootprintEntry::from_guarantee(g) {
                verifier.record_footprint(fp);
            }
        }
    }
    if let Some(sig) = verifier.pt.fcu.decls.sigs.get(body.header.decl.0) {
        append_parametric_reachability(verifier.pt.fcu, sig.sig, &mut verifier.output.reachability);
    }

    // 5. Certify `param_contracts` (`noalias`, `readonly`, `writeonly`, `nocapture`).
    verifier.finalize_param_contracts(&affine.param_contracts);

    // 6. Soundness invariant for LLVM `memory(argmem: read)` / `memory(argmem: readwrite)`:
    //    if the function has NO direct pointer parameter (neither regular nor `quote` env),
    //    `ArgMem*` would assert no non-argument memory is touched even for pointers inside
    //    by-value aggregates (e.g. `fn take_one(a: Bomb)`), so promote to `ReadOnly`/`Unknown`
    //    (Issue 0032).
    let env_count = body.header.env_param_count as usize;
    let has_any_direct_ptr_param = (0..param_count)
        .any(|i| type_is_pointer(verifier.pt.fcu, body.locals[i].ty.core))
        || (param_count..(param_count + env_count).min(body.locals.len())).any(|i| {
            let mut t = body.locals[i].ty.core;
            if let semantic_pool::TermData::Lift(inner) = verifier.pt.fcu.pool.view(t) {
                t = inner;
            }
            type_is_pointer(verifier.pt.fcu, t)
        });
    if !has_any_direct_ptr_param {
        verifier.output.memory_effect = match verifier.output.memory_effect {
            MemoryEffect::ArgMemRead => MemoryEffect::ReadOnly,
            MemoryEffect::ArgMemReadWrite => MemoryEffect::Unknown,
            other => other,
        };
    }

    verifier.output
}

#[inline]
fn is_opaque_type_param(fcu: &fcu::Fcu, ty: TermId) -> bool {
    matches!(
        fcu.pool.view(ty),
        semantic_pool::TermData::Bound { .. } | semantic_pool::TermData::Rigid { .. }
    )
}

/// Returns `true` iff any error member of an `ErrorResult` / `DeferredErrorResult` scrutinee
/// may carry a borrowed view, pointer, closure, or opaque generic type parameter.
/// Discover canonical memory-view protocol trait declarations (`AsCell`, `MemoryView`, `AsRange`)
/// once per `verify_memory_effects` invocation so view-carrier classification uses general protocol
/// membership rather than hardcoded type names (Issue 0073).
fn collect_memory_view_protocol_traits(fcu: &fcu::Fcu) -> SmallVec<[DeclId; 4]> {
    let builtin_pkg = fcu
        .protocols
        .copy_trait
        .or(fcu.protocols.drop_trait)
        .or(fcu.protocols.once_trait)
        .and_then(|d| fcu.decls.meta(d).map(|m| m.pkg));
    let verification_pkg = fcu
        .protocols
        .as_cell_trait
        .or(fcu.protocols.empty_view)
        .or(fcu.protocols.union_view)
        .and_then(|d| fcu.decls.meta(d).map(|m| m.pkg));
    let mut traits: SmallVec<[DeclId; 4]> = SmallVec::new();
    if let Some(as_cell) = fcu.protocols.as_cell_trait {
        traits.push(as_cell);
    }
    let record = |traits: &mut SmallVec<[DeclId; 4]>, decl: DeclId| {
        let Some(meta) = fcu.decls.meta(decl) else {
            return;
        };
        if meta.kind != fcu::DeclKind::Trait {
            return;
        }
        if let Some(bpkg) = builtin_pkg
            && meta.pkg != bpkg
            && Some(meta.pkg) != verification_pkg
        {
            return;
        }
        let name = fcu.pool.sym_str(meta.name);
        if matches!(name, "AsCell" | "MemoryView" | "AsRange") && !traits.contains(&decl) {
            traits.push(decl);
        }
    };
    fcu.modules
        .for_each_all_exported_trait(&mut |decl| record(&mut traits, decl));
    if traits.is_empty() {
        for raw in 0..fcu.decls.decl_count() {
            record(&mut traits, DeclId(raw));
        }
    }
    traits
}

/// Discover the canonical `std.sync.Sync` marker trait declaration once per verification unit
/// (when `std` or a test `Sync` trait is loaded), avoiding any hardcoded DeclId assumptions.
fn find_std_sync_trait(fcu: &fcu::Fcu) -> Option<DeclId> {
    let std_pkg = fcu
        .protocols
        .default_allocator_decl
        .and_then(|d| fcu.decls.meta(d).map(|m| m.pkg));
    let is_sync_trait = |decl: DeclId| -> bool {
        let Some(meta) = fcu.decls.meta(decl) else {
            return false;
        };
        if meta.kind != fcu::DeclKind::Trait {
            return false;
        }
        if let Some(spkg) = std_pkg
            && meta.pkg != spkg
        {
            return false;
        }
        fcu.pool.sym_str(meta.name) == "Sync"
    };
    let mut found: Option<DeclId> = None;
    fcu.modules.for_each_all_exported_trait(&mut |decl| {
        if found.is_none() && is_sync_trait(decl) {
            found = Some(decl);
        }
    });
    if found.is_none() {
        for raw in 0..fcu.decls.decl_count() {
            let decl = DeclId(raw);
            if is_sync_trait(decl) {
                found = Some(decl);
                break;
            }
        }
    }
    found
}

/// Returns `true` iff `ty` is definitively `!Sync` (cannot be safely shared across concurrent
/// `async` handler subtasks without synchronization; Issue 0087).
///
/// Mirrors `library/std/sync/marker.fl`:
/// - Raw pointers (`*T`), `builtin.Continuation`, and `std` nominals that omit `impl Sync`
///   (such as `Rc<T>`, `MutexGuard<T>`, `RefCell<T>`, `Cell<T>`) are `!Sync`.
/// - User-defined nominals outside `std` (where compiler auto-derivation of `Sync` is not yet
///   landed) are checked structurally across their fields and variant payloads so valid plain
///   data structs like `struct Boxed { v: i32 }` remain `Sync` while wrappers holding `Rc` or `*T`
///   are rejected.
fn type_is_definitely_not_sync(
    fcu: &fcu::Fcu,
    sync_trait: Option<DeclId>,
    ty: TermId,
    depth: usize,
) -> bool {
    let Some(sync_tr) = sync_trait else {
        return false;
    };
    let mut visited = SmallVec::<[TermId; 16]>::new();
    type_is_definitely_not_sync_inner(fcu, sync_tr, ty, depth, &mut visited, None)
}

fn type_is_definitely_not_sync_inner(
    fcu: &fcu::Fcu,
    sync_trait: DeclId,
    ty: TermId,
    depth: usize,
    visited: &mut SmallVec<[TermId; 16]>,
    env_args: Option<&[TermId]>,
) -> bool {
    use semantic_pool::{Primitive, TermData};
    if depth > 12 || ty == TermId::ANY_TYPE || ty == TermId::VOID {
        return false;
    }
    if let TermData::Bound { index, .. } = fcu.pool.view(ty) {
        if let Some(resolved) = env_args.and_then(|a| a.get(index as usize).copied()) {
            return type_is_definitely_not_sync_inner(
                fcu,
                sync_trait,
                resolved,
                depth + 1,
                visited,
                None,
            );
        }
        return false;
    }
    if visited.contains(&ty) {
        return false;
    }
    visited.push(ty);
    let sync_pkg = fcu.decls.meta(sync_trait).map(|m| m.pkg);
    let res = match fcu.pool.view(ty) {
        TermData::Pointer(_) | TermData::Primitive(Primitive::Continuation) => true,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. }
        | TermData::Computation { result: inner, .. } => {
            type_is_definitely_not_sync_inner(fcu, sync_trait, inner, depth + 1, visited, env_args)
        }
        TermData::ErrorResult { errors, result } => {
            type_is_definitely_not_sync_inner(fcu, sync_trait, result, depth + 1, visited, env_args)
                || errors.iter().any(|&e| {
                    type_is_definitely_not_sync_inner(
                        fcu,
                        sync_trait,
                        e,
                        depth + 1,
                        visited,
                        env_args,
                    )
                })
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems.iter().any(|&e| {
            type_is_definitely_not_sync_inner(fcu, sync_trait, e, depth + 1, visited, env_args)
        }),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields.iter().any(|&(_, ft)| {
            type_is_definitely_not_sync_inner(fcu, sync_trait, ft, depth + 1, visited, env_args)
        }),
        TermData::Nominal { decl, args } => {
            if fcu.type_satisfies_trait_impl_with_env(sync_trait, ty, env_args.unwrap_or(&[])) {
                false
            } else if sync_pkg.is_some() && fcu.decls.meta(decl).map(|m| m.pkg) == sync_pkg {
                // Standard library nominals explicitly implement `Sync` in `std.sync.marker`
                // (or their own module); omitting `impl Sync` (e.g. `Rc<T>`, `MutexGuard<T>`)
                // marks them definitively `!Sync`.
                true
            } else {
                let resolved_args: SmallVec<[TermId; 8]> = args
                    .iter()
                    .map(|&a| match fcu.pool.view(a) {
                        TermData::Bound { index, .. } => env_args
                            .and_then(|e| e.get(index as usize).copied())
                            .unwrap_or(a),
                        _ => a,
                    })
                    .collect();
                let inner_env = if resolved_args.is_empty() {
                    None
                } else {
                    Some(resolved_args.as_slice())
                };
                let mut not_sync = resolved_args.iter().any(|&a| {
                    type_is_definitely_not_sync_inner(fcu, sync_trait, a, depth + 1, visited, None)
                });
                if !not_sync && let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                    if !hdr.fields.is_empty() {
                        let words = fcu.pool.extra_slice(hdr.fields);
                        for pair in words.chunks_exact(2) {
                            if type_is_definitely_not_sync_inner(
                                fcu,
                                sync_trait,
                                TermId(pair[1]),
                                depth + 1,
                                visited,
                                inner_env,
                            ) {
                                not_sync = true;
                                break;
                            }
                        }
                    }
                    if !not_sync && !hdr.variants.is_empty() {
                        let words = fcu.pool.extra_slice(hdr.variants);
                        let mut i = 1usize;
                        'variants: while i + 2 < words.len() {
                            let fcount = words[i + 2] as usize;
                            i += 3;
                            for _ in 0..fcount {
                                if i + 1 < words.len()
                                    && type_is_definitely_not_sync_inner(
                                        fcu,
                                        sync_trait,
                                        TermId(words[i + 1]),
                                        depth + 1,
                                        visited,
                                        inner_env,
                                    )
                                {
                                    not_sync = true;
                                    break 'variants;
                                }
                                i += 2;
                            }
                        }
                    }
                }
                not_sync
            }
        }
        _ => false,
    };
    visited.pop();
    res
}

/// Returns `true` iff `ty` is or structurally contains `builtin.Continuation` (Issue 0095).
fn type_may_contain_continuation(fcu: &fcu::Fcu, ty: TermId, depth: usize) -> bool {
    use semantic_pool::{Primitive, TermData};
    if depth > 12 || ty == TermId::ANY_TYPE || ty == TermId::VOID {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation) => true,
        TermData::Optional(inner)
        | TermData::Pointer(inner)
        | TermData::Lift(inner)
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. }
        | TermData::Computation { result: inner, .. } => {
            type_may_contain_continuation(fcu, inner, depth + 1)
        }
        TermData::ErrorResult { errors, result } => {
            type_may_contain_continuation(fcu, result, depth + 1)
                || errors
                    .iter()
                    .any(|&e| type_may_contain_continuation(fcu, e, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_may_contain_continuation(fcu, result, depth + 1)
                || type_may_contain_continuation(fcu, errors, depth + 1)
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .iter()
            .any(|&e| type_may_contain_continuation(fcu, e, depth + 1)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields
            .iter()
            .any(|&(_, ft)| type_may_contain_continuation(fcu, ft, depth + 1)),
        TermData::Nominal { args, .. } => args
            .iter()
            .any(|&a| type_may_contain_continuation(fcu, a, depth + 1)),
        _ => false,
    }
}

#[inline]
fn nominal_implements_memory_view_protocol(
    fcu: &fcu::Fcu,
    decl: DeclId,
    view_traits: &[DeclId],
) -> bool {
    let head = fcu::TypeHeadKey::nominal(decl);
    view_traits
        .iter()
        .any(|&tr| !fcu.impl_index.lookup_bucket(tr, head).is_empty())
}

fn error_result_errors_may_carry_dep(
    fcu: &fcu::Fcu,
    scrutinee_ty: TermId,
    view_traits: &[DeclId],
) -> bool {
    use semantic_pool::TermData;
    let mut visited = SmallVec::<[TermId; 16]>::new();
    match fcu.pool.view(scrutinee_ty) {
        TermData::ErrorResult { errors, .. } => errors.iter().any(|&e| {
            type_may_carry_view_inner(fcu, e, 0, &mut visited, view_traits, None)
                || type_may_contain_closure_inner(fcu, e, 0, &mut visited)
                || is_opaque_type_param(fcu, e)
        }),
        TermData::DeferredErrorResult { errors, .. } => {
            deferred_error_row_may_carry_view(fcu, errors, 0, &mut visited, view_traits)
                || deferred_error_row_may_contain_closure(fcu, errors, 0, &mut visited)
        }
        _ => true,
    }
}

/// Inspect a `DeferredErrorResult.errors` term: recurse through concrete comptime error-row lists
/// (`ValTuple`, `Tuple`, `ValListConcat`) and conservatively return `true` for open/unresolved
/// error rows (`Bound`, `Rigid`, `ComptimeCall`, `AssociatedType`, `Hole`, etc.).
fn deferred_error_row_may_carry_view(
    fcu: &fcu::Fcu,
    errors: TermId,
    depth: u32,
    visited: &mut SmallVec<[TermId; 16]>,
    view_traits: &[DeclId],
) -> bool {
    use semantic_pool::TermData;
    if depth > 16 {
        return true;
    }
    match fcu.pool.view(errors) {
        TermData::ValUnit => false,
        TermData::ValTuple(elems) | TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| type_may_carry_view_inner(fcu, e, depth + 1, visited, view_traits, None)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&p| deferred_error_row_may_carry_view(fcu, p, depth + 1, visited, view_traits)),
        TermData::Bound { .. }
        | TermData::Rigid { .. }
        | TermData::Hole { .. }
        | TermData::ComptimeCall { .. }
        | TermData::AssociatedType { .. }
        | TermData::AssociatedTypeCall { .. }
        | TermData::FieldType { .. }
        | TermData::VariantFieldType { .. } => true,
        _ => type_may_carry_view_inner(fcu, errors, depth + 1, visited, view_traits, None),
    }
}

fn is_inline_slot_reborrow(
    pt: &PerThread<'_>,
    ptr: TermId,
    result: TermId,
    view_traits: &[DeclId],
) -> bool {
    let semantic_pool::TermData::Pointer(slot) = pt.fcu.pool.view(ptr) else {
        return false;
    };
    let mut budget = 256;
    inline_slot_shape(pt, slot, ptr, 0, &mut budget) == Some(false)
        && !slot_may_alias_self_ptr(pt.fcu, slot, view_traits)
        && inline_slot_shape(pt, result, ptr, 0, &mut budget) == Some(true)
}

/// Returns `true` if `slot` itself is a view-protocol carrier or transitively references
/// `slot`, an untyped/polymorphic pointer (`*void`/`*dyn`/`*T`), or an opaque view/closure
/// inside any nominal type argument or field, which could allow a `&self` method returning
/// `*Slot` to point into an owned heap buffer or aliased storage rather than the inline slot.
/// Unrelated concrete element pointers (such as `Vec<*u32>` inside `RwLock<Rows>`, #0392)
/// cannot alias `*RwLock<Rows>` and return `false`.
fn slot_may_alias_self_ptr(fcu: &fcu::Fcu, slot: TermId, view_traits: &[DeclId]) -> bool {
    fn may_alias_target(
        fcu: &fcu::Fcu,
        ty: TermId,
        target: TermId,
        depth: u32,
        visited: &mut SmallVec<[TermId; 16]>,
    ) -> bool {
        if depth > 16 {
            return true;
        }
        if ty == target {
            return true;
        }
        if visited.contains(&ty) {
            return false;
        }
        visited.push(ty);
        match fcu.pool.view(ty) {
            semantic_pool::TermData::Pointer(inner) => {
                inner == target
                    || inner == TermId::VOID
                    || matches!(
                        fcu.pool.view(inner),
                        semantic_pool::TermData::TraitObject { .. }
                            | semantic_pool::TermData::Rigid { .. }
                            | semantic_pool::TermData::Bound { .. }
                    )
                    || may_alias_target(fcu, inner, target, depth + 1, visited)
            }
            semantic_pool::TermData::TraitObject { .. }
            | semantic_pool::TermData::Closure { .. }
            | semantic_pool::TermData::ContextualClosure { .. }
            | semantic_pool::TermData::Primitive(
                semantic_pool::Primitive::MemoryView
                | semantic_pool::Primitive::Object
                | semantic_pool::Primitive::Continuation,
            ) => true,
            semantic_pool::TermData::Optional(inner)
            | semantic_pool::TermData::Lift(inner)
            | semantic_pool::TermData::Computation { result: inner, .. }
            | semantic_pool::TermData::TypeCore { body: inner, .. }
            | semantic_pool::TermData::RefinedTrait { base: inner, .. }
            | semantic_pool::TermData::RefinedCallback { base: inner, .. } => {
                may_alias_target(fcu, inner, target, depth + 1, visited)
            }
            semantic_pool::TermData::Tuple(elems) => elems
                .iter()
                .any(|&e| may_alias_target(fcu, e, target, depth + 1, visited)),
            semantic_pool::TermData::Record(fields) => fields
                .iter()
                .any(|&(_, fty)| may_alias_target(fcu, fty, target, depth + 1, visited)),
            semantic_pool::TermData::Nominal { decl, args } => {
                if args
                    .iter()
                    .any(|&a| may_alias_target(fcu, a, target, depth + 1, visited))
                {
                    return true;
                }
                let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
                    return false;
                };
                if !hdr.fields.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    for pair in words.chunks_exact(2) {
                        let fty = TermId(pair[1]);
                        if may_alias_target(fcu, fty, target, depth + 1, visited) {
                            return true;
                        }
                    }
                }
                false
            }
            _ => false,
        }
    }

    let mut visited = SmallVec::<[TermId; 16]>::new();
    match fcu.pool.view(slot) {
        semantic_pool::TermData::Nominal { decl, args } => {
            if fcu.protocols.async_handle_type == Some(decl)
                || nominal_implements_memory_view_protocol(fcu, decl, view_traits)
            {
                return true;
            }
            if args
                .iter()
                .any(|&a| may_alias_target(fcu, a, slot, 0, &mut visited))
            {
                return true;
            }
            let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
                return true;
            };
            if !hdr.fields.is_empty() {
                let words = fcu.pool.extra_slice(hdr.fields);
                for pair in words.chunks_exact(2) {
                    let fty = TermId(pair[1]);
                    if may_alias_target(fcu, fty, slot, 0, &mut visited) {
                        return true;
                    }
                }
            }
            false
        }
        semantic_pool::TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| may_alias_target(fcu, e, slot, 0, &mut visited)),
        semantic_pool::TermData::Record(fields) => fields
            .iter()
            .any(|&(_, fty)| may_alias_target(fcu, fty, slot, 0, &mut visited)),
        _ => false,
    }
}

/// Some(false) means plain inline data, Some(true) also includes at least
/// one exact slot pointer. Unknown shapes and other borrows fail the proof.
fn inline_slot_shape(
    pt: &PerThread<'_>,
    ty: TermId,
    pointer: TermId,
    depth: usize,
    budget: &mut usize,
) -> Option<bool> {
    use semantic_pool::TermData;
    if depth >= 16 || *budget == 0 {
        return None;
    }
    *budget -= 1;
    let fcu = pt.fcu;
    let mut direct = |field| inline_slot_shape(pt, field, pointer, depth + 1, budget);
    match fcu.pool.view(ty) {
        TermData::Pointer(_) => (ty == pointer).then_some(true),
        TermData::Primitive(p) => (p.fixed_integer_layout().is_some()
            || matches!(
                p,
                semantic_pool::Primitive::Bool
                    | semantic_pool::Primitive::Char
                    | semantic_pool::Primitive::F16
                    | semantic_pool::Primitive::Bf16
                    | semantic_pool::Primitive::F32
                    | semantic_pool::Primitive::F64
                    | semantic_pool::Primitive::Usize
                    | semantic_pool::Primitive::Isize
            ))
        .then_some(false),
        TermData::Tuple(ts) => ts.iter().try_fold(false, |any, &t| Some(direct(t)? || any)),
        TermData::Record(fields) => fields
            .iter()
            .try_fold(false, |any, &(_, t)| Some(direct(t)? || any)),
        TermData::Optional(inner) => direct(inner),
        TermData::Nominal { decl, args } => {
            let header = fcu.decls.nominals.get(decl.0)?;
            if !matches!(
                header.kind,
                fcu::DeclKind::Struct | fcu::DeclKind::SyntheticStruct
            ) {
                return None;
            }
            let words = fcu.pool.extra_slice(header.fields);
            if words.is_empty() {
                return None;
            }
            words.chunks_exact(2).try_fold(false, |any, field| {
                let raw = TermId(field[1]);
                let ty = if args.is_empty() {
                    raw
                } else {
                    semantic_pool::subst_term(&fcu.pool, pt.tid, raw, 0, &args)
                };
                Some(direct(ty)? || any)
            })
        }
        _ => None,
    }
}

/// Returns `true` iff a value of type `ty` can carry a memory view (pointer, `str`, `MemoryView`,
/// concrete or polymorphic view-capturing closure, trait object, `AsCell`/`MemoryView`-implementing
/// nominal type, unconstrained generic type parameter `T`/`R`, or aggregate/error-result containing
/// one). Plain scalar primitives (`bool`, `char`, `i8..i128`, `u8..u128`, `isize`, `usize`,
/// `f16..f64`, `BitVec`, `Symbol`, `void`, `Never`, `Type`) NEVER carry memory views.
fn type_may_carry_view(fcu: &fcu::Fcu, ty: TermId, view_traits: &[DeclId]) -> bool {
    let mut visited = SmallVec::<[TermId; 16]>::new();
    type_may_carry_view_inner(fcu, ty, 0, &mut visited, view_traits, None)
}

fn type_may_carry_view_inner(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: u32,
    visited: &mut SmallVec<[TermId; 16]>,
    view_traits: &[DeclId],
    env_args: Option<&[TermId]>,
) -> bool {
    use semantic_pool::{Primitive, Sort, TermData};
    if depth > 16 {
        return true;
    }
    if env_args.is_none() {
        if visited.contains(&ty) {
            return false;
        }
        visited.push(ty);
    }
    let res = match fcu.pool.view(ty) {
        TermData::Primitive(
            Primitive::Bool
            | Primitive::Char
            | Primitive::Symbol
            | Primitive::Integer
            | Primitive::Float
            | Primitive::Unit
            | Primitive::Void
            | Primitive::Never
            | Primitive::Type
            | Primitive::MemoryEffect
            | Primitive::I8
            | Primitive::I16
            | Primitive::I32
            | Primitive::I64
            | Primitive::I128
            | Primitive::U8
            | Primitive::U16
            | Primitive::U32
            | Primitive::U64
            | Primitive::U128
            | Primitive::SizedInt { .. }
            | Primitive::Isize
            | Primitive::Usize
            | Primitive::F16
            | Primitive::Bf16
            | Primitive::F32
            | Primitive::F64
            | Primitive::BitVec(_),
        )
        | TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. } => false,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => {
            type_may_carry_view_inner(fcu, inner, depth + 1, visited, view_traits, env_args)
        }
        TermData::ErrorResult { errors, result } => {
            type_may_carry_view_inner(fcu, result, depth + 1, visited, view_traits, env_args)
                || errors.iter().any(|&e| {
                    type_may_carry_view_inner(fcu, e, depth + 1, visited, view_traits, env_args)
                })
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_may_carry_view_inner(fcu, result, depth + 1, visited, view_traits, env_args)
                || deferred_error_row_may_carry_view(fcu, errors, depth + 1, visited, view_traits)
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .iter()
            .any(|&e| type_may_carry_view_inner(fcu, e, depth + 1, visited, view_traits, env_args)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&p| type_may_carry_view_inner(fcu, p, depth + 1, visited, view_traits, env_args)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields.iter().any(|&(_, fty)| {
            type_may_carry_view_inner(fcu, fty, depth + 1, visited, view_traits, env_args)
        }),
        TermData::Pointer(_)
        | TermData::Primitive(
            Primitive::Str | Primitive::MemoryView | Primitive::Object | Primitive::Continuation,
        )
        | TermData::TraitObject { .. } => true,
        // Concrete closures carry a view iff any captured environment type can carry a view.
        // Polymorphic closure context variables (`%c fn() -> R`) may capture views/pointers
        // at instantiation (Issue 0103).
        TermData::Closure { environment, .. } => environment
            .iter()
            .any(|&e| type_may_carry_view_inner(fcu, e, depth + 1, visited, view_traits, env_args)),
        TermData::ContextualClosure { signature, context } => {
            if matches!(fcu.pool.view(signature), TermData::TraitObject { .. }) {
                true
            } else {
                match fcu.pool.view(context) {
                    TermData::ClosureContextValue(elems)
                    | TermData::Tuple(elems)
                    | TermData::ValTuple(elems) => elems.iter().any(|&e| {
                        type_may_carry_view_inner(fcu, e, depth + 1, visited, view_traits, env_args)
                    }),
                    TermData::Record(fields) | TermData::ValRecord(fields) => {
                        fields.iter().any(|&(_, fty)| {
                            type_may_carry_view_inner(
                                fcu,
                                fty,
                                depth + 1,
                                visited,
                                view_traits,
                                env_args,
                            )
                        })
                    }
                    TermData::Rigid { .. } | TermData::Bound { .. } => true,
                    _ => false,
                }
            }
        }
        TermData::Nominal { decl, args } => {
            if fcu.protocols.async_handle_type == Some(decl)
                || nominal_implements_memory_view_protocol(fcu, decl, view_traits)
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
                let mut carries = false;
                if !hdr.fields.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    // Encoded as flat `[(name_sym, ty_term)*]` pairs (see `encode_synth_fields`).
                    for pair in words.chunks_exact(2) {
                        let fty = TermId(pair[1]);
                        if type_may_carry_view_inner(
                            fcu,
                            fty,
                            depth + 1,
                            visited,
                            view_traits,
                            field_env,
                        ) {
                            carries = true;
                            break;
                        }
                    }
                }
                if !carries && !hdr.variants.is_empty() {
                    // Enum with variants: `[variant_count, (name_sym, shape, field_count, (fname, fty)*)*]`.
                    let words = fcu.pool.extra_slice(hdr.variants);
                    let mut i = 1usize;
                    'variants: while i + 2 < words.len() {
                        let fcount = words[i + 2] as usize;
                        i += 3;
                        for _ in 0..fcount {
                            if i + 1 < words.len() {
                                let fty = TermId(words[i + 1]);
                                if type_may_carry_view_inner(
                                    fcu,
                                    fty,
                                    depth + 1,
                                    visited,
                                    view_traits,
                                    field_env,
                                ) {
                                    carries = true;
                                    break 'variants;
                                }
                            }
                            i += 2;
                        }
                    }
                }
                // An unused type argument is not stored in an ordinary
                // aggregate. Owners with custom destruction may keep their
                // elements indirectly in raw storage.
                carries
                    || (fcu.protocols.drop_trait.is_some_and(|drop_trait| {
                        fcu.type_satisfies_trait_impl_with_env(
                            drop_trait,
                            ty,
                            env_args.unwrap_or(&[]),
                        )
                    }) && resolved_args.iter().any(|&a| {
                        type_may_carry_view_inner(fcu, a, depth + 1, visited, view_traits, None)
                    }))
            } else {
                // Conservatively true if nominal header isn't loaded yet.
                true
            }
        }
        // Normal-form type constructors (`Tuple<A, B>`, `Array<T, N>`, etc.): carry a view iff
        // the head implements a memory-view protocol or any type argument can carry a view.
        TermData::NormalForm { head, args, .. } => {
            nominal_implements_memory_view_protocol(fcu, head, view_traits)
                || args.iter().any(|&a| {
                    type_may_carry_view_inner(fcu, a, depth + 1, visited, view_traits, env_args)
                })
        }
        // Issue 0103: unconstrained generic type parameters (`R`, `T` with `Sort::Type`) may be
        // instantiated with `*T`, `str`, `Slice<T>`, `ArcRef<T>`, etc. Comptime value arguments
        // (`4` in `Array<u8, 4>`, `N: usize`) and runtime env values (`.allocator`) are NOT
        // generic view-carrying types.
        TermData::Rigid { sort, .. } => sort == Sort::Type,
        TermData::Bound { index, sort, .. } => {
            if sort != Sort::Type {
                false
            } else if let Some(ea) = env_args
                && let Some(&resolved) = ea.get(index as usize)
            {
                type_may_carry_view_inner(fcu, resolved, depth + 1, visited, view_traits, None)
            } else {
                true
            }
        }
        TermData::RuntimeGlobal(_)
        | TermData::DomainMarker(_)
        | TermData::ValUnit
        | TermData::ValBool(_)
        | TermData::ValChar(_)
        | TermData::ValFloat16(_)
        | TermData::ValBFloat16(_)
        | TermData::ValFloat32(_)
        | TermData::ValFloat64(_)
        | TermData::ValInt(_)
        | TermData::ValDecimal(_)
        | TermData::ValBitVec(_)
        | TermData::ValString(_)
        | TermData::ValSymbol(_) => false,
        _ => true,
    };
    if env_args.is_none() {
        visited.pop();
    }
    res
}

/// Returns `true` iff compound type `haystack` strictly contains `needle` (`Bound`/`Rigid`)
/// as a proper structural or generic sub-term (finite-type occurs check: e.g. `BTreeMap<K, V>`
/// strictly contains `K` and `V`, so `K` can never equal `BTreeMap<K, V>`).
fn term_strictly_contains(fcu: &fcu::Fcu, haystack: TermId, needle: TermId, depth: usize) -> bool {
    use semantic_pool::TermData;
    if depth > 6 {
        return false;
    }
    let contains =
        |t: TermId| -> bool { t == needle || term_strictly_contains(fcu, t, needle, depth + 1) };
    match fcu.pool.view(haystack) {
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Pointer(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. } => contains(inner),
        TermData::ErrorResult { errors, result } => {
            contains(result) || errors.iter().any(|&e| contains(e))
        }
        TermData::DeferredErrorResult { errors, result } => contains(result) || contains(errors),
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems.iter().any(|&e| contains(e)),
        TermData::ValListConcat { parts, .. } => parts.iter().any(|&p| contains(p)),
        TermData::Record(fields) | TermData::ValRecord(fields) => {
            fields.iter().any(|&(_, fty)| contains(fty))
        }
        TermData::NormalForm { args, .. } => args.iter().any(|&a| contains(a)),
        TermData::Nominal { args, .. } => args.iter().any(|&a| contains(a)),
        _ => false,
    }
}

/// Returns `true` iff two pointee types `a` and `b` may directly alias each other
/// (identical type, either is opaque/raw `Any`/`void`/type-param, `u8` when
/// `allow_raw_byte_wildcard` is true at top-level `*u8`, or same nominal with
/// compatible/opaque generic arguments).
fn types_directly_may_alias(
    fcu: &fcu::Fcu,
    a: TermId,
    b: TermId,
    allow_raw_byte_wildcard: bool,
) -> bool {
    use semantic_pool::{Primitive, TermData};
    if a == b {
        return true;
    }
    let is_type_var = |t: TermId| {
        matches!(
            fcu.pool.view(t),
            TermData::Bound { .. } | TermData::Rigid { .. }
        )
    };
    if is_type_var(a) && term_strictly_contains(fcu, b, a, 0) {
        return false;
    }
    if is_type_var(b) && term_strictly_contains(fcu, a, b, 0) {
        return false;
    }
    let is_opaque_or_raw = |t: TermId| {
        t == TermId::ANY_TYPE
            || t == TermId::VOID
            || matches!(
                fcu.pool.view(t),
                TermData::Bound { .. }
                    | TermData::Rigid { .. }
                    | TermData::Primitive(Primitive::Void)
            )
            || (allow_raw_byte_wildcard
                && matches!(fcu.pool.view(t), TermData::Primitive(Primitive::U8)))
    };
    if is_opaque_or_raw(a) || is_opaque_or_raw(b) {
        return true;
    }
    match (fcu.pool.view(a), fcu.pool.view(b)) {
        (
            TermData::Nominal {
                decl: d1, args: a1, ..
            },
            TermData::Nominal {
                decl: d2, args: a2, ..
            },
        ) if d1 == d2 => {
            a1.len() == a2.len()
                && a1
                    .iter()
                    .zip(a2.iter())
                    .all(|(&x, &y)| types_directly_may_alias(fcu, x, y, false))
        }
        _ => false,
    }
}

/// Returns `true` iff `container` structurally contains a by-value subobject (struct field,
/// enum variant payload, tuple element, `Optional`/`ErrorResult` payload, or `Array` element)
/// that may alias `target`. Does NOT traverse through `Pointer` indirections.
fn type_contains_aliasing_subobject(
    fcu: &fcu::Fcu,
    container: TermId,
    target: TermId,
    depth: usize,
) -> bool {
    use semantic_pool::TermData;
    if types_directly_may_alias(fcu, container, target, depth == 0) {
        return true;
    }
    if depth >= 8 {
        return false;
    }
    match fcu.pool.view(container) {
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. } => {
            type_contains_aliasing_subobject(fcu, inner, target, depth + 1)
        }
        TermData::ErrorResult { errors, result } => {
            type_contains_aliasing_subobject(fcu, result, target, depth + 1)
                || errors
                    .iter()
                    .any(|&e| type_contains_aliasing_subobject(fcu, e, target, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_contains_aliasing_subobject(fcu, result, target, depth + 1)
                || type_contains_aliasing_subobject(fcu, errors, target, depth + 1)
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .iter()
            .any(|&e| type_contains_aliasing_subobject(fcu, e, target, depth + 1)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&p| type_contains_aliasing_subobject(fcu, p, target, depth + 1)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields
            .iter()
            .any(|&(_, fty)| type_contains_aliasing_subobject(fcu, fty, target, depth + 1)),
        TermData::NormalForm { args, .. } => args
            .iter()
            .any(|&a| type_contains_aliasing_subobject(fcu, a, target, depth + 1)),
        TermData::Nominal { decl, args } => {
            let subst_field = |fty: TermId| -> TermId {
                match fcu.pool.view(fty) {
                    TermData::Bound { index, .. } => {
                        args.get(index as usize).copied().unwrap_or(fty)
                    }
                    _ => fty,
                }
            };
            let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
                return false;
            };
            // Note: do NOT blindly scan all generic `args` here because containers like
            // `Vec<u8, A>` carry a phantom allocator type parameter `A` (`Bound`) that is
            // not a by-value subobject of `Vec`. Instead, inspect concrete `hdr.fields` and
            // `hdr.variants` with `Bound` substitution, and for pointer-backed containers
            // check `Pointer(elem)` fields in `pointer_kill_buffer_invalidates_target_slot`.
            if hdr.fields.is_empty() && hdr.variants.is_empty() {
                // Builtin/opaque aggregate nominal without HIR fields (e.g. `Array<Vec<i32>, 2>`):
                // inspect generic element arguments.
                return args
                    .iter()
                    .any(|&a| type_contains_aliasing_subobject(fcu, a, target, depth + 1));
            }
            if !hdr.fields.is_empty() {
                let words = fcu.pool.extra_slice(hdr.fields);
                for pair in words.chunks_exact(2) {
                    let fty = subst_field(TermId(pair[1]));
                    if type_contains_aliasing_subobject(fcu, fty, target, depth + 1) {
                        return true;
                    }
                }
            }
            if !hdr.variants.is_empty() {
                let words = fcu.pool.extra_slice(hdr.variants);
                let mut i = 1usize;
                while i + 2 < words.len() {
                    let fcount = words[i + 2] as usize;
                    i += 3;
                    for _ in 0..fcount {
                        if i + 1 < words.len() {
                            let fty = subst_field(TermId(words[i + 1]));
                            if type_contains_aliasing_subobject(fcu, fty, target, depth + 1) {
                                return true;
                            }
                        }
                        i += 2;
                    }
                }
            }
            false
        }
        _ => false,
    }
}

/// Returns `true` iff two pointer parameter types `p_ty` and `q_ty` may alias each other
/// in safe Flurry code (same pointee type, opaque/raw byte pointer, or structural subfield
/// containment such as `*Wrap` and `*Vec<i32>` where `struct Wrap { v: Vec<i32> }`).
fn pointer_params_may_alias(fcu: &fcu::Fcu, p_ty: TermId, q_ty: TermId) -> bool {
    use semantic_pool::TermData;
    let (p_inner, q_inner) = match (fcu.pool.view(p_ty), fcu.pool.view(q_ty)) {
        (TermData::Pointer(a), TermData::Pointer(b)) => (a, b),
        _ => return false,
    };
    type_contains_aliasing_subobject(fcu, p_inner, q_inner, 0)
        || type_contains_aliasing_subobject(fcu, q_inner, p_inner, 0)
        || pointer_kill_buffer_invalidates_target_slot(fcu, p_ty, q_ty)
        || pointer_kill_buffer_invalidates_target_slot(fcu, q_ty, p_ty)
}

/// Returns `true` iff `kill(p.buffer())` on pointer param `p_ty` can destroy the backing storage
/// pointed to by pointer param `q_ty` itself (e.g., `p: *Vec<u64>` and `q: *u64`,
/// `p: *Holder` holding `buf: Vec<u64>` and `q: *u64`, `p: *Vec<u8>` and `q: *u8`, or
/// generic `p: *Vec<T>` and `q: *T`), requiring a whole-slot `generation` bump on `q`.
fn pointer_kill_buffer_invalidates_target_slot(fcu: &fcu::Fcu, p_ty: TermId, q_ty: TermId) -> bool {
    use semantic_pool::TermData;
    let (p_inner, q_inner) = match (fcu.pool.view(p_ty), fcu.pool.view(q_ty)) {
        (TermData::Pointer(a), TermData::Pointer(b)) => (a, b),
        _ => return false,
    };
    if p_inner == q_inner {
        return false;
    }
    container_owns_buffer_of_elem(fcu, p_inner, q_inner, &[], 0)
}

/// Resolve a `TermId` against a local `Bound` substitution environment (read-only, zero interning).
#[inline]
fn resolve_bound_in_env(fcu: &fcu::Fcu, t: TermId, env: &[TermId]) -> TermId {
    match fcu.pool.view(t) {
        semantic_pool::TermData::Bound { index, .. } => {
            env.get(index as usize).copied().unwrap_or(t)
        }
        _ => t,
    }
}

/// Extract generic parameter indices of nominal `decl` that are constrained as an `Allocator`
/// (phantom allocator params like `A` in `Vec<T, A, alloc>` are not element payload types).
fn nominal_allocator_param_indices(fcu: &fcu::Fcu, decl: DeclId) -> SmallVec<[u32; 2]> {
    let mut out = SmallVec::new();
    let Some(sig) = fcu.decls.sigs.get(decl.0) else {
        return out;
    };
    if sig.capabilities.is_empty() {
        return out;
    }
    let words = fcu.pool.extra_slice(sig.capabilities);
    let mut i = 0usize;
    while i < words.len() {
        match words[i] {
            1 => i += 2,
            2 | 6 if i + 3 < words.len() => {
                let subj = TermId(words[i + 1]);
                let trait_id = DeclId(words[i + 2]);
                let arg_len = words[i + 3] as usize;
                if words[i] == 2
                    && fcu
                        .decls
                        .meta(trait_id)
                        .is_some_and(|m| fcu.pool.sym_str(m.name) == "Allocator")
                    && let semantic_pool::TermData::Bound { index, .. } = fcu.pool.view(subj)
                {
                    out.push(index);
                }
                i += 4 + arg_len;
            }
            3..=5 | 7 => i += 3,
            _ => break,
        }
    }
    out
}

/// Returns `true` iff `container` (with active `Bound` substitution `env`) is or transitively
/// contains by value a heap-owning container whose element type can alias `target`.
fn container_owns_buffer_of_elem(
    fcu: &fcu::Fcu,
    container: TermId,
    target: TermId,
    env: &[TermId],
    depth: usize,
) -> bool {
    use semantic_pool::TermData;
    if depth > 8 {
        return false;
    }
    let resolved = resolve_bound_in_env(fcu, container, env);
    match fcu.pool.view(resolved) {
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. } => {
            container_owns_buffer_of_elem(fcu, inner, target, env, depth + 1)
        }
        TermData::ErrorResult { errors, result } => {
            container_owns_buffer_of_elem(fcu, result, target, env, depth + 1)
                || errors
                    .iter()
                    .any(|&e| container_owns_buffer_of_elem(fcu, e, target, env, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            container_owns_buffer_of_elem(fcu, result, target, env, depth + 1)
                || container_owns_buffer_of_elem(fcu, errors, target, env, depth + 1)
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .iter()
            .any(|&e| container_owns_buffer_of_elem(fcu, e, target, env, depth + 1)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&p| container_owns_buffer_of_elem(fcu, p, target, env, depth + 1)),
        TermData::NormalForm { args, .. } => args
            .iter()
            .any(|&a| container_owns_buffer_of_elem(fcu, a, target, env, depth + 1)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields
            .iter()
            .any(|&(_, fty)| container_owns_buffer_of_elem(fcu, fty, target, env, depth + 1)),
        TermData::Nominal { decl, args } => {
            let resolved_args: SmallVec<[TermId; 8]> = args
                .iter()
                .map(|&a| resolve_bound_in_env(fcu, a, env))
                .collect();
            // 1. Inspect non-allocator, non-runtime-dependent generic type args (e.g. `T` in
            //    `Vec<T, A, alloc>`, `Box<T, A, alloc>`, `HashMap<K, V, ...>`).
            let alloc_indices = nominal_allocator_param_indices(fcu, decl);
            for (idx, &a) in resolved_args.iter().enumerate() {
                if alloc_indices.contains(&(idx as u32)) {
                    continue;
                }
                if matches!(
                    fcu.pool.view(a),
                    TermData::Pointer(_)
                        | TermData::RuntimeGlobal(_)
                        | TermData::Hole { .. }
                        | TermData::Lift(_)
                ) {
                    continue;
                }
                let matches_elem = if matches!(
                    fcu.pool.view(a),
                    TermData::Bound { .. } | TermData::Rigid { .. }
                ) || matches!(
                    fcu.pool.view(target),
                    TermData::Bound { .. } | TermData::Rigid { .. }
                ) {
                    a == target
                } else {
                    a == target || type_contains_aliasing_subobject(fcu, a, target, 1)
                };
                if matches_elem {
                    return true;
                }
            }
            // 2. Recurse transitively into by-value struct fields & enum variant payloads
            //    (e.g. `Holder { buf: Vec<u64> }`, `String { bytes: Vec<u8> }`).
            let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
                return false;
            };
            if !hdr.fields.is_empty() {
                let words = fcu.pool.extra_slice(hdr.fields);
                for pair in words.chunks_exact(2) {
                    let fty = TermId(pair[1]);
                    if container_owns_buffer_of_elem(fcu, fty, target, &resolved_args, depth + 1) {
                        return true;
                    }
                }
            }
            if !hdr.variants.is_empty() {
                let words = fcu.pool.extra_slice(hdr.variants);
                let mut i = 1usize;
                while i + 2 < words.len() {
                    let fcount = words[i + 2] as usize;
                    i += 3;
                    for _ in 0..fcount {
                        if i + 1 < words.len() {
                            let fty = TermId(words[i + 1]);
                            if container_owns_buffer_of_elem(
                                fcu,
                                fty,
                                target,
                                &resolved_args,
                                depth + 1,
                            ) {
                                return true;
                            }
                        }
                        i += 2;
                    }
                }
            }
            false
        }
        _ => false,
    }
}

/// Returns `true` iff an argument of type `ty` passed to an unannotated impure indirect call
/// may grant mutable write/kill access to its backing resource (pointer, trait object,
/// opaque type parameter, or aggregate containing a pointer — excludes read-only `str`/scalars).
fn type_may_mutate_via_arg(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: usize,
    view_traits: &[DeclId],
) -> bool {
    let mut visited = SmallVec::<[TermId; 16]>::new();
    type_may_mutate_via_arg_inner(fcu, ty, depth, &mut visited, view_traits)
}

fn type_may_mutate_via_arg_inner(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: usize,
    visited: &mut SmallVec<[TermId; 16]>,
    view_traits: &[DeclId],
) -> bool {
    use semantic_pool::TermData;
    if depth > 12 {
        return true;
    }
    if ty == TermId::ANY_TYPE {
        return true;
    }
    if visited.contains(&ty) {
        return false;
    }
    visited.push(ty);
    let res = match fcu.pool.view(ty) {
        TermData::Pointer(_) | TermData::TraitObject { .. } => true,
        // Owned by-value opaque generic parameters (`self: Self`, `self: Array<T, N>`, `elem: T`)
        // are not themselves mutable pointer handles that an opaque closure can alias/reallocate
        // (`Array.map`, `Iterator.foreach`/`fold`); pointer parameters (`*T`, `*Self`), trait
        // objects, and concrete memory views still return `true` above/below.
        TermData::Bound { .. } | TermData::Rigid { .. } => false,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => {
            type_may_mutate_via_arg_inner(fcu, inner, depth + 1, visited, view_traits)
        }
        TermData::ErrorResult { errors, result } => {
            type_may_mutate_via_arg_inner(fcu, result, depth + 1, visited, view_traits)
                || errors.iter().any(|&e| {
                    type_may_mutate_via_arg_inner(fcu, e, depth + 1, visited, view_traits)
                })
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_may_mutate_via_arg_inner(fcu, result, depth + 1, visited, view_traits)
                || match fcu.pool.view(errors) {
                    TermData::ValUnit => false,
                    TermData::ValTuple(elems) | TermData::Tuple(elems) => elems.iter().any(|&e| {
                        type_may_mutate_via_arg_inner(fcu, e, depth + 1, visited, view_traits)
                    }),
                    TermData::ValListConcat { parts, .. } => parts.iter().any(|&p| {
                        type_may_mutate_via_arg_inner(fcu, p, depth + 1, visited, view_traits)
                    }),
                    TermData::Bound { .. }
                    | TermData::Rigid { .. }
                    | TermData::Hole { .. }
                    | TermData::ComptimeCall { .. }
                    | TermData::AssociatedType { .. }
                    | TermData::AssociatedTypeCall { .. } => true,
                    _ => {
                        type_may_mutate_via_arg_inner(fcu, errors, depth + 1, visited, view_traits)
                    }
                }
        }
        TermData::Tuple(elems)
        | TermData::ValTuple(elems)
        | TermData::ClosureContextValue(elems) => elems
            .iter()
            .any(|&e| type_may_mutate_via_arg_inner(fcu, e, depth + 1, visited, view_traits)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&p| type_may_mutate_via_arg_inner(fcu, p, depth + 1, visited, view_traits)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields.iter().any(|&(_, fty)| {
            type_may_mutate_via_arg_inner(fcu, fty, depth + 1, visited, view_traits)
        }),
        TermData::Closure { environment, .. } => environment
            .iter()
            .any(|&e| type_may_mutate_via_arg_inner(fcu, e, depth + 1, visited, view_traits)),
        TermData::ContextualClosure { signature, context } => {
            matches!(fcu.pool.view(signature), TermData::TraitObject { .. })
                || type_may_mutate_via_arg_inner(fcu, context, depth + 1, visited, view_traits)
        }
        TermData::NormalForm { head, args, .. } => {
            nominal_implements_memory_view_protocol(fcu, head, view_traits)
                || args.iter().any(|&a| {
                    type_may_mutate_via_arg_inner(fcu, a, depth + 1, visited, view_traits)
                })
        }
        TermData::Nominal { decl, args } => {
            let mut mutates = nominal_implements_memory_view_protocol(fcu, decl, view_traits)
                || args.iter().any(|&a| {
                    type_may_mutate_via_arg_inner(fcu, a, depth + 1, visited, view_traits)
                });
            if !mutates && let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                if !hdr.fields.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    for pair in words.chunks_exact(2) {
                        let fty = TermId(pair[1]);
                        if !matches!(fcu.pool.view(fty), TermData::Bound { .. })
                            && type_may_mutate_via_arg_inner(
                                fcu,
                                fty,
                                depth + 1,
                                visited,
                                view_traits,
                            )
                        {
                            mutates = true;
                            break;
                        }
                    }
                }
                if !mutates && !hdr.variants.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.variants);
                    let mut i = 1usize;
                    'variants: while i + 2 < words.len() {
                        let fcount = words[i + 2] as usize;
                        i += 3;
                        for _ in 0..fcount {
                            if i + 1 < words.len() {
                                let fty = TermId(words[i + 1]);
                                if !matches!(fcu.pool.view(fty), TermData::Bound { .. })
                                    && type_may_mutate_via_arg_inner(
                                        fcu,
                                        fty,
                                        depth + 1,
                                        visited,
                                        view_traits,
                                    )
                                {
                                    mutates = true;
                                    break 'variants;
                                }
                            }
                            i += 2;
                        }
                    }
                }
            }
            mutates
        }
        _ => false,
    };
    visited.pop();
    res
}

/// Returns `true` iff a callable type `ty` may carry an opaque captured closure environment
/// (as opposed to a stateless `fn(...)` function pointer).
fn callable_may_have_closure_env(fcu: &fcu::Fcu, ty: TermId) -> bool {
    use semantic_pool::TermData;
    if ty == TermId::ANY_TYPE {
        return true;
    }
    match fcu.pool.view(ty) {
        TermData::Closure { .. }
        | TermData::ContextualClosure { .. }
        | TermData::TraitObject { .. }
        | TermData::Bound { .. }
        | TermData::Rigid { .. } => true,
        TermData::Lift(inner) | TermData::RefinedCallback { base: inner, .. } => {
            callable_may_have_closure_env(fcu, inner)
        }
        _ => false,
    }
}

// Only follow stored fields here. A view of a dropping element (e.g.
// Slice<Box<T>>) does not own the element merely by naming its type.
fn has_owned_storage(fcu: &fcu::Fcu, ty: TermId, depth: usize) -> bool {
    use semantic_pool::TermData;
    if depth > 12 {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Nominal { decl, .. } => {
            fcu.protocols.drop_trait.is_some_and(|tr| {
                !fcu.impl_index
                    .lookup_bucket(tr, fcu::TypeHeadKey::nominal(decl))
                    .is_empty()
            }) || fcu.decls.nominals.get(decl.0).is_some_and(|hdr| {
                !hdr.fields.is_empty()
                    && fcu
                        .pool
                        .extra_slice(hdr.fields)
                        .chunks_exact(2)
                        .any(|pair| has_owned_storage(fcu, TermId(pair[1]), depth + 1))
            })
        }
        TermData::Optional(t) | TermData::TypeCore { body: t, .. } => {
            has_owned_storage(fcu, t, depth + 1)
        }
        TermData::Tuple(ts) => ts.iter().any(|&t| has_owned_storage(fcu, t, depth + 1)),
        _ => false,
    }
}

/// Returns `true` iff overwriting a local/place of type `ty` may drop an owned resource
/// (such as `String`, `Vec<T>`, `Box<T>`, a `dyn Trait` object, an unconstrained generic `T`,
/// or an aggregate containing one).
fn type_may_own_drop_resource(fcu: &fcu::Fcu, ty: TermId, depth: usize) -> bool {
    let mut visited = SmallVec::<[TermId; 16]>::new();
    type_may_own_drop_resource_inner(fcu, ty, depth, &mut visited, None)
}

fn type_may_own_drop_resource_inner(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: usize,
    visited: &mut SmallVec<[TermId; 16]>,
    env_args: Option<&[TermId]>,
) -> bool {
    use semantic_pool::{Sort, TermData};
    if depth > 12 || ty == TermId::ANY_TYPE || ty == TermId::VOID {
        return false;
    }
    if let TermData::Bound { index, sort, .. } = fcu.pool.view(ty) {
        if let Some(resolved) = env_args.and_then(|a| a.get(index as usize).copied()) {
            return type_may_own_drop_resource_inner(fcu, resolved, depth + 1, visited, None);
        }
        return sort == Sort::Type;
    }
    if visited.contains(&ty) {
        return false;
    }
    visited.push(ty);
    let res = match fcu.pool.view(ty) {
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => {
            type_may_own_drop_resource_inner(fcu, inner, depth + 1, visited, env_args)
        }
        TermData::ErrorResult { errors, result } => {
            type_may_own_drop_resource_inner(fcu, result, depth + 1, visited, env_args)
                || errors.iter().any(|&e| {
                    type_may_own_drop_resource_inner(fcu, e, depth + 1, visited, env_args)
                })
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_may_own_drop_resource_inner(fcu, result, depth + 1, visited, env_args)
                || type_may_own_drop_resource_inner(fcu, errors, depth + 1, visited, env_args)
        }
        TermData::Tuple(elems)
        | TermData::ValTuple(elems)
        | TermData::ClosureContextValue(elems) => elems
            .iter()
            .any(|&e| type_may_own_drop_resource_inner(fcu, e, depth + 1, visited, env_args)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&p| type_may_own_drop_resource_inner(fcu, p, depth + 1, visited, env_args)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields.iter().any(|&(_, fty)| {
            type_may_own_drop_resource_inner(fcu, fty, depth + 1, visited, env_args)
        }),
        TermData::Closure { environment, .. } => environment
            .iter()
            .any(|&e| type_may_own_drop_resource_inner(fcu, e, depth + 1, visited, env_args)),
        TermData::ContextualClosure { context, .. } => {
            type_may_own_drop_resource_inner(fcu, context, depth + 1, visited, env_args)
        }
        TermData::NormalForm { args, .. } => args
            .iter()
            .any(|&a| type_may_own_drop_resource_inner(fcu, a, depth + 1, visited, env_args)),
        TermData::TraitObject { .. } => true,
        TermData::Nominal { decl, args } => {
            let resolved_args: SmallVec<[TermId; 8]> = args
                .iter()
                .map(|&a| match fcu.pool.view(a) {
                    TermData::Bound { index, .. } => env_args
                        .and_then(|e| e.get(index as usize).copied())
                        .unwrap_or(a),
                    _ => a,
                })
                .collect();
            let mut owns = fcu.protocols.drop_trait.is_some_and(|drop_trait| {
                fcu.type_satisfies_trait_impl_with_env(drop_trait, ty, env_args.unwrap_or(&[]))
            }) || resolved_args
                .iter()
                .any(|&a| type_may_own_drop_resource_inner(fcu, a, depth + 1, visited, None));
            if !owns && let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                let inner_env = if resolved_args.is_empty() {
                    None
                } else {
                    Some(resolved_args.as_slice())
                };
                if !hdr.fields.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    for pair in words.chunks_exact(2) {
                        if type_may_own_drop_resource_inner(
                            fcu,
                            TermId(pair[1]),
                            depth + 1,
                            visited,
                            inner_env,
                        ) {
                            owns = true;
                            break;
                        }
                    }
                }
                if !owns && !hdr.variants.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.variants);
                    let mut i = 1usize;
                    'variants: while i + 2 < words.len() {
                        let fcount = words[i + 2] as usize;
                        i += 3;
                        for _ in 0..fcount {
                            if i + 1 < words.len()
                                && type_may_own_drop_resource_inner(
                                    fcu,
                                    TermId(words[i + 1]),
                                    depth + 1,
                                    visited,
                                    inner_env,
                                )
                            {
                                owns = true;
                                break 'variants;
                            }
                            i += 2;
                        }
                    }
                }
            }
            owns
        }
        TermData::Rigid { sort, .. } => {
            sort == Sort::Type
                && !fcu
                    .protocols
                    .copy_trait
                    .is_some_and(|ct| fcu.find_matching_trait_impl(ct, ty, &[], &[]).is_some())
        }
        _ => false,
    };
    visited.pop();
    res
}

/// Returns `true` iff a container/aggregate type `ty` can structurally store a borrowed pointer
/// or view element (e.g. `Vec<*i32>`, `Box<*i32>`, `Holder { ptr: *i32 }`, `!PtrErr i32`), while
/// returning `false` for scalar primitives (`usize`, `u32`, `bool`) and byte/scalar containers
/// (`Vec<u8>`, `String`) whose internal raw heap buffer pointer does NOT store caller stack
/// pointers.
fn type_can_hold_pointer_or_view(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: u32,
    view_traits: &[DeclId],
) -> bool {
    let mut visited = SmallVec::<[TermId; 16]>::new();
    type_can_hold_pointer_or_view_inner(fcu, ty, depth, &mut visited, view_traits, None, true)
}

fn type_can_hold_concrete_pointer_or_view(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: u32,
    view_traits: &[DeclId],
) -> bool {
    let mut visited = SmallVec::<[TermId; 16]>::new();
    type_can_hold_pointer_or_view_inner(fcu, ty, depth, &mut visited, view_traits, None, false)
}

/// Returns `true` iff `ty` is a function or closure value type (`fn(...)`, `%c fn(...)`, closure),
/// excluding `dyn Trait` / `%c dyn Trait` objects whose underlying erased storage can be mutated.
fn is_callable_param_ty(fcu: &fcu::Fcu, ty: TermId) -> bool {
    use semantic_pool::TermData;
    match fcu.pool.view(ty) {
        TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::ComptimeFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::NormalFormFunction { .. }
        | TermData::Closure { .. } => true,
        TermData::ContextualClosure { signature, .. } => {
            !matches!(fcu.pool.view(signature), TermData::TraitObject { .. })
        }
        TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => is_callable_param_ty(fcu, inner),
        _ => false,
    }
}

fn extract_callable_param_tys(fcu: &fcu::Fcu, ty: TermId) -> Option<SmallVec<[TermId; 8]>> {
    use semantic_pool::TermData;
    let mut cur = ty;
    for _ in 0..12 {
        match fcu.pool.view(cur) {
            TermData::Function { params, .. } => {
                return Some(params.into_iter().map(|p| p.ty).collect());
            }
            TermData::ContextualClosure { signature, .. } | TermData::Closure { signature, .. } => {
                cur = signature;
            }
            TermData::Lift(inner)
            | TermData::Optional(inner)
            | TermData::Computation { result: inner, .. }
            | TermData::RefinedCallback { base: inner, .. }
            | TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::NormalFormFunction { inner, .. } => {
                cur = inner;
            }
            _ => return None,
        }
    }
    None
}

fn extract_callable_ret_ty(fcu: &fcu::Fcu, ty: TermId) -> Option<TermId> {
    use semantic_pool::TermData;
    let mut cur = ty;
    for _ in 0..12 {
        match fcu.pool.view(cur) {
            TermData::Function { result, .. } => return Some(result),
            TermData::ContextualClosure { signature, .. } | TermData::Closure { signature, .. } => {
                cur = signature;
            }
            TermData::Lift(inner)
            | TermData::Optional(inner)
            | TermData::Computation { result: inner, .. }
            | TermData::RefinedCallback { base: inner, .. }
            | TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::NormalFormFunction { inner, .. } => {
                cur = inner;
            }
            _ => return None,
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ContainerStoreKind {
    None,
    GenericParametric,
    ConcreteView,
}

fn collect_all_type_params(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: u32,
    out: &mut SmallVec<[TermId; 4]>,
) {
    use semantic_pool::{Sort, TermData};
    if depth > 8 {
        return;
    }
    match fcu.pool.view(ty) {
        TermData::Bound { sort, .. } | TermData::Rigid { sort, .. } => {
            if sort == Sort::Type && !out.contains(&ty) {
                out.push(ty);
            }
        }
        TermData::Pointer(inner)
        | TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => {
            collect_all_type_params(fcu, inner, depth + 1, out);
        }
        TermData::ErrorResult { errors, result } => {
            collect_all_type_params(fcu, result, depth + 1, out);
            for e in errors {
                collect_all_type_params(fcu, e, depth + 1, out);
            }
        }
        TermData::DeferredErrorResult { errors, result } => {
            collect_all_type_params(fcu, result, depth + 1, out);
            collect_all_type_params(fcu, errors, depth + 1, out);
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => {
            for e in elems {
                collect_all_type_params(fcu, e, depth + 1, out);
            }
        }
        TermData::Record(fields) | TermData::ValRecord(fields) => {
            for (_, fty) in fields {
                collect_all_type_params(fcu, fty, depth + 1, out);
            }
        }
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => {
            for a in args {
                collect_all_type_params(fcu, a, depth + 1, out);
            }
        }
        _ => {}
    }
}

fn match_tparam_subst(
    fcu: &fcu::Fcu,
    pattern: TermId,
    concrete: TermId,
    subst: &mut SmallVec<[(TermId, TermId); 4]>,
    depth: u32,
) {
    use semantic_pool::{Sort, TermData};
    if depth > 8 {
        return;
    }
    match fcu.pool.view(pattern) {
        TermData::Bound { sort, .. } | TermData::Rigid { sort, .. } => {
            if sort == Sort::Type && !subst.iter().any(|(k, _)| *k == pattern) {
                subst.push((pattern, concrete));
            }
        }
        TermData::Pointer(pi) => {
            if let TermData::Pointer(ci) = fcu.pool.view(concrete) {
                match_tparam_subst(fcu, pi, ci, subst, depth + 1);
            }
        }
        TermData::Optional(pi) => {
            if let TermData::Optional(ci) = fcu.pool.view(concrete) {
                match_tparam_subst(fcu, pi, ci, subst, depth + 1);
            }
        }
        TermData::Lift(pi) => {
            if let TermData::Lift(ci) = fcu.pool.view(concrete) {
                match_tparam_subst(fcu, pi, ci, subst, depth + 1);
            }
        }
        TermData::Nominal {
            decl: pd,
            args: pargs,
        } => {
            if let TermData::Nominal {
                decl: cd,
                args: cargs,
            } = fcu.pool.view(concrete)
                && pd == cd
            {
                for (&pa, &ca) in pargs.iter().zip(cargs.iter()) {
                    match_tparam_subst(fcu, pa, ca, subst, depth + 1);
                }
            }
        }
        TermData::NormalForm {
            head: ph,
            args: pargs,
            ..
        } => {
            if let TermData::NormalForm {
                head: ch,
                args: cargs,
                ..
            } = fcu.pool.view(concrete)
                && ph == ch
            {
                for (&pa, &ca) in pargs.iter().zip(cargs.iter()) {
                    match_tparam_subst(fcu, pa, ca, subst, depth + 1);
                }
            }
        }
        TermData::Tuple(pe) => {
            if let TermData::Tuple(ce) = fcu.pool.view(concrete) {
                for (&pa, &ca) in pe.iter().zip(ce.iter()) {
                    match_tparam_subst(fcu, pa, ca, subst, depth + 1);
                }
            }
        }
        _ => {}
    }
}

#[derive(Default)]
struct ContainmentSearch {
    path: SmallVec<[TermId; 16]>,
    exclusion_budget: Option<usize>,
    examined: FxHashSet<TermId>,
}

// Capture inference looks for a positive structural match. Excluding a
// possible destination instead requires a negative proof, so unresolved
// storage and recursion limits must keep that destination in the graph.
fn container_can_contain_value_type_inner(
    fcu: &fcu::Fcu,
    container_ty: TermId,
    value_ty: TermId,
    depth: u32,
    visited: &mut ContainmentSearch,
    env_args: Option<&[TermId]>,
) -> bool {
    use semantic_pool::TermData;
    let keep_unknown = visited.exclusion_budget.is_some();
    if let Some(remaining) = &mut visited.exclusion_budget {
        // A single exclusion query has a fixed destination. Repeated fields
        // can reach the same closed type along exponentially many paths.
        // Explore it once, including when a back edge reaches an active node.
        // Open fields must still be checked under each substitution.
        if env_args.is_none() && !visited.examined.insert(container_ty) {
            return false;
        }
        if depth > 24 || *remaining == 0 {
            return true;
        }
        *remaining -= 1;
    } else if depth > 10 {
        return false;
    }
    if container_ty == value_ty || (keep_unknown && container_ty == TermId::ANY_TYPE) {
        return true;
    }
    if !keep_unknown && env_args.is_none() {
        if visited.path.contains(&container_ty) {
            return false;
        }
        visited.path.push(container_ty);
    }
    let res = match fcu.pool.view(container_ty) {
        TermData::TraitObject { .. } => true,
        TermData::Pointer(inner)
        | TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => container_can_contain_value_type_inner(
            fcu,
            inner,
            value_ty,
            depth + 1,
            visited,
            env_args,
        ),
        TermData::ErrorResult { errors, result } => {
            container_can_contain_value_type_inner(
                fcu,
                result,
                value_ty,
                depth + 1,
                visited,
                env_args,
            ) || errors.iter().any(|&e| {
                container_can_contain_value_type_inner(
                    fcu,
                    e,
                    value_ty,
                    depth + 1,
                    visited,
                    env_args,
                )
            })
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems.iter().any(|&e| {
            container_can_contain_value_type_inner(fcu, e, value_ty, depth + 1, visited, env_args)
        }),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields.iter().any(|&(_, fty)| {
            container_can_contain_value_type_inner(fcu, fty, value_ty, depth + 1, visited, env_args)
        }),
        TermData::Nominal { decl, args } => {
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
            let mut found = resolved_args.iter().any(|&a| {
                container_can_contain_value_type_inner(fcu, a, value_ty, depth + 1, visited, None)
            });
            if keep_unknown && fcu.decls.nominals.get(decl.0).is_none() {
                found = true;
            }
            if !found && let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                if !hdr.fields.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    for pair in words.chunks_exact(2) {
                        let fty = TermId(pair[1]);
                        if container_can_contain_value_type_inner(
                            fcu,
                            fty,
                            value_ty,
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
                                let fty = TermId(words[i + 1]);
                                if container_can_contain_value_type_inner(
                                    fcu,
                                    fty,
                                    value_ty,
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
            }
            found
        }
        TermData::NormalForm { args, .. } => args.iter().any(|&a| {
            container_can_contain_value_type_inner(fcu, a, value_ty, depth + 1, visited, env_args)
        }),
        TermData::Bound { index, .. } => {
            if let Some(ea) = env_args
                && let Some(&resolved) = ea.get(index as usize)
            {
                container_can_contain_value_type_inner(
                    fcu,
                    resolved,
                    value_ty,
                    depth + 1,
                    visited,
                    None,
                )
            } else {
                keep_unknown
            }
        }
        TermData::Rigid { .. } | TermData::DeferredErrorResult { .. } => keep_unknown,
        _ => false,
    };
    if !keep_unknown && env_args.is_none() {
        visited.path.pop();
    }
    res
}

fn container_can_contain_value_type(
    fcu: &fcu::Fcu,
    container_ty: TermId,
    value_ty: TermId,
    view_traits: &[DeclId],
) -> bool {
    let mut visited = ContainmentSearch::default();
    if container_can_contain_value_type_inner(fcu, container_ty, value_ty, 0, &mut visited, None) {
        return true;
    }
    // Also check one layer unwrapped if `value_ty` is `?V` or `*V` where `V` itself is a
    // concrete pointer/view stored inside `container_ty` (e.g. `push_opt(x: ?Slice<i32>, out: *Vec<Slice<i32>>)`).
    match fcu.pool.view(value_ty) {
        semantic_pool::TermData::Optional(inner) | semantic_pool::TermData::Pointer(inner)
            if type_can_hold_concrete_pointer_or_view(fcu, inner, 0, view_traits) =>
        {
            visited.path.clear();
            container_can_contain_value_type_inner(fcu, container_ty, inner, 0, &mut visited, None)
        }
        _ => false,
    }
}

/// Returns `true` iff `caller_decl`'s generic signature already exposes a shared type parameter
/// between `caller_dst` and `caller_src` (same Rule A check as `classify_container_store`).
/// Specializing a polymorphic container store like `Vec<T>.push` at `T = str` must not synthesize
/// an undeclared `connect(value, self)` against its generic `outcomes` (issues/0379).
fn caller_params_share_generic_store_tparam(
    fcu: &fcu::Fcu,
    caller_decl: DeclId,
    dst_slot: u32,
    src_slot: u32,
) -> bool {
    use semantic_pool::TermData;
    let Some(sig_data) = fcu.decls.sigs.get(caller_decl.0) else {
        return false;
    };
    let mut cur = sig_data.sig;
    let caller_params = loop {
        match fcu.pool.view(cur) {
            TermData::Function { params, .. } => break Some(params),
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::NormalFormFunction { inner, .. } => cur = inner,
            _ => break None,
        }
    };
    let Some(params) = caller_params else {
        return false;
    };
    let pvec: SmallVec<[semantic_pool::ParamSpec; 8]> = params.into_iter().collect();
    let (Some(dp), Some(sp)) = (pvec.get(dst_slot as usize), pvec.get(src_slot as usize)) else {
        return false;
    };
    let dst_ty = match fcu.pool.view(dp.ty) {
        TermData::Pointer(inner) => inner,
        _ => dp.ty,
    };
    let mut dst_tps: SmallVec<[TermId; 4]> = SmallVec::new();
    let mut src_tps: SmallVec<[TermId; 4]> = SmallVec::new();
    collect_all_type_params(fcu, dst_ty, 0, &mut dst_tps);
    collect_value_type_params(fcu, sp.ty, 0, &mut src_tps);
    dst_tps.iter().any(|tp| src_tps.contains(tp))
}

fn classify_container_store(
    fcu: &fcu::Fcu,
    callee_decl: DeclId,
    dst_slot: u32,
    other_idx: u32,
    dst_pointee_ty: TermId,
    other_arg_ty: TermId,
    view_traits: &[DeclId],
) -> ContainerStoreKind {
    use semantic_pool::TermData;
    if !type_can_hold_pointer_or_view(fcu, other_arg_ty, 0, view_traits) {
        return ContainerStoreKind::None;
    }
    // Rule A: Check callee's generic signature for shared type parameter(s) between `dst_slot`
    // and `other_idx` (e.g. `Vec<T>.push(*Vec<T>, T)`, `HashMap<K, V>.insert(*HashMap<K, V>, K, V)`,
    // `VecDeque<T>.push_back`, `MpscSender<T>.send`, `VariadicArrayBuffer<T, N>.write_slot`, `raw.write`).
    if let Some(sig_data) = fcu.decls.sigs.get(callee_decl.0) {
        let mut cur = sig_data.sig;
        let callee_params = loop {
            match fcu.pool.view(cur) {
                TermData::Function { params, .. } => break Some(params),
                TermData::PureFunction(inner)
                | TermData::UnsafeFunction(inner)
                | TermData::ComptimeFunction(inner)
                | TermData::AbiFunction { inner, .. }
                | TermData::NormalFormFunction { inner, .. } => cur = inner,
                _ => break None,
            }
        };
        if let Some(params) = callee_params {
            let pvec: SmallVec<[semantic_pool::ParamSpec; 8]> = params.into_iter().collect();
            if let (Some(dp), Some(op)) =
                (pvec.get(dst_slot as usize), pvec.get(other_idx as usize))
            {
                let callee_dst_ty = match fcu.pool.view(dp.ty) {
                    TermData::Pointer(inner) => inner,
                    _ => dp.ty,
                };
                let callee_other_ty = op.ty;
                let mut dst_tps: SmallVec<[TermId; 4]> = SmallVec::new();
                let mut other_tps: SmallVec<[TermId; 4]> = SmallVec::new();
                collect_all_type_params(fcu, callee_dst_ty, 0, &mut dst_tps);
                // Only collect value-position type parameters of `callee_other_ty` (excluding
                // targets of `TermData::Pointer(_)`): comparison/swap methods like
                // `Ord.cmp(*Self, *Self)` / `Eq.eq(*Self, *Self)` cannot store `*T` inside a `T`
                // slot (finite-type occurs check). Generic containers taking `T` or `Slice<T>`
                // (`Vec.push`, `HashMap.insert`, `VecDeque.push_back`, `raw.write`, `extend_from_slice`)
                // still have `T` in value position and match cleanly.
                collect_value_type_params(fcu, callee_other_ty, 0, &mut other_tps);
                let shared: SmallVec<[TermId; 4]> = dst_tps
                    .iter()
                    .copied()
                    .filter(|tp| other_tps.contains(tp))
                    .collect();
                if !shared.is_empty() {
                    let mut subst: SmallVec<[(TermId, TermId); 4]> = SmallVec::new();
                    match_tparam_subst(fcu, callee_dst_ty, dst_pointee_ty, &mut subst, 0);
                    match_tparam_subst(fcu, callee_other_ty, other_arg_ty, &mut subst, 0);
                    let mut has_concrete_view = false;
                    let mut has_generic_view = false;
                    for tp in shared {
                        if let Some(&(_, inst_ty)) = subst.iter().find(|(k, _)| *k == tp) {
                            if type_can_hold_concrete_pointer_or_view(fcu, inst_ty, 0, view_traits)
                            {
                                has_concrete_view = true;
                            } else if type_can_hold_pointer_or_view(fcu, inst_ty, 0, view_traits) {
                                has_generic_view = true;
                            }
                        }
                    }
                    if has_concrete_view {
                        return ContainerStoreKind::ConcreteView;
                    }
                    if has_generic_view {
                        return ContainerStoreKind::GenericParametric;
                    }
                    // All shared type parameters instantiated to concrete view-free types
                    // (e.g. `Vec<u8>.extend_from_slice(Slice<u8>)` copies `u8` bytes, never stores `Slice<u8>`).
                    return ContainerStoreKind::None;
                }
            }
        }
    }
    // Specialization can replace the shared type parameter in both
    // positions with the actual element type. Preserve the same possible
    // transfer when a complete input value is an element of the applied
    // destination type, even if no Bound terms remain in the signature.
    if let TermData::Nominal { args, .. } = fcu.pool.view(dst_pointee_ty)
        && args.contains(&other_arg_ty)
        && type_can_hold_concrete_pointer_or_view(fcu, other_arg_ty, 0, view_traits)
    {
        return ContainerStoreKind::ConcreteView;
    }
    // Concrete stores across a checked interface require a connect
    // clause. That edge has already been relocated above. A declared
    // write alone (for example, copying bytes into an existing slice)
    // does not attach the source view to the destination. Keep Rule A
    // for polymorphic value transfer and Rule B for opaque signatures.
    if let Some(sig) = fcu.decls.sigs.get(callee_decl.0)
        && SignatureGuarantee::decode(fcu.pool.extra_slice(sig.result_guarantees))
            .any(|g| matches!(g, SignatureGuarantee::Write(slot,_) if slot==dst_slot))
    {
        return ContainerStoreKind::None;
    }
    // Rule B: Monomorphic/concrete container store (e.g. `fn push_second(s: Slice<i32>, out: *Vec<Slice<i32>>)`
    // or `fn store_ptr(dst: *Holder, p: *i32)` where `Holder { p: *i32 }`).
    if type_can_hold_concrete_pointer_or_view(fcu, dst_pointee_ty, 0, view_traits)
        && type_can_hold_concrete_pointer_or_view(fcu, other_arg_ty, 0, view_traits)
        && container_can_contain_value_type(fcu, dst_pointee_ty, other_arg_ty, view_traits)
    {
        return ContainerStoreKind::ConcreteView;
    }
    ContainerStoreKind::None
}

/// Returns `true` iff `ty` is or structurally contains `builtin.Continuation` (Issue 0043C).
fn type_contains_continuation(fcu: &fcu::Fcu, ty: TermId, depth: u32) -> bool {
    let mut visited = SmallVec::<[TermId; 16]>::new();
    type_contains_continuation_inner(fcu, ty, depth, &mut visited)
}

fn type_contains_continuation_inner(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: u32,
    visited: &mut SmallVec<[TermId; 16]>,
) -> bool {
    use semantic_pool::{Primitive, TermData};
    if depth > 16 || ty == TermId::ANY_TYPE || ty == TermId::VOID {
        return false;
    }
    if visited.contains(&ty) {
        return false;
    }
    visited.push(ty);
    let res = match fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation) => true,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => {
            type_contains_continuation_inner(fcu, inner, depth + 1, visited)
        }
        TermData::ErrorResult { errors, result } => {
            type_contains_continuation_inner(fcu, result, depth + 1, visited)
                || errors
                    .iter()
                    .any(|&e| type_contains_continuation_inner(fcu, e, depth + 1, visited))
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_contains_continuation_inner(fcu, result, depth + 1, visited)
                || match fcu.pool.view(errors) {
                    TermData::ValUnit => false,
                    TermData::ValTuple(elems) | TermData::Tuple(elems) => elems
                        .iter()
                        .any(|&e| type_contains_continuation_inner(fcu, e, depth + 1, visited)),
                    TermData::ValListConcat { parts, .. } => parts
                        .iter()
                        .any(|&p| type_contains_continuation_inner(fcu, p, depth + 1, visited)),
                    _ => type_contains_continuation_inner(fcu, errors, depth + 1, visited),
                }
        }
        TermData::Tuple(elems)
        | TermData::ValTuple(elems)
        | TermData::ClosureContextValue(elems) => elems
            .iter()
            .any(|&e| type_contains_continuation_inner(fcu, e, depth + 1, visited)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&p| type_contains_continuation_inner(fcu, p, depth + 1, visited)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields
            .iter()
            .any(|&(_, fty)| type_contains_continuation_inner(fcu, fty, depth + 1, visited)),
        TermData::Closure { environment, .. } => environment
            .iter()
            .any(|&e| type_contains_continuation_inner(fcu, e, depth + 1, visited)),
        TermData::NormalForm { args, .. } => args
            .iter()
            .any(|&a| type_contains_continuation_inner(fcu, a, depth + 1, visited)),
        TermData::Nominal { decl, args } => {
            let mut found = args
                .iter()
                .any(|&a| type_contains_continuation_inner(fcu, a, depth + 1, visited));
            if !found && let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                if !hdr.fields.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    for pair in words.chunks_exact(2) {
                        if type_contains_continuation_inner(
                            fcu,
                            TermId(pair[1]),
                            depth + 1,
                            visited,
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
                            if i + 1 < words.len()
                                && type_contains_continuation_inner(
                                    fcu,
                                    TermId(words[i + 1]),
                                    depth + 1,
                                    visited,
                                )
                            {
                                found = true;
                                break 'variants;
                            }
                            i += 2;
                        }
                    }
                }
            }
            found
        }
        _ => false,
    };
    visited.pop();
    res
}

fn type_can_hold_pointer_or_view_inner(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: u32,
    visited: &mut SmallVec<[TermId; 16]>,
    view_traits: &[DeclId],
    env_args: Option<&[TermId]>,
    allow_generic_tparams: bool,
) -> bool {
    use semantic_pool::{Primitive, Sort, TermData};
    if depth > 16 {
        return true;
    }
    if env_args.is_none() {
        if visited.contains(&ty) {
            return false;
        }
        visited.push(ty);
    }
    let res = match fcu.pool.view(ty) {
        TermData::Pointer(_)
        | TermData::Primitive(
            Primitive::Str | Primitive::MemoryView | Primitive::Object | Primitive::Continuation,
        )
        | TermData::TraitObject { .. } => true,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => type_can_hold_pointer_or_view_inner(
            fcu,
            inner,
            depth + 1,
            visited,
            view_traits,
            env_args,
            allow_generic_tparams,
        ),
        TermData::ErrorResult { errors, result } => {
            type_can_hold_pointer_or_view_inner(
                fcu,
                result,
                depth + 1,
                visited,
                view_traits,
                env_args,
                allow_generic_tparams,
            ) || errors.iter().any(|&e| {
                type_can_hold_pointer_or_view_inner(
                    fcu,
                    e,
                    depth + 1,
                    visited,
                    view_traits,
                    env_args,
                    allow_generic_tparams,
                )
            })
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_can_hold_pointer_or_view_inner(
                fcu,
                result,
                depth + 1,
                visited,
                view_traits,
                env_args,
                allow_generic_tparams,
            ) || match fcu.pool.view(errors) {
                TermData::ValUnit => false,
                TermData::ValTuple(elems) | TermData::Tuple(elems) => elems.iter().any(|&e| {
                    type_can_hold_pointer_or_view_inner(
                        fcu,
                        e,
                        depth + 1,
                        visited,
                        view_traits,
                        env_args,
                        allow_generic_tparams,
                    )
                }),
                TermData::ValListConcat { parts, .. } => parts.iter().any(|&p| {
                    type_can_hold_pointer_or_view_inner(
                        fcu,
                        p,
                        depth + 1,
                        visited,
                        view_traits,
                        env_args,
                        allow_generic_tparams,
                    )
                }),
                _ => type_can_hold_pointer_or_view_inner(
                    fcu,
                    errors,
                    depth + 1,
                    visited,
                    view_traits,
                    env_args,
                    allow_generic_tparams,
                ),
            }
        }
        TermData::Tuple(elems)
        | TermData::ValTuple(elems)
        | TermData::ClosureContextValue(elems) => elems.iter().any(|&e| {
            type_can_hold_pointer_or_view_inner(
                fcu,
                e,
                depth + 1,
                visited,
                view_traits,
                env_args,
                allow_generic_tparams,
            )
        }),
        TermData::ValListConcat { parts, .. } => parts.iter().any(|&p| {
            type_can_hold_pointer_or_view_inner(
                fcu,
                p,
                depth + 1,
                visited,
                view_traits,
                env_args,
                allow_generic_tparams,
            )
        }),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields.iter().any(|&(_, fty)| {
            type_can_hold_pointer_or_view_inner(
                fcu,
                fty,
                depth + 1,
                visited,
                view_traits,
                env_args,
                allow_generic_tparams,
            )
        }),
        TermData::Closure { environment, .. } => environment.iter().any(|&e| {
            type_can_hold_pointer_or_view_inner(
                fcu,
                e,
                depth + 1,
                visited,
                view_traits,
                env_args,
                allow_generic_tparams,
            )
        }),
        TermData::ContextualClosure { signature, context } => {
            if matches!(fcu.pool.view(signature), TermData::TraitObject { .. }) {
                true
            } else {
                match fcu.pool.view(context) {
                    TermData::ClosureContextValue(elems)
                    | TermData::Tuple(elems)
                    | TermData::ValTuple(elems) => elems.iter().any(|&e| {
                        type_can_hold_pointer_or_view_inner(
                            fcu,
                            e,
                            depth + 1,
                            visited,
                            view_traits,
                            env_args,
                            allow_generic_tparams,
                        )
                    }),
                    TermData::Record(fields) | TermData::ValRecord(fields) => {
                        fields.iter().any(|&(_, fty)| {
                            type_can_hold_pointer_or_view_inner(
                                fcu,
                                fty,
                                depth + 1,
                                visited,
                                view_traits,
                                env_args,
                                allow_generic_tparams,
                            )
                        })
                    }
                    TermData::Rigid { .. } | TermData::Bound { .. } => allow_generic_tparams,
                    _ => false,
                }
            }
        }
        TermData::Nominal { decl, args } => {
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
            let mut holds = fcu.protocols.async_handle_type == Some(decl)
                || nominal_implements_memory_view_protocol(fcu, decl, view_traits)
                || resolved_args.iter().any(|&a| {
                    type_can_hold_pointer_or_view_inner(
                        fcu,
                        a,
                        depth + 1,
                        visited,
                        view_traits,
                        None,
                        allow_generic_tparams,
                    )
                });
            if !holds && let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                if !hdr.fields.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    for pair in words.chunks_exact(2) {
                        let fty = TermId(pair[1]);
                        if type_can_hold_pointer_or_view_inner(
                            fcu,
                            fty,
                            depth + 1,
                            visited,
                            view_traits,
                            field_env,
                            allow_generic_tparams,
                        ) {
                            holds = true;
                            break;
                        }
                    }
                }
                if !holds && !hdr.variants.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.variants);
                    let mut i = 1usize;
                    'variants: while i + 2 < words.len() {
                        let fcount = words[i + 2] as usize;
                        i += 3;
                        for _ in 0..fcount {
                            if i + 1 < words.len() {
                                let fty = TermId(words[i + 1]);
                                if type_can_hold_pointer_or_view_inner(
                                    fcu,
                                    fty,
                                    depth + 1,
                                    visited,
                                    view_traits,
                                    field_env,
                                    allow_generic_tparams,
                                ) {
                                    holds = true;
                                    break 'variants;
                                }
                            }
                            i += 2;
                        }
                    }
                }
            }
            holds
        }
        TermData::NormalForm { head, args, .. } => {
            nominal_implements_memory_view_protocol(fcu, head, view_traits)
                || args.iter().any(|&a| {
                    type_can_hold_pointer_or_view_inner(
                        fcu,
                        a,
                        depth + 1,
                        visited,
                        view_traits,
                        env_args,
                        allow_generic_tparams,
                    )
                })
        }
        TermData::Rigid { sort, .. } => allow_generic_tparams && sort == Sort::Type,
        TermData::Bound { index, sort, .. } => {
            if sort != Sort::Type {
                false
            } else if let Some(ea) = env_args
                && let Some(&resolved) = ea.get(index as usize)
            {
                type_can_hold_pointer_or_view_inner(
                    fcu,
                    resolved,
                    depth + 1,
                    visited,
                    view_traits,
                    None,
                    allow_generic_tparams,
                )
            } else {
                allow_generic_tparams
            }
        }
        _ => false,
    };
    if env_args.is_none() {
        visited.pop();
    }
    res
}

/// Returns `true` iff matching a by-value scrutinee against `pat` either proves the scrutinee
/// is in a fieldless variant (`VariantUnit`, `OptionalAbsent`) or moves every payload value out
/// into pattern bindings without leaving an unmoved wildcard payload behind.
fn pattern_consumes_or_is_unit(body: BodyIrRef<'_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.patterns.view(pat) {
        PatView::VariantUnit { .. } | PatView::OptionalAbsent | PatView::Binding { .. } => true,
        PatView::OptionalPresent(inner) | PatView::ErrorResult { inner, .. } => {
            pat_moves_all_payload(body, inner)
        }
        PatView::Variant { fields, .. }
        | PatView::Tuple(fields)
        | PatView::Record { fields, .. } => {
            !fields.is_empty() && fields.iter().all(|f| pat_moves_all_payload(body, f))
        }
        PatView::AnonRecord(fields) => {
            !fields.is_empty() && fields.iter().all(|(_, f)| pat_moves_all_payload(body, f))
        }
        PatView::Guard { pattern, .. } | PatView::Remap { pattern, .. } => {
            pattern_consumes_or_is_unit(body, pattern)
        }
        PatView::Or(alts) => {
            !alts.is_empty() && alts.iter().all(|a| pattern_consumes_or_is_unit(body, a))
        }
        _ => false,
    }
}

fn pattern_has_embedded_expr(body: BodyIrRef<'_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.patterns.view(pat) {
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

fn pattern_is_irrefutable(body: BodyIrRef<'_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.patterns.view(pat) {
        PatView::Wild | PatView::Unit => true,
        PatView::Binding { inner, .. } | PatView::Observe { inner, .. } => {
            inner.is_none() || pattern_is_irrefutable(body, inner)
        }
        PatView::Tuple(fields) => fields.iter().all(|f| pattern_is_irrefutable(body, f)),
        _ => false,
    }
}

fn pat_moves_all_payload(body: BodyIrRef<'_>, pat: PatId) -> bool {
    if pat.is_none() || pat.index() >= body.patterns.len() {
        return false;
    }
    match body.patterns.view(pat) {
        PatView::Binding { .. } | PatView::VariantUnit { .. } | PatView::OptionalAbsent => true,
        PatView::OptionalPresent(inner)
        | PatView::ErrorResult { inner, .. }
        | PatView::Guard { pattern: inner, .. }
        | PatView::Remap { pattern: inner, .. } => pat_moves_all_payload(body, inner),
        PatView::Variant { fields, .. }
        | PatView::Tuple(fields)
        | PatView::Record { fields, .. } => fields.iter().all(|f| pat_moves_all_payload(body, f)),
        PatView::AnonRecord(fields) => fields.iter().all(|(_, f)| pat_moves_all_payload(body, f)),
        PatView::Or(alts) => {
            !alts.is_empty() && alts.iter().all(|a| pat_moves_all_payload(body, a))
        }
        _ => false,
    }
}

/// Returns `true` iff `target` of `AddressOf(target)` evaluates an rvalue temporary (such as a
/// function call or struct literal) rather than an existing addressable place.
/// Collect pointer expressions directly consumed by `ReadPtr`, `WritePtr`, or `BitWritePtr`
/// (unwrapping transparent `Block`/`CallPrep` wrappers) for DR-0015 volatile field pointer checks.
fn collect_direct_ptr_access_exprs(body: BodyIrRef<'_>) -> FxHashSet<ExprId> {
    let mut out = FxHashSet::default();
    let count = body.node_count();
    for i in 0..count {
        let e = ExprId(i as u32);
        let ptr_opt = match body.expr_view(e) {
            ExprView::ReadPtr(p)
            | ExprView::WritePtr { pointer: p, .. }
            | ExprView::BitWritePtr { pointer: p, .. } => Some(p),
            _ => None,
        };
        if let Some(mut p) = ptr_opt {
            for _ in 0..8 {
                if p.is_none() || p.index() >= count {
                    break;
                }
                out.insert(p);
                match body.expr_view(p) {
                    ExprView::Block {
                        statements, result, ..
                    }
                    | ExprView::CallPrep {
                        statements, result, ..
                    } if statements.is_empty() && result.is_some() => {
                        p = result;
                    }
                    _ => break,
                }
            }
        }
    }
    out
}

/// Returns `true` iff `ty` (after unwrapping optional / lift / error / computation wrappers)
/// resolves to a concrete nominal struct, enum, or newtype declaration.
fn ty_is_concrete_nominal(fcu: &fcu::Fcu, mut ty: TermId) -> bool {
    for _ in 0..8 {
        match fcu.pool.view(ty) {
            semantic_pool::TermData::Optional(inner)
            | semantic_pool::TermData::Lift(inner)
            | semantic_pool::TermData::Computation { result: inner, .. }
            | semantic_pool::TermData::ErrorResult { result: inner, .. }
            | semantic_pool::TermData::DeferredErrorResult { result: inner, .. } => ty = inner,
            semantic_pool::TermData::Nominal { decl, .. } => {
                return fcu.decls.nominals.get(decl.0).is_some_and(|h| {
                    matches!(
                        h.kind,
                        fcu::DeclKind::Struct
                            | fcu::DeclKind::SyntheticStruct
                            | fcu::DeclKind::Enum
                            | fcu::DeclKind::SyntheticEnum
                            | fcu::DeclKind::Newtype
                    )
                });
            }
            _ => return false,
        }
    }
    false
}

/// Returns `true` iff `callee_decl`'s uninstantiated signature returns a concrete nominal type
/// (unwrapping `ErrorResult`/`DeferredErrorResult`/`Optional`/`Computation`, NOT a bare type
/// parameter `Bound`/`Rigid`). Used to preserve explicit `&param` reachability on opaque
/// descriptor handles such as `StackPool.acquire_stack -> &self !StackPoolErr StackSlot` (DR-0018).
fn callee_sig_returns_concrete_nominal(fcu: &fcu::Fcu, callee_decl: DeclId) -> bool {
    let Some(sig) = fcu.decls.sigs.get(callee_decl.0) else {
        return false;
    };
    let Some(ty) = crate::provider::inspect_fn_signature_return_ty(fcu, sig.sig) else {
        return false;
    };
    ty_is_concrete_nominal(fcu, ty)
}

fn is_rvalue_temp_target(body: BodyIrRef<'_>, target: ExprId) -> bool {
    if target.is_none() || target.index() >= body.node_count() {
        return false;
    }
    match body.expr_view(target) {
        ExprView::Local(_)
        | ExprView::StaticAddress(_)
        | ExprView::ConstAddress { .. }
        | ExprView::ReadPtr(_)
        | ExprView::PtrField { .. }
        | ExprView::PtrAnonField { .. }
        | ExprView::AddressOf(_) => false,
        ExprView::AnonField { value, .. } | ExprView::NamedField { value, .. } => {
            is_rvalue_temp_target(body, value)
        }
        _ => true,
    }
}

/// Inspect a `DeferredErrorResult.errors` term for closure carriers; conservatively returns `true`
/// for open/unresolved error rows.
fn deferred_error_row_may_contain_closure(
    fcu: &fcu::Fcu,
    errors: TermId,
    depth: usize,
    visited: &mut SmallVec<[TermId; 16]>,
) -> bool {
    use semantic_pool::TermData;
    if depth > 16 {
        return true;
    }
    match fcu.pool.view(errors) {
        TermData::ValUnit => false,
        TermData::ValTuple(elems) | TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| type_may_contain_closure_inner(fcu, e, depth + 1, visited)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&p| deferred_error_row_may_contain_closure(fcu, p, depth + 1, visited)),
        TermData::Bound { .. }
        | TermData::Rigid { .. }
        | TermData::Hole { .. }
        | TermData::ComptimeCall { .. }
        | TermData::AssociatedType { .. }
        | TermData::AssociatedTypeCall { .. }
        | TermData::FieldType { .. }
        | TermData::VariantFieldType { .. } => true,
        _ => type_may_contain_closure_inner(fcu, errors, depth + 1, visited),
    }
}

/// Returns `true` iff `ty` is or structurally contains a closure type (used for `E7306`
/// local-address escape checks when returning a closure directly or wrapped inside a struct,
/// enum, tuple, array, record, optional, or error result).
fn type_may_contain_closure(fcu: &fcu::Fcu, ty: TermId, depth: usize) -> bool {
    let mut visited = SmallVec::<[TermId; 16]>::new();
    type_may_contain_closure_inner(fcu, ty, depth, &mut visited)
}

fn type_may_contain_closure_inner(
    fcu: &fcu::Fcu,
    ty: TermId,
    depth: usize,
    visited: &mut SmallVec<[TermId; 16]>,
) -> bool {
    use semantic_pool::TermData;
    if depth > 16 {
        return true;
    }
    if ty == TermId::ANY_TYPE || ty == TermId::VOID {
        return false;
    }
    if visited.contains(&ty) {
        return false;
    }
    visited.push(ty);
    let res = match fcu.pool.view(ty) {
        TermData::Closure { .. } | TermData::ContextualClosure { .. } => true,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => {
            type_may_contain_closure_inner(fcu, inner, depth + 1, visited)
        }
        TermData::ErrorResult { errors, result } => {
            type_may_contain_closure_inner(fcu, result, depth + 1, visited)
                || errors
                    .iter()
                    .any(|&e| type_may_contain_closure_inner(fcu, e, depth + 1, visited))
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_may_contain_closure_inner(fcu, result, depth + 1, visited)
                || deferred_error_row_may_contain_closure(fcu, errors, depth + 1, visited)
        }
        TermData::Tuple(elems)
        | TermData::ValTuple(elems)
        | TermData::ClosureContextValue(elems) => elems
            .iter()
            .any(|&e| type_may_contain_closure_inner(fcu, e, depth + 1, visited)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&p| type_may_contain_closure_inner(fcu, p, depth + 1, visited)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields
            .iter()
            .any(|&(_, fty)| type_may_contain_closure_inner(fcu, fty, depth + 1, visited)),
        TermData::Nominal { decl, args } => {
            if args
                .iter()
                .any(|&a| type_may_contain_closure_inner(fcu, a, depth + 1, visited))
            {
                true
            } else if let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                let mut contains = false;
                if !hdr.fields.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    for pair in words.chunks_exact(2) {
                        let fty = TermId(pair[1]);
                        if type_may_contain_closure_inner(fcu, fty, depth + 1, visited) {
                            contains = true;
                            break;
                        }
                    }
                }
                if !contains && !hdr.variants.is_empty() {
                    let words = fcu.pool.extra_slice(hdr.variants);
                    let mut i = 1usize;
                    'variants: while i + 2 < words.len() {
                        let fcount = words[i + 2] as usize;
                        i += 3;
                        for _ in 0..fcount {
                            if i + 1 < words.len() {
                                let fty = TermId(words[i + 1]);
                                if type_may_contain_closure_inner(fcu, fty, depth + 1, visited) {
                                    contains = true;
                                    break 'variants;
                                }
                            }
                            i += 2;
                        }
                    }
                }
                contains
            } else {
                // Conservatively true if nominal header isn't loaded yet.
                true
            }
        }
        TermData::NormalForm { args, .. } => args
            .iter()
            .any(|&a| type_may_contain_closure_inner(fcu, a, depth + 1, visited)),
        _ => false,
    };
    visited.pop();
    res
}

/// Returns `true` iff `ty` is statically typed as a `pure fn(...)` or `comptime fn(...)`.
pub(crate) fn is_pure_callable_type(fcu: &fcu::Fcu, mut ty: TermId) -> bool {
    use semantic_pool::TermData;
    for _ in 0..4 {
        match fcu.pool.view(ty) {
            TermData::PureFunction(_)
            | TermData::ComptimeFunction(_)
            | TermData::NormalFormFunction { .. } => return true,
            TermData::Lift(inner) | TermData::RefinedCallback { base: inner, .. } => ty = inner,
            TermData::Closure { signature, .. } | TermData::ContextualClosure { signature, .. } => {
                ty = signature
            }
            _ => return false,
        }
    }
    false
}

/// Format a `TermId` as human-readable Flurry surface syntax for verifier diagnostics
/// (never leaking raw `TermId`/`DeclId`/`Primitive(...)` internal Debug strings).
fn format_type_short_inner(fcu: &fcu::Fcu, ty: TermId, depth: u32) -> String {
    use semantic_pool::{Primitive, TermData};
    if depth > 6 {
        return "...".to_string();
    }
    match fcu.pool.view(ty) {
        TermData::Primitive(p) => match p {
            Primitive::Type => "Type".into(),
            Primitive::Object => "meta.Object".into(),
            Primitive::Bool => "bool".into(),
            Primitive::Char => "char".into(),
            Primitive::Str => "str".into(),
            Primitive::Symbol => "Symbol".into(),
            Primitive::Integer => "Integer".into(),
            Primitive::Float => "Float".into(),
            Primitive::Unit => "()".into(),
            Primitive::Void => "void".into(),
            Primitive::Never => "NoReturn".into(),
            Primitive::Continuation => "Continuation".into(),
            Primitive::MemoryView => "MemoryView".into(),
            Primitive::MemoryEffect => "MemoryEffect".into(),
            Primitive::I8 => "i8".into(),
            Primitive::I16 => "i16".into(),
            Primitive::I32 => "i32".into(),
            Primitive::I64 => "i64".into(),
            Primitive::I128 => "i128".into(),
            Primitive::U8 => "u8".into(),
            Primitive::U16 => "u16".into(),
            Primitive::U32 => "u32".into(),
            Primitive::U64 => "u64".into(),
            Primitive::U128 => "u128".into(),
            Primitive::SizedInt { .. } => p.sexpr_name().into_owned(),
            Primitive::Isize => "isize".into(),
            Primitive::Usize => "usize".into(),
            Primitive::F16 => "f16".into(),
            Primitive::Bf16 => "bf16".into(),
            Primitive::F32 => "f32".into(),
            Primitive::F64 => "f64".into(),
            Primitive::BitVec(w) => format!("BitVec<{w}>"),
        },
        TermData::Pointer(inner) => format!("*{}", format_type_short_inner(fcu, inner, depth + 1)),
        TermData::Optional(inner) => format!("?{}", format_type_short_inner(fcu, inner, depth + 1)),
        TermData::Lift(inner) => format_type_short_inner(fcu, inner, depth + 1),
        TermData::ErrorResult { errors, result } => {
            let res = format_type_short_inner(fcu, result, depth + 1);
            let errs: Vec<String> = errors
                .iter()
                .map(|&e| format_type_short_inner(fcu, e, depth + 1))
                .collect();
            if errs.is_empty() {
                res
            } else if errs.len() == 1 {
                format!("!{} {res}", errs[0])
            } else {
                format!("![{}] {res}", errs.join(", "))
            }
        }
        TermData::DeferredErrorResult { result, .. } => {
            format!("!_ {}", format_type_short_inner(fcu, result, depth + 1))
        }
        TermData::Tuple(elems) => {
            let parts: Vec<String> = elems
                .iter()
                .map(|&e| format_type_short_inner(fcu, e, depth + 1))
                .collect();
            format!("Tuple<{}>", parts.join(", "))
        }
        TermData::Nominal { decl, args } => {
            let name = fcu
                .decls
                .meta(decl)
                .map(|m| fcu.pool.sym_str(m.name).to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Self".to_string());
            if args.is_empty() {
                name
            } else {
                let parts: Vec<String> = args
                    .iter()
                    .map(|&a| format_type_short_inner(fcu, a, depth + 1))
                    .collect();
                format!("{name}<{}>", parts.join(", "))
            }
        }
        TermData::NormalForm { head, args, .. } => {
            let name = fcu
                .decls
                .meta(head)
                .map(|m| fcu.pool.sym_str(m.name).to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "T".to_string());
            if args.is_empty() {
                name
            } else {
                let parts: Vec<String> = args
                    .iter()
                    .map(|&a| format_type_short_inner(fcu, a, depth + 1))
                    .collect();
                format!("{name}<{}>", parts.join(", "))
            }
        }
        TermData::RefinedCallback { base, .. } => format_type_short_inner(fcu, base, depth + 1),
        TermData::Rigid { decl, .. } => fcu
            .decls
            .meta(decl)
            .map(|m| fcu.pool.sym_str(m.name).to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "T".to_string()),
        _ => "_".to_string(),
    }
}

/// Issue #0413: returns `true` iff `ty` is statically proven to carry zero external
/// memory dependencies (concrete scalar primitive, bitvec, or optional/lifted wrapper
/// thereof, with an empty runtime environment). Abstract type variables, callbacks,
/// pointers, `str`, `MemoryView`, continuations, and opaque nominal types return `false`.
fn is_proven_noncarrying_scalar_type(fcu: &fcu::Fcu, ty: semantic_pool::TypeRef) -> bool {
    if !ty.env.is_empty() {
        return false;
    }
    let mut cur = ty.core;
    for _ in 0..32 {
        match fcu.pool.view(cur) {
            semantic_pool::TermData::Optional(inner) | semantic_pool::TermData::Lift(inner) => {
                cur = inner;
            }
            semantic_pool::TermData::Primitive(p) => {
                use semantic_pool::Primitive;
                return matches!(
                    p,
                    Primitive::Bool
                        | Primitive::Char
                        | Primitive::Integer
                        | Primitive::Float
                        | Primitive::Unit
                        | Primitive::Void
                        | Primitive::Never
                        | Primitive::Symbol
                        | Primitive::I8
                        | Primitive::I16
                        | Primitive::I32
                        | Primitive::I64
                        | Primitive::I128
                        | Primitive::U8
                        | Primitive::U16
                        | Primitive::U32
                        | Primitive::U64
                        | Primitive::U128
                        | Primitive::Isize
                        | Primitive::Usize
                        | Primitive::F16
                        | Primitive::Bf16
                        | Primitive::F32
                        | Primitive::F64
                        | Primitive::BitVec(_)
                );
            }
            _ => return false,
        }
    }
    false
}
