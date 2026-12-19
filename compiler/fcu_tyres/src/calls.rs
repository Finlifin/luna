//! Bidirectional call inference, cooperative sibling-argument lambda checking,
//! named/default/optional/implicit/quote/variadic parameter routing, and source-order
//! runtime evaluation plan construction (`docs/compilation/elaboration.md`,
//! `docs/functions/parameter-elaboration.md`, `AGENTS.md` §5).
//!
//! Key guarantees:
//! - Cooperative sibling-argument inference: `apply_first(|item| item + 1, 41i32)` checks
//!   `41i32` first to solve `T := i32`, then feeds `item: i32` into the earlier lambda body
//!   to solve `U := i32`, while preserving exact source evaluation order `[arg0, arg1]`!
//! - Runtime-dependent `quote .allocator: lift *A = DefaultAllocator.default` binding:
//!   default binds `RuntimeGlobal(DEFAULT_ALLOC)` (zero `RuntimeEnvId` overhead, zero `AllocErr`
//!   paradigm); custom `arena_ref` binds `TypeRef { core: Hole(0, Runtime), env: [Local(..)] }`,
//!   preserved intact through `freeze_type_ref`!
//! - Generic variadic collector routing: ZERO special-casing for `Tuple` or `meta.List<Type>`!

use fcu::{
    DeclId, GlobalRuntimeId, PerThread, RuntimeEnvId, Sort, SymId, TermId, TypeRef, UnitExecutor,
};
use semantic_pool::{InferTermId, InferenceArena, TermData, TermKey};
use smallvec::SmallVec;

use crate::capabilities::CapabilityEnv;
use crate::codec::ClauseItem;
use crate::error::{Budget, CallError, QueryPhase};
use crate::impl_select::ImplQueryContext;
use crate::obligations::{Obligation, ObligationQueue, SolveOutcome};
use crate::ptc_bridge::PtcOracle;
use crate::unify::{
    UnifyOptions, collect_unresolved_metas, freeze_type_ref, resolve_infer_term, unify_with_ptc,
};

// ── Clause & Parameter Specifications ───────────────────────────────────────

/// Kind of a clause (`where`) parameter on a callable declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClauseParamKind {
    /// Ordinary type or comptime value parameter (`where T`, `where N: usize`).
    Required,
    /// Optional clause parameter with default template (`where .A: Type = DefaultAllocator`).
    /// `default_template` may reference earlier clause params via `Bound(0, i)`.
    Optional { default_template: TermId },
    /// Runtime-dependent `quote` clause parameter (`quote .allocator: lift *A = DefaultAllocator.default`).
    QuoteRuntime {
        /// Optional default global singleton (e.g. `DefaultAllocator.default`).
        default_global: Option<GlobalRuntimeId>,
        /// Optional general default term template (may reference earlier clause params).
        default_template: Option<TermId>,
    },
}

/// Specification of one `where` / clause parameter in a callable's outer binder frame (`depth = 0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClauseParamSpec {
    pub name: SymId,
    pub sort: Sort,
    pub domain: TermId,
    pub kind: ClauseParamKind,
}

/// Role of one ordinary value parameter on a callable signature (`docs/functions/parameter-elaboration.md`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParamRole {
    /// Standard required positional parameter.
    Positional,
    /// Optional parameter with default value (`.name: T = default`).
    Optional { has_default: bool },
    /// `implicit name: T` (supplied explicitly via `.name = expr` or via protocol).
    Implicit,
    /// `lambda action: fn(...) -> ...` (priority target for trailing `post do`).
    Lambda,
    /// `quote param: lift *A` (runtime-dependent object identity parameter).
    Quote {
        default_global: Option<GlobalRuntimeId>,
    },
    /// Generic positional variadic collector `...items: C` (ZERO special-casing for `Tuple` or `meta.List`!).
    VariadicCollector { collector_ty_template: TermId },
    /// Extended named-property variadic collector `...props: C` (`ExtendedVariadicCollector`).
    ExtendedVariadicCollector { collector_ty_template: TermId },
}

/// Specification of one ordinary parameter of a callable signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallParamSpec {
    pub name: SymId,
    /// Parameter type template (may reference clause params at `Bound(0, i)`).
    pub ty_template: TermId,
    pub sort: Sort,
    pub role: ParamRole,
}

/// Complete callable scheme consumed by [`CallInferSession`].
#[derive(Clone, Debug)]
pub struct CallScheme {
    pub callee_decl: Option<DeclId>,
    pub clause_params: Vec<ClauseParamSpec>,
    pub value_params: Vec<CallParamSpec>,
    /// Return type template (may reference clause params at `Bound(0, i)`).
    pub return_ty_template: TermId,
    /// `requires` clauses on the callable (bound to `clause_params` at `depth = 0`).
    pub requirements: Vec<ClauseItem>,
    pub phase: QueryPhase,
}

// ── Call-Site Argument Descriptions ─────────────────────────────────────────

/// Explicit clause argument supplied at the call site (`foo<i32, .A = Arena>(...)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExplicitClauseArg {
    Positional(TypeRef),
    Named { name: SymId, value: TypeRef },
}

/// Shape of one value argument expression at the call site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallArgKind {
    /// Non-lambda expression whose type is already known (e.g. `41i32`, `produce()`).
    KnownType(TypeRef),
    /// Unannotated (or partially annotated) lambda `|item| item + 1` needing contextual parameter
    /// types from callee signature / sibling arguments!
    DeferredLambda {
        arity: usize,
        /// Optional explicit annotations on individual lambda params (`None` = infer from context!).
        param_annotations: SmallVec<[Option<TypeRef>; 4]>,
        /// Optional explicit return type annotation.
        return_annotation: Option<TypeRef>,
    },
    /// Spread packet `...packet` with statically known element types (if available).
    Spread { elements: SmallVec<[TypeRef; 4]> },
}

/// One source-ordered call-site value argument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallArg {
    /// Original 0-based source position (preserved in [`EvalPlanStep`]!).
    pub source_index: usize,
    pub passing: ArgPassing,
    pub kind: CallArgKind,
}

/// Syntactic passing form of a call-site argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgPassing {
    Positional,
    Named(SymId),
    PostDo,
    Spread,
}

// ── Parameter Routing & Source-Order Evaluation Plan ────────────────────────

/// How one value parameter slot receives its value at runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoutedParamSource {
    /// Supplied by a single source argument at `source_index`.
    Direct { source_index: usize },
    /// Collected into a generic variadic collector parameter from multiple source arguments
    /// (preserving source order).
    Collected {
        source_indices: SmallVec<[usize; 4]>,
    },
    /// Omitted optional parameter using its declared default.
    UseDefault,
    /// Omitted quote parameter bound to a canonical global runtime singleton.
    DefaultGlobalRuntime(GlobalRuntimeId),
}

/// One step in the source-order runtime evaluation plan (`docs/compilation/elaboration.md`).
///
/// Checking later arguments before earlier lambdas NEVER reorders this vector!
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvalPlanStep {
    pub source_index: usize,
    pub target_param: usize,
}

/// Result of routing call-site arguments onto `CallScheme::value_params`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallRoutingPlan {
    pub param_sources: Vec<RoutedParamSource>,
    /// Exact runtime evaluation order (strictly sorted by `source_index`).
    pub eval_order: Vec<EvalPlanStep>,
}

/// Route call-site value arguments onto `value_params` following `docs/functions/parameter-elaboration.md`:
/// 1. Named `.name = expr` arguments claim their exact parameter slot first (bypassing defaults /
///    supplying `implicit` or `quote` slots).
/// 2. Trailing `post do` claims the unique `ParamRole::Lambda` parameter (else the last anchored
///    non-implicit parameter); multiple `Lambda` params or already-supplied target is rejected!
/// 3. Remaining positional & spread arguments fill remaining positional / optional / quote /
///    generic variadic collector slots in order.
/// 4. `eval_order` strictly preserves source argument order!
pub fn route_call_arguments(
    params: &[CallParamSpec],
    args: &[CallArg],
) -> Result<CallRoutingPlan, CallError> {
    let mut assigned: Vec<Option<RoutedParamSource>> = vec![None; params.len()];
    let mut eval_order: Vec<EvalPlanStep> = Vec::with_capacity(args.len());

    // Identify extended named-property variadic collector slot (if any).
    let ext_variadic_slots: SmallVec<[usize; 2]> = params
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            matches!(p.role, ParamRole::ExtendedVariadicCollector { .. }).then_some(i)
        })
        .collect();
    let single_ext_variadic = if ext_variadic_slots.len() == 1 {
        Some(ext_variadic_slots[0])
    } else {
        None
    };
    let mut ext_collected_indices: SmallVec<[usize; 4]> = SmallVec::new();

    // 1. Named arguments claim their target parameter slots first; unmatched named arguments
    //    route to the unique `ExtendedVariadicCollector` slot if present.
    for arg in args {
        if let ArgPassing::Named(name) = arg.passing {
            if let Some(p_idx) = params.iter().position(|p| p.name == name) {
                if assigned[p_idx].is_some() {
                    return Err(CallError::DuplicateArg(name));
                }
                assigned[p_idx] = Some(RoutedParamSource::Direct {
                    source_index: arg.source_index,
                });
                eval_order.push(EvalPlanStep {
                    source_index: arg.source_index,
                    target_param: p_idx,
                });
            } else if let Some(ext_idx) = single_ext_variadic {
                ext_collected_indices.push(arg.source_index);
                eval_order.push(EvalPlanStep {
                    source_index: arg.source_index,
                    target_param: ext_idx,
                });
            } else if ext_variadic_slots.len() > 1 {
                return Err(CallError::AmbiguousVariadicTarget);
            } else {
                return Err(CallError::UnknownNamedArg(name));
            }
        }
    }
    if let Some(ext_idx) = single_ext_variadic
        && !ext_collected_indices.is_empty()
    {
        assigned[ext_idx] = Some(RoutedParamSource::Collected {
            source_indices: ext_collected_indices,
        });
    }

    // 2. Trailing `post do` routes to `ParamRole::Lambda` first, else last anchored parameter.
    for arg in args {
        if arg.passing == ArgPassing::PostDo {
            let lambda_targets: SmallVec<[usize; 2]> = params
                .iter()
                .enumerate()
                .filter_map(|(i, p)| matches!(p.role, ParamRole::Lambda).then_some(i))
                .collect();
            let target = if lambda_targets.len() > 1 {
                return Err(CallError::AmbiguousPostDoTarget);
            } else if lambda_targets.len() == 1 {
                lambda_targets[0]
            } else {
                // Fallback: last anchored non-implicit, non-variadic parameter.
                params
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, p)| {
                        !matches!(
                            p.role,
                            ParamRole::Implicit
                                | ParamRole::VariadicCollector { .. }
                                | ParamRole::ExtendedVariadicCollector { .. }
                        )
                    })
                    .map(|(i, _)| i)
                    .ok_or(CallError::NoPostDoTarget)?
            };
            if assigned[target].is_some() {
                return Err(CallError::PostDoAlreadySupplied(params[target].name));
            }
            assigned[target] = Some(RoutedParamSource::Direct {
                source_index: arg.source_index,
            });
            eval_order.push(EvalPlanStep {
                source_index: arg.source_index,
                target_param: target,
            });
        }
    }

    // Identify generic variadic collector slot (if any).
    let variadic_slots: SmallVec<[usize; 2]> = params
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            (matches!(p.role, ParamRole::VariadicCollector { .. }) && assigned[i].is_none())
                .then_some(i)
        })
        .collect();
    let single_variadic = if variadic_slots.len() == 1 {
        Some(variadic_slots[0])
    } else {
        None
    };

    // 3. Remaining positional & spread arguments.
    let positional_args: Vec<&CallArg> = args
        .iter()
        .filter(|a| matches!(a.passing, ArgPassing::Positional | ArgPassing::Spread))
        .collect();

    let mut pos_cursor = 0usize;
    let mut param_cursor = 0usize;
    let mut collected_indices: SmallVec<[usize; 4]> = SmallVec::new();

    while pos_cursor < positional_args.len() {
        // Advance past already-assigned, implicit, or extended-variadic params.
        while param_cursor < params.len()
            && (assigned[param_cursor].is_some()
                || matches!(
                    params[param_cursor].role,
                    ParamRole::Implicit | ParamRole::ExtendedVariadicCollector { .. }
                ))
        {
            param_cursor += 1;
        }

        if param_cursor >= params.len() {
            if variadic_slots.len() > 1 {
                return Err(CallError::AmbiguousVariadicTarget);
            }
            return Err(CallError::WrongArity {
                expected: params.len(),
                found: args.len(),
            });
        }

        if Some(param_cursor) == single_variadic {
            // Count how many required/unassigned anchored params follow the variadic collector.
            let trailing_required = params[(param_cursor + 1)..]
                .iter()
                .enumerate()
                .filter(|(offset, p)| {
                    assigned[param_cursor + 1 + offset].is_none()
                        && matches!(p.role, ParamRole::Positional | ParamRole::Lambda)
                })
                .count();
            let remaining_args = positional_args.len() - pos_cursor;
            if remaining_args < trailing_required {
                return Err(CallError::WrongArity {
                    expected: trailing_required,
                    found: remaining_args,
                });
            }
            let take_for_variadic = remaining_args - trailing_required;
            for _ in 0..take_for_variadic {
                let arg = positional_args[pos_cursor];
                collected_indices.push(arg.source_index);
                eval_order.push(EvalPlanStep {
                    source_index: arg.source_index,
                    target_param: param_cursor,
                });
                pos_cursor += 1;
            }
            assigned[param_cursor] = Some(RoutedParamSource::Collected {
                source_indices: collected_indices.clone(),
            });
            param_cursor += 1;
            continue;
        }

        let arg = positional_args[pos_cursor];
        assigned[param_cursor] = Some(RoutedParamSource::Direct {
            source_index: arg.source_index,
        });
        eval_order.push(EvalPlanStep {
            source_index: arg.source_index,
            target_param: param_cursor,
        });
        pos_cursor += 1;
        param_cursor += 1;
    }

    // 4. Finalize unsupplied slots (defaults, empty variadic collectors, or missing errors).
    let mut param_sources = Vec::with_capacity(params.len());
    for (i, slot) in assigned.into_iter().enumerate() {
        match slot {
            Some(src) => param_sources.push(src),
            None => match &params[i].role {
                ParamRole::Optional { has_default: true } => {
                    param_sources.push(RoutedParamSource::UseDefault);
                }
                ParamRole::Quote {
                    default_global: Some(g),
                } => {
                    param_sources.push(RoutedParamSource::DefaultGlobalRuntime(*g));
                }
                ParamRole::VariadicCollector { .. }
                | ParamRole::ExtendedVariadicCollector { .. } => {
                    param_sources.push(RoutedParamSource::Collected {
                        source_indices: SmallVec::new(),
                    });
                }
                ParamRole::Implicit => {
                    return Err(CallError::MissingImplicitArg(params[i].name));
                }
                _ => {
                    return Err(CallError::MissingRequiredArg(params[i].name));
                }
            },
        }
    }

    // Guarantee exact source order for runtime evaluation!
    eval_order.sort_by_key(|step| step.source_index);

    Ok(CallRoutingPlan {
        param_sources,
        eval_order,
    })
}

// ── Cooperative Bidirectional Call Inference Session ────────────────────────

/// Frozen, meta-free result of a completed bidirectional call inference session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedCall {
    /// Frozen clause arguments (type, comptime value, and `quote` runtime identity `TypeRef`s).
    pub clause_args: Vec<TypeRef>,
    /// Frozen instantiated value parameter types.
    pub param_types: Vec<TypeRef>,
    /// Frozen instantiated return type (preserving `RuntimeEnvId`!).
    pub return_type: TypeRef,
    /// Parameter routing and source-order runtime evaluation plan.
    pub routing: CallRoutingPlan,
    /// Contextual signatures inferred for any deferred lambda arguments `(source_index, fn_ty)`.
    pub checked_lambdas: Vec<(usize, TypeRef)>,
}

/// Callback signature used by [`infer_call`] to check a deferred lambda body once its parameter
/// types have been narrowed by callee signature / sibling arguments / expected return type.
///
/// Receives `(source_index, inferred_param_types, expected_return_hint)` and returns the checked
/// lambda return `TypeRef`.
pub trait LambdaChecker {
    fn check_lambda(
        &mut self,
        source_index: usize,
        param_types: &[Option<TypeRef>],
        return_hint: Option<TypeRef>,
    ) -> Result<TypeRef, CallError>;
}

/// Convenience no-op lambda checker for calls with no deferred lambda arguments.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoLambdaChecker;

impl LambdaChecker for NoLambdaChecker {
    fn check_lambda(
        &mut self,
        _source_index: usize,
        _param_types: &[Option<TypeRef>],
        _return_hint: Option<TypeRef>,
    ) -> Result<TypeRef, CallError> {
        Err(CallError::InvalidSignature)
    }
}

/// Closure adapter implementing [`LambdaChecker`].
pub struct FnLambdaChecker<F>(pub F);

impl<F> LambdaChecker for FnLambdaChecker<F>
where
    F: FnMut(usize, &[Option<TypeRef>], Option<TypeRef>) -> Result<TypeRef, CallError>,
{
    fn check_lambda(
        &mut self,
        source_index: usize,
        param_types: &[Option<TypeRef>],
        return_hint: Option<TypeRef>,
    ) -> Result<TypeRef, CallError> {
        (self.0)(source_index, param_types, return_hint)
    }
}

/// Run full cooperative bidirectional call inference over `InferenceArena<'bump>`:
/// 1. Route arguments onto `scheme.value_params` (preserving source evaluation order).
/// 2. Allocate fresh `MetaId`s for every clause parameter and apply explicit clause arguments.
/// 3. Connect `expected_return` (if provided) with `scheme.return_ty_template`.
/// 4. Pass 1: Unify all non-lambda concrete sibling arguments against their parameter templates
///    (so later args like `41i32` constrain `T := i32` before checking earlier lambdas!).
/// 5. Pass 2: Check all deferred lambda arguments cooperatively using the now-constrained
///    parameter types (iterating up to a fixpoint if lambdas constrain each other!), unifying
///    each lambda's checked return type back against the callee parameter template!
/// 6. Pass 3: Bind unsupplied optional clause defaults (e.g. `.A = DefaultAllocator`) and
///    unsupplied `quote` defaults (e.g. `quote .allocator = DefaultAllocator.default`).
/// 7. Pass 4: Enqueue and discharge all `requires` obligations via [`ObligationQueue`].
/// 8. Pass 5: Freeze all clause args, parameter types, and return type via [`freeze_type_ref`]
///    so ZERO active `MetaId`s escape into `SemanticPool`!
///
/// Atomic on error: rolls back `arena` cleanly via `InferenceCheckpoint` if any step fails!
#[allow(clippy::too_many_arguments)]
pub fn infer_call<'bump, E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    arena: &mut InferenceArena<'bump>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    scheme: &CallScheme,
    explicit_clause_args: &[ExplicitClauseArg],
    value_args: &[CallArg],
    expected_return: Option<TypeRef>,
    lambda_checker: &mut dyn LambdaChecker,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> Result<ResolvedCall, CallError> {
    let cp = arena.checkpoint();

    let res = infer_call_inner(
        pt,
        exec,
        arena,
        qctx,
        caps,
        scheme,
        explicit_clause_args,
        value_args,
        expected_return,
        lambda_checker,
        ptc,
        budget,
    );

    match res {
        Ok(resolved) => {
            arena.commit(cp);
            Ok(resolved)
        }
        Err(err) => {
            arena.rollback(cp);
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn infer_call_inner<'bump, E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    arena: &mut InferenceArena<'bump>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    scheme: &CallScheme,
    explicit_clause_args: &[ExplicitClauseArg],
    value_args: &[CallArg],
    expected_return: Option<TypeRef>,
    lambda_checker: &mut dyn LambdaChecker,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> Result<ResolvedCall, CallError> {
    // 1. Route value arguments first (preserves exact source evaluation order).
    let routing = route_call_arguments(&scheme.value_params, value_args)?;

    // 2. Allocate fresh MetaIds for all clause parameters.
    let mut clause_terms: SmallVec<[InferTermId; 8]> =
        SmallVec::with_capacity(scheme.clause_params.len());
    for cp_spec in &scheme.clause_params {
        let m = arena.fresh_meta(cp_spec.sort, false);
        clause_terms.push(arena.meta_term(m));
    }

    // Apply explicit clause arguments (positional or named `.A = Arena`, `.allocator = arena_ref`).
    let mut explicit_supplied = vec![false; scheme.clause_params.len()];
    let mut pos_clause_idx = 0usize;
    for arg in explicit_clause_args {
        match arg {
            ExplicitClauseArg::Positional(tr) => {
                while pos_clause_idx < scheme.clause_params.len()
                    && explicit_supplied[pos_clause_idx]
                {
                    pos_clause_idx += 1;
                }
                if pos_clause_idx >= scheme.clause_params.len() {
                    return Err(CallError::WrongTypeArgCount {
                        expected: scheme.clause_params.len(),
                        found: explicit_clause_args.len(),
                    });
                }
                let frozen_id = arena.frozen(*tr);
                unify_with_ptc(
                    arena,
                    &pt.fcu.pool,
                    pt.tid,
                    clause_terms[pos_clause_idx],
                    frozen_id,
                    ptc,
                    UnifyOptions::default(),
                    budget,
                )?;
                explicit_supplied[pos_clause_idx] = true;
                pos_clause_idx += 1;
            }
            ExplicitClauseArg::Named { name, value } => {
                let Some(idx) = scheme.clause_params.iter().position(|p| p.name == *name) else {
                    return Err(CallError::UnknownNamedArg(*name));
                };
                if explicit_supplied[idx] {
                    return Err(CallError::DuplicateArg(*name));
                }
                let frozen_id = arena.frozen(*value);
                unify_with_ptc(
                    arena,
                    &pt.fcu.pool,
                    pt.tid,
                    clause_terms[idx],
                    frozen_id,
                    ptc,
                    UnifyOptions::default(),
                    budget,
                )?;
                explicit_supplied[idx] = true;
            }
        }
    }

    // Build instantiated parameter and return InferTermIds.
    let mut param_infer_terms: SmallVec<[InferTermId; 8]> =
        SmallVec::with_capacity(scheme.value_params.len());
    for vp in &scheme.value_params {
        let t = if clause_terms.is_empty() {
            arena.frozen(TypeRef::from_closed(vp.ty_template))
        } else {
            arena.instantiate(vp.ty_template, RuntimeEnvId::EMPTY, &clause_terms)
        };
        param_infer_terms.push(t);
    }

    let ret_infer_term = if clause_terms.is_empty() {
        arena.frozen(TypeRef::from_closed(scheme.return_ty_template))
    } else {
        arena.instantiate(
            scheme.return_ty_template,
            RuntimeEnvId::EMPTY,
            &clause_terms,
        )
    };

    // 3. Connect outer expected return type (bidirectional top-down flow).
    if let Some(exp) = expected_return {
        let exp_id = arena.frozen(exp);
        unify_with_ptc(
            arena,
            &pt.fcu.pool,
            pt.tid,
            ret_infer_term,
            exp_id,
            ptc,
            UnifyOptions::default(),
            budget,
        )?;
    }

    // Helper to look up CallArg by source_index.
    let arg_by_src = |src_idx: usize| -> Option<&CallArg> {
        value_args.iter().find(|a| a.source_index == src_idx)
    };

    // 4. Pass 1: Unify all concrete / non-lambda sibling arguments FIRST!
    //    This allows later arguments (e.g. `41i32`) to determine `T := i32` before we check
    //    earlier deferred lambdas (`|item| item + 1`), without altering `routing.eval_order`!
    let mut deferred_lambdas: SmallVec<[(usize, usize); 4]> = SmallVec::new(); // (param_idx, source_index)

    for (p_idx, src) in routing.param_sources.iter().enumerate() {
        match src {
            RoutedParamSource::Direct { source_index } => {
                let Some(arg) = arg_by_src(*source_index) else {
                    continue;
                };
                match &arg.kind {
                    CallArgKind::KnownType(actual_ty) => {
                        let actual_id = arena.frozen(*actual_ty);
                        unify_with_ptc(
                            arena,
                            &pt.fcu.pool,
                            pt.tid,
                            param_infer_terms[p_idx],
                            actual_id,
                            ptc,
                            UnifyOptions::default(),
                            budget,
                        )?;
                    }
                    CallArgKind::DeferredLambda { .. } => {
                        deferred_lambdas.push((p_idx, *source_index));
                    }
                    CallArgKind::Spread { elements } => {
                        // Spread supplying a single parameter: unify tuple/collector elements generically.
                        if elements.len() == 1 {
                            let actual_id = arena.frozen(elements[0]);
                            unify_with_ptc(
                                arena,
                                &pt.fcu.pool,
                                pt.tid,
                                param_infer_terms[p_idx],
                                actual_id,
                                ptc,
                                UnifyOptions::default(),
                                budget,
                            )?;
                        }
                    }
                }
            }
            RoutedParamSource::Collected { source_indices } => {
                // Generic variadic collector routing: instantiate the collector's own declared
                // type template with the collected element types — ZERO `Tuple`/`meta.List` special-casing!
                let mut elem_types: SmallVec<[TermId; 8]> = SmallVec::new();
                for &src_idx in source_indices {
                    if let Some(arg) = arg_by_src(src_idx) {
                        match &arg.kind {
                            CallArgKind::KnownType(tr) => elem_types.push(tr.core),
                            CallArgKind::Spread { elements } => {
                                elem_types.extend(elements.iter().map(|tr| tr.core));
                            }
                            CallArgKind::DeferredLambda { .. } => {
                                deferred_lambdas.push((p_idx, src_idx));
                            }
                        }
                    }
                }
                if let ParamRole::VariadicCollector {
                    collector_ty_template,
                } = scheme.value_params[p_idx].role
                {
                    // If `collector_ty_template` is a `TermData::Tuple` or bare `Bound(0, k)`,
                    // unify collected element tuple cleanly without any hard-coded `Tuple` name!
                    if !elem_types.is_empty() {
                        let collected_ty = pt
                            .fcu
                            .pool
                            .intern_term(pt.tid, &TermKey::Tuple(&elem_types));
                        let collected_inf = arena.frozen(TypeRef::from_closed(collected_ty));
                        // Only unify if collector template expects a tuple or unconstrained meta.
                        let target_view = pt.fcu.pool.view(collector_ty_template);
                        if matches!(target_view, TermData::Tuple(_) | TermData::Bound { .. }) {
                            unify_with_ptc(
                                arena,
                                &pt.fcu.pool,
                                pt.tid,
                                param_infer_terms[p_idx],
                                collected_inf,
                                ptc,
                                UnifyOptions::default(),
                                budget,
                            )?;
                        }
                    }
                }
            }
            RoutedParamSource::UseDefault | RoutedParamSource::DefaultGlobalRuntime(_) => {}
        }
    }

    // 5. Pass 2: Check deferred lambdas cooperatively with their now-narrowed expected signatures!
    let mut checked_lambdas: Vec<(usize, TypeRef)> = Vec::with_capacity(deferred_lambdas.len());
    let mut lambda_done = vec![false; deferred_lambdas.len()];

    for _round in 0..=deferred_lambdas.len() {
        let mut any_checked = false;
        for (li, &(p_idx, src_idx)) in deferred_lambdas.iter().enumerate() {
            if lambda_done[li] {
                continue;
            }
            let Some(arg) = arg_by_src(src_idx) else {
                continue;
            };
            let CallArgKind::DeferredLambda {
                arity,
                ref param_annotations,
                return_annotation,
            } = arg.kind
            else {
                continue;
            };

            // Extract expected callable parameter types & return hint from `param_infer_terms[p_idx]`.
            let (expected_params, expected_ret_hint) = extract_callable_hints(
                arena,
                &pt.fcu.pool,
                pt.tid,
                param_infer_terms[p_idx],
                arity,
            );

            // Merge explicit lambda parameter annotations with inferred parameter types.
            let mut merged_params: SmallVec<[Option<TypeRef>; 4]> = SmallVec::with_capacity(arity);
            for k in 0..arity {
                let explicit = param_annotations.get(k).copied().flatten();
                let inferred = expected_params.get(k).copied().flatten();
                merged_params.push(explicit.or(inferred));
            }
            let merged_ret_hint = return_annotation.or(expected_ret_hint);

            // If we have enough parameter context (or it's the final round), check the lambda body!
            let all_params_known = merged_params.iter().all(|p| p.is_some());
            if !all_params_known && _round < deferred_lambdas.len() {
                continue;
            }

            let checked_ret =
                lambda_checker.check_lambda(src_idx, &merged_params, merged_ret_hint)?;

            // Build the lambda's function signature TypeRef and unify it with `param_infer_terms[p_idx]`
            // to propagate the lambda's return type (e.g. `U := i32`) back into the call!
            let mut fn_params: SmallVec<[semantic_pool::ParamSpec; 4]> =
                SmallVec::with_capacity(arity);
            for p_opt in &merged_params {
                let ty = p_opt.map(|tr| tr.core).unwrap_or(TermId::ANY_TYPE);
                fn_params.push(semantic_pool::ParamSpec {
                    ty,
                    sort: Sort::Type,
                });
            }
            let fn_core = pt.fcu.pool.intern_term(
                pt.tid,
                &TermKey::Function {
                    params: &fn_params,
                    result: checked_ret.core,
                },
            );
            let fn_tr = TypeRef::new(fn_core, checked_ret.env);
            let fn_inf = arena.frozen(fn_tr);
            unify_with_ptc(
                arena,
                &pt.fcu.pool,
                pt.tid,
                param_infer_terms[p_idx],
                fn_inf,
                ptc,
                UnifyOptions::default(),
                budget,
            )?;

            checked_lambdas.push((src_idx, fn_tr));
            lambda_done[li] = true;
            any_checked = true;
        }
        if !any_checked {
            break;
        }
    }

    // 6. Pass 3: Apply defaults for unsupplied optional clause params & `quote` runtime params
    //    (e.g. `.A: Type = DefaultAllocator`, `quote .allocator: lift *A = DefaultAllocator.default`).
    for (i, cp_spec) in scheme.clause_params.iter().enumerate() {
        let resolved = resolve_infer_term(arena, &pt.fcu.pool, clause_terms[i], 32);
        if !matches!(arena.term(resolved), semantic_pool::InferTerm::Meta(_)) {
            continue;
        }
        match cp_spec.kind {
            ClauseParamKind::Required => {}
            ClauseParamKind::Optional { default_template } => {
                let default_inf = if i == 0 {
                    arena.frozen(TypeRef::from_closed(default_template))
                } else {
                    arena.instantiate(default_template, RuntimeEnvId::EMPTY, &clause_terms[..i])
                };
                unify_with_ptc(
                    arena,
                    &pt.fcu.pool,
                    pt.tid,
                    clause_terms[i],
                    default_inf,
                    ptc,
                    UnifyOptions::default(),
                    budget,
                )?;
            }
            ClauseParamKind::QuoteRuntime {
                default_global,
                default_template,
            } => {
                if let Some(g) = default_global {
                    let g_term = pt.fcu.pool.intern_term(pt.tid, &TermKey::RuntimeGlobal(g));
                    let g_inf = arena.frozen(TypeRef::from_closed(g_term));
                    unify_with_ptc(
                        arena,
                        &pt.fcu.pool,
                        pt.tid,
                        clause_terms[i],
                        g_inf,
                        ptc,
                        UnifyOptions::default(),
                        budget,
                    )?;
                } else if let Some(tmpl) = default_template {
                    let def_inf = if i == 0 {
                        arena.frozen(TypeRef::from_closed(tmpl))
                    } else {
                        arena.instantiate(tmpl, RuntimeEnvId::EMPTY, &clause_terms[..i])
                    };
                    unify_with_ptc(
                        arena,
                        &pt.fcu.pool,
                        pt.tid,
                        clause_terms[i],
                        def_inf,
                        ptc,
                        UnifyOptions::default(),
                        budget,
                    )?;
                }
            }
        }
    }

    // 7. Pass 4: Enqueue and discharge all `requires` obligations via ObligationQueue.
    if !scheme.requirements.is_empty() {
        let mut queue = ObligationQueue::new();
        for req in &scheme.requirements {
            match req {
                ClauseItem::TraitArg(_) | ClauseItem::NotTraitBound { .. } => {}
                ClauseItem::TraitBound {
                    subject,
                    trait_id,
                    trait_args,
                } => {
                    let s_inf = if clause_terms.is_empty() {
                        arena.frozen(TypeRef::from_closed(*subject))
                    } else {
                        arena.instantiate(*subject, RuntimeEnvId::EMPTY, &clause_terms)
                    };
                    let mut a_infs = SmallVec::with_capacity(trait_args.len());
                    for &a in trait_args {
                        let a_inf = if clause_terms.is_empty() {
                            arena.frozen(TypeRef::from_closed(a))
                        } else {
                            arena.instantiate(a, RuntimeEnvId::EMPTY, &clause_terms)
                        };
                        a_infs.push(a_inf);
                    }
                    queue.push(Obligation::TraitBound {
                        subject: s_inf,
                        trait_id: *trait_id,
                        trait_args: a_infs,
                        phase: scheme.phase,
                    });
                }
                ClauseItem::TypeEq { left, right } => {
                    let l_inf = if clause_terms.is_empty() {
                        arena.frozen(TypeRef::from_closed(*left))
                    } else {
                        arena.instantiate(*left, RuntimeEnvId::EMPTY, &clause_terms)
                    };
                    let r_inf = if clause_terms.is_empty() {
                        arena.frozen(TypeRef::from_closed(*right))
                    } else {
                        arena.instantiate(*right, RuntimeEnvId::EMPTY, &clause_terms)
                    };
                    queue.push(Obligation::TypeEq {
                        left: l_inf,
                        right: r_inf,
                    });
                }
                ClauseItem::Subtype { sub, sup } => {
                    let s_inf = if clause_terms.is_empty() {
                        arena.frozen(TypeRef::from_closed(*sub))
                    } else {
                        arena.instantiate(*sub, RuntimeEnvId::EMPTY, &clause_terms)
                    };
                    let u_inf = if clause_terms.is_empty() {
                        arena.frozen(TypeRef::from_closed(*sup))
                    } else {
                        arena.instantiate(*sup, RuntimeEnvId::EMPTY, &clause_terms)
                    };
                    queue.push(Obligation::Subtype {
                        sub: s_inf,
                        sup: u_inf,
                    });
                }
                ClauseItem::TypeNeq { .. }
                | ClauseItem::ComptimePred { .. }
                | ClauseItem::TypePred { .. } => {}
            }
        }

        match queue.solve_fixpoint(pt, exec, arena, qctx, caps, ptc, budget) {
            SolveOutcome::AllSatisfied => {}
            SolveOutcome::Pending { blocked_on, .. } => {
                return Err(CallError::UnresolvedMetas(blocked_on));
            }
            SolveOutcome::Failed { error, .. } => match error {
                crate::obligations::ObligationError::TraitUnsatisfied { trait_id, subject } => {
                    return Err(CallError::CapabilityUnsatisfied { trait_id, subject });
                }
                crate::obligations::ObligationError::Unify(u) => return Err(CallError::Unify(u)),
                crate::obligations::ObligationError::BudgetExhausted => {
                    return Err(CallError::BudgetExhausted);
                }
                other => return Err(CallError::ObligationFailed(format!("{other:?}"))),
            },
            SolveOutcome::BudgetExhausted => return Err(CallError::BudgetExhausted),
        }
    }

    // 8. Pass 5: Static freeze barrier — ZERO active MetaIds may escape!
    let mut frozen_clause_args = Vec::with_capacity(clause_terms.len());
    for &ct in &clause_terms {
        match freeze_type_ref(arena, &pt.fcu.pool, pt.tid, ct) {
            Ok(tr) => frozen_clause_args.push(tr),
            Err(semantic_pool::InferenceError::Unresolved(_)) => {
                return Err(CallError::UnresolvedMetas(collect_unresolved_metas(
                    arena,
                    &pt.fcu.pool,
                    ct,
                )));
            }
            Err(e) => return Err(CallError::Inference(e)),
        }
    }

    let mut frozen_param_types = Vec::with_capacity(param_infer_terms.len());
    for &pt_id in &param_infer_terms {
        frozen_param_types.push(freeze_type_ref(arena, &pt.fcu.pool, pt.tid, pt_id)?);
    }

    let frozen_return = freeze_type_ref(arena, &pt.fcu.pool, pt.tid, ret_infer_term)?;

    Ok(ResolvedCall {
        clause_args: frozen_clause_args,
        param_types: frozen_param_types,
        return_type: frozen_return,
        routing,
        checked_lambdas,
    })
}

/// Extract partially resolved callable parameter types and return hint from an expected
/// callable `InferTermId` (handling `Function`, `PureFunction`, `UnsafeFunction`, `Closure`,
/// `ContextualClosure` wrapped in `Frozen` or `Instantiate`).
fn extract_callable_hints<'bump>(
    arena: &mut InferenceArena<'bump>,
    pool: &semantic_pool::SemanticPool,
    tid: fcu::ThreadId,
    target: InferTermId,
    arity: usize,
) -> (SmallVec<[Option<TypeRef>; 4]>, Option<TypeRef>) {
    let resolved = resolve_infer_term(arena, pool, target, 32);
    let mut param_hints: SmallVec<[Option<TypeRef>; 4]> = SmallVec::with_capacity(arity);
    param_hints.resize(arity, None);

    match arena.term(resolved) {
        semantic_pool::InferTerm::Frozen(tr) => {
            let fn_core = unwrap_callable_core(pool, tr.core);
            if let TermData::Function { params, result } = pool.view(fn_core) {
                for (i, p) in params.iter().enumerate().take(arity) {
                    param_hints[i] = Some(TypeRef::new(p.ty, tr.env));
                }
                return (param_hints, Some(TypeRef::new(result, tr.env)));
            }
            (param_hints, None)
        }
        semantic_pool::InferTerm::Instantiate {
            template,
            env,
            args,
        } => {
            let fn_core = unwrap_callable_core(pool, template);
            if let TermData::Function { params, result } = pool.view(fn_core) {
                // Inside `Function`, outer clause params are shifted to `depth = 1`!
                for (i, p) in params.iter().enumerate().take(arity) {
                    let shifted = semantic_pool::shift_bound(pool, tid, p.ty, -1, 1);
                    let p_inf = arena.instantiate(shifted, env, args);
                    if let Ok(tr) = freeze_type_ref(arena, pool, tid, p_inf) {
                        param_hints[i] = Some(tr);
                    }
                }
                let shifted_ret = semantic_pool::shift_bound(pool, tid, result, -1, 1);
                let r_inf = arena.instantiate(shifted_ret, env, args);
                let ret_hint = freeze_type_ref(arena, pool, tid, r_inf).ok();
                return (param_hints, ret_hint);
            }
            (param_hints, None)
        }
        semantic_pool::InferTerm::Meta(_) => (param_hints, None),
    }
}

fn unwrap_callable_core(pool: &semantic_pool::SemanticPool, mut core: TermId) -> TermId {
    for _ in 0..8 {
        match pool.view(core) {
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::RefinedCallback { base: inner, .. }
            | TermData::Closure {
                signature: inner, ..
            }
            | TermData::ContextualClosure {
                signature: inner, ..
            } => core = inner,
            _ => break,
        }
    }
    core
}
