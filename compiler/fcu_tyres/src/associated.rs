//! Associated type & associated value projection (`Self.Item`, `Self.as(Trait).Assoc`)
//! via `pt.ensure_trait_assoc(...)` with recursive normalization, cycle detection, and
//! full `RuntimeEnvId` preservation.
//!
//! Enforces `AGENTS.md` §5:
//! - NEVER unfolds `NormalForm` heads during projection or normalization.
//! - Preserves `TypeRef { core, env }` across projected equations.
//! - Records `Dependee::TraitAssoc(recipe_decl)` via `PerThread::ensure_trait_assoc`.

use fcu::{
    AssociatedRecipeData, DeclId, Dependee, ElabError, PerThread, TermId, TypeRef, UnitExecutor,
};
use semantic_pool::{BumpArena, InferenceArena, MetaId, TermData, TermKey, subst_term};
use smallvec::SmallVec;

use crate::capabilities::CapabilityEnv;
use crate::codec::decode_decl_slice;
use crate::error::{Budget, QueryPhase};
use crate::impl_select::{ImplQueryContext, ImplSelection, select_impl, select_impl_driving};
use crate::matching::{compute_structural_precision, type_head_key_of_term};
use crate::ptc_bridge::PtcOracle;

/// Query for projecting `subject.as(trait_id<trait_args>).member`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AssocQuery {
    pub subject: TypeRef,
    pub trait_id: DeclId,
    pub member: DeclId,
    pub trait_args: SmallVec<[TermId; 4]>,
    pub phase: QueryPhase,
}

impl AssocQuery {
    #[inline]
    pub fn new(
        subject: TypeRef,
        trait_id: DeclId,
        member: DeclId,
        trait_args: SmallVec<[TermId; 4]>,
        phase: QueryPhase,
    ) -> Self {
        Self {
            subject,
            trait_id,
            member,
            trait_args,
            phase,
        }
    }
}

/// Result of an associated type or associated value projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssocResolution {
    /// Projected cleanly to a canonical `TypeRef` via `impl_decl` (or a default/premise).
    Resolved {
        value: TypeRef,
        impl_decl: Option<DeclId>,
        subst_args: SmallVec<[TypeRef; 4]>,
    },
    /// Legal unreduced residual `AssociatedType` / `AssociatedValue` (e.g. rigid `T.as(Iter).Item`).
    Residual(TypeRef),
    /// Projection is pending unresolved inference metas.
    Pending(SmallVec<[MetaId; 4]>),
    /// Ambiguous impl selection (`COHERENCE_OVERLAP`).
    Ambiguous {
        trait_id: DeclId,
        candidates: SmallVec<[DeclId; 4]>,
    },
    /// Selected impl does not define `member` (or no matching impl exists for a concrete subject).
    NotFound,
    /// Cyclic associated type projection detected.
    Cycle,
    /// Deterministic fuel exhausted.
    BudgetExhausted,
    /// Single-flight elaboration error from `pt.ensure_trait_assoc(...)`.
    ElabError(ElabError),
}

/// Fetch `AssociatedRecipeData` for `recipe_decl`, driving single-flight `pt.ensure_trait_assoc`
/// when an executor is provided, or reading directly from `fcu.decls.assoc_recipes` while still
/// recording `Dependee::TraitAssoc(recipe_decl)` on `PerThread`.
fn fetch_assoc_recipe<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    recipe_decl: DeclId,
) -> Result<Option<AssociatedRecipeData>, ElabError> {
    pt.record_dep(Dependee::TraitAssoc(recipe_decl));
    if let Some(ex) = exec {
        let recipe = pt.ensure_trait_assoc(recipe_decl, ex)?;
        return Ok(Some(*recipe));
    }
    Ok(pt.fcu.decls.assoc_recipes.get(recipe_decl.0).copied())
}

/// Project an associated type (`Self.Item` / `Self.as(Trait).Item`) in one step.
pub fn project_associated_type<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    query: &AssocQuery,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> AssocResolution {
    project_associated_inner(pt, exec, qctx, caps, query, false, ptc, budget)
}

/// Project an associated constant/value (`Self.as(Trait).ASSOC_VAL`) in one step.
pub fn project_associated_value<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    query: &AssocQuery,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> AssocResolution {
    project_associated_inner(pt, exec, qctx, caps, query, true, ptc, budget)
}

/// Returns `true` if `root` contains any uninstantiated generic type/value parameter
/// (`TermData::Rigid` or `TermData::Bound`).
pub fn contains_symbolic_param(pool: &semantic_pool::SemanticPool, root: TermId) -> bool {
    fn rec(pool: &semantic_pool::SemanticPool, term: TermId, depth: u32) -> bool {
        if depth > 16 || term.is_preinterned() {
            return false;
        }
        match pool.view(term) {
            TermData::Rigid { .. } | TermData::Bound { .. } => true,
            TermData::Nominal { args, .. }
            | TermData::TraitObject { args, .. }
            | TermData::NormalForm { args, .. } => {
                args.into_iter().any(|a| rec(pool, a, depth + 1))
            }
            TermData::RefinedTrait { base, args, .. } => {
                rec(pool, base, depth + 1) || args.into_iter().any(|a| rec(pool, a, depth + 1))
            }
            TermData::RefinedCallback { base, .. } => rec(pool, base, depth + 1),
            TermData::Pointer(i)
            | TermData::Optional(i)
            | TermData::Lift(i)
            | TermData::ComptimeFunction(i)
            | TermData::UnsafeFunction(i)
            | TermData::PureFunction(i)
            | TermData::AbiFunction { inner: i, .. }
            | TermData::NormalFormFunction { inner: i, .. } => rec(pool, i, depth + 1),
            TermData::Tuple(es) => es.into_iter().any(|e| rec(pool, e, depth + 1)),
            TermData::Record(fs) => fs.into_iter().any(|(_, t)| rec(pool, t, depth + 1)),
            TermData::Function { params, result } => {
                rec(pool, result, depth + 1)
                    || params.into_iter().any(|p| rec(pool, p.ty, depth + 1))
            }
            TermData::ErrorResult { errors, result } => {
                rec(pool, result, depth + 1) || errors.into_iter().any(|e| rec(pool, e, depth + 1))
            }
            TermData::DeferredErrorResult { errors, result } => {
                rec(pool, errors, depth + 1) || rec(pool, result, depth + 1)
            }
            TermData::Computation { effects, result } => {
                rec(pool, result, depth + 1)
                    || effects
                        .into_iter()
                        .any(|ef| ef.args.into_iter().any(|a| rec(pool, a, depth + 1)))
            }
            TermData::FieldType { subject, field } => {
                rec(pool, subject, depth + 1) || rec(pool, field, depth + 1)
            }
            TermData::AssociatedType { subject, args, .. }
            | TermData::AssociatedValue { subject, args, .. } => {
                rec(pool, subject, depth + 1) || args.into_iter().any(|a| rec(pool, a, depth + 1))
            }
            _ => false,
        }
    }
    rec(pool, root, 0)
}

fn count_concrete_nodes(pool: &semantic_pool::SemanticPool, term: TermId, depth: u32) -> u32 {
    if depth > 16 || term == TermId::ANY_TYPE {
        return 0;
    }
    match pool.view(term) {
        TermData::Bound { .. } | TermData::Rigid { .. } | TermData::Hole { .. } => 0,
        TermData::Nominal { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::TraitObject { args, .. } => {
            1 + args
                .into_iter()
                .map(|a| count_concrete_nodes(pool, a, depth + 1))
                .sum::<u32>()
        }
        TermData::Pointer(i)
        | TermData::Optional(i)
        | TermData::Lift(i)
        | TermData::PureFunction(i)
        | TermData::UnsafeFunction(i)
        | TermData::ComptimeFunction(i)
        | TermData::AbiFunction { inner: i, .. }
        | TermData::NormalFormFunction { inner: i, .. } => {
            1 + count_concrete_nodes(pool, i, depth + 1)
        }
        TermData::Tuple(es) => {
            1 + es
                .into_iter()
                .map(|e| count_concrete_nodes(pool, e, depth + 1))
                .sum::<u32>()
        }
        TermData::Record(fs) => {
            1 + fs
                .into_iter()
                .map(|(_, t)| count_concrete_nodes(pool, t, depth + 1))
                .sum::<u32>()
        }
        TermData::ErrorResult { errors, result } => {
            1 + count_concrete_nodes(pool, result, depth + 1)
                + errors
                    .into_iter()
                    .map(|e| count_concrete_nodes(pool, e, depth + 1))
                    .sum::<u32>()
        }
        TermData::Function { params, result } => {
            1 + count_concrete_nodes(pool, result, depth + 1)
                + params
                    .into_iter()
                    .map(|p| count_concrete_nodes(pool, p.ty, depth + 1))
                    .sum::<u32>()
        }
        _ => 1,
    }
}

fn terms_may_unify_ignoring_binders(
    pool: &semantic_pool::SemanticPool,
    a: TermId,
    b: TermId,
    depth: u32,
) -> bool {
    if depth > 16 || a == b || a == TermId::ANY_TYPE || b == TermId::ANY_TYPE {
        return true;
    }
    match (pool.view(a), pool.view(b)) {
        (TermData::Bound { .. } | TermData::Rigid { .. } | TermData::Hole { .. }, _)
        | (_, TermData::Bound { .. } | TermData::Rigid { .. } | TermData::Hole { .. }) => true,
        (TermData::Nominal { decl: d1, args: a1 }, TermData::Nominal { decl: d2, args: a2 }) => {
            d1 == d2
                && a1.len() == a2.len()
                && a1
                    .into_iter()
                    .zip(a2)
                    .all(|(x, y)| terms_may_unify_ignoring_binders(pool, x, y, depth + 1))
        }
        (
            TermData::NormalForm {
                head: h1, args: a1, ..
            },
            TermData::NormalForm {
                head: h2, args: a2, ..
            },
        ) => {
            h1 == h2
                && a1.len() == a2.len()
                && a1
                    .into_iter()
                    .zip(a2)
                    .all(|(x, y)| terms_may_unify_ignoring_binders(pool, x, y, depth + 1))
        }
        (TermData::Pointer(x), TermData::Pointer(y))
        | (TermData::Optional(x), TermData::Optional(y))
        | (TermData::Lift(x), TermData::Lift(y)) => {
            terms_may_unify_ignoring_binders(pool, x, y, depth + 1)
        }
        (TermData::Tuple(xs), TermData::Tuple(ys)) => {
            xs.len() == ys.len()
                && xs
                    .into_iter()
                    .zip(ys)
                    .all(|(x, y)| terms_may_unify_ignoring_binders(pool, x, y, depth + 1))
        }
        (TermData::Primitive(p1), TermData::Primitive(p2)) => p1 == p2,
        _ => false,
    }
}

/// Structural specificity score `(uniform_depth, concrete_nodes)` for ordering specialization
/// candidates most-specific-first.
pub fn term_specificity_score(pool: &semantic_pool::SemanticPool, head: TermId) -> (u32, u32) {
    let mut budget = Budget::default();
    let depth = compute_structural_precision(pool, head, &mut budget)
        .map(|p| p.depth)
        .unwrap_or(0);
    (depth, count_concrete_nodes(pool, head, 0))
}

fn check_impl_overridable_in_bucket(
    fcu: &fcu::Fcu,
    subject: TermId,
    impl_decl: DeclId,
    hdr: &fcu::ImplHeaderData,
    bucket: &[DeclId],
) -> bool {
    let my_score = term_specificity_score(&fcu.pool, hdr.subject);
    for &other in bucket {
        if other == impl_decl || fcu.decls.is_negative_impl(other) {
            continue;
        }
        if let Some(other_hdr) = fcu.decls.impls.get(other.0)
            && other_hdr.named_impl.is_none()
            && other_hdr.phase == hdr.phase
            && terms_may_unify_ignoring_binders(&fcu.pool, other_hdr.subject, subject, 0)
            && term_specificity_score(&fcu.pool, other_hdr.subject) > my_score
        {
            return true;
        }
    }
    false
}

/// Returns `true` iff `impl_decl` selected for an uninstantiated generic `subject` can still be
/// overridden by a more specific specialization upon monomorphization
/// (`docs/traits/implementation-resolution.md:65` — *"比当前适用者更精确的候选仍未决时，不能提交当前候选"*).
pub fn is_impl_overridable_for_subject(
    fcu: &fcu::Fcu,
    trait_decl: DeclId,
    subject: TermId,
    impl_decl: DeclId,
) -> bool {
    if !contains_symbolic_param(&fcu.pool, subject) {
        return false;
    }
    let Some(hdr) = fcu.decls.impls.get(impl_decl.0) else {
        return false;
    };
    if hdr.named_impl.is_some() {
        return false;
    }
    // Any blanket `impl Trait for T` matching a symbolic/rigid subject is open to specialization.
    if matches!(fcu.pool.view(hdr.subject), TermData::Bound { .. }) {
        return true;
    }
    // Check if any more-specific specialization exists in the same head bucket.
    let head = fcu.canonicalize_type_head(type_head_key_of_term(&fcu.pool, hdr.subject));
    if head.kind != fcu::TypeHeadKind::Any {
        let mut bucket = fcu.impl_index.lookup_bucket(trait_decl, head);
        bucket.extend(fcu.hir.syntactic_impl_candidates(trait_decl, head));
        bucket.sort();
        bucket.dedup();
        return check_impl_overridable_in_bucket(fcu, subject, impl_decl, hdr, &bucket);
    }
    false
}

/// Demand-driven variant of [`is_impl_overridable_for_subject`] that ensures all syntactic
/// sibling impl headers in `(trait_decl, head)` are elaborated before testing specificity,
/// so declaration order (e.g. `impl OutTy for Wrap<u64>` written after `fn bad(w: Wrap<T>)`)
/// can never hide a specialization override (Issue 0138).
pub fn is_impl_overridable_for_subject_driving<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    trait_decl: DeclId,
    subject: TermId,
    impl_decl: DeclId,
) -> bool {
    if !contains_symbolic_param(&pt.fcu.pool, subject) {
        return false;
    }
    let hdr = match exec {
        Some(ex) => match pt.ensure_impl_header(impl_decl, ex) {
            Ok(h) => *h,
            Err(_) => return false,
        },
        None => match pt.fcu.decls.impls.get(impl_decl.0).copied() {
            Some(h) => h,
            None => return false,
        },
    };
    if hdr.named_impl.is_some() {
        return false;
    }
    if matches!(pt.fcu.pool.view(hdr.subject), TermData::Bound { .. }) {
        return true;
    }
    let head = pt
        .fcu
        .canonicalize_type_head(type_head_key_of_term(&pt.fcu.pool, hdr.subject));
    if head.kind != fcu::TypeHeadKind::Any {
        let mut bucket = pt.fcu.impl_index.lookup_bucket(trait_decl, head);
        bucket.extend(pt.fcu.hir.syntactic_impl_candidates(trait_decl, head));
        bucket.sort();
        bucket.dedup();
        if let Some(ex) = exec {
            for &other in &bucket {
                if other != impl_decl && pt.fcu.decls.impls.get(other.0).is_none() {
                    let _ = pt.ensure_impl_header(other, ex);
                }
            }
        }
        return check_impl_overridable_in_bucket(pt.fcu, subject, impl_decl, &hdr, &bucket);
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn project_associated_inner<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    query: &AssocQuery,
    is_value: bool,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> AssocResolution {
    if budget.charge(1).is_err() {
        return AssocResolution::BudgetExhausted;
    }

    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let subj_inf = arena.frozen(query.subject);
    let arg_infs: SmallVec<[_; 4]> = query
        .trait_args
        .iter()
        .map(|&a| arena.frozen(TypeRef::new(a, query.subject.env)))
        .collect();

    let sel = if let Some(ex) = exec {
        select_impl_driving(
            pt,
            ex,
            &mut arena,
            qctx,
            caps,
            query.trait_id,
            subj_inf,
            &arg_infs,
            query.phase,
            ptc,
            budget,
        )
    } else {
        select_impl(
            pt,
            &mut arena,
            qctx,
            caps,
            query.trait_id,
            subj_inf,
            &arg_infs,
            query.phase,
            ptc,
            budget,
        )
    };

    match sel {
        ImplSelection::Selected(selected) => {
            let Some(hdr) = pt.fcu.decls.impls.get(selected.impl_decl.0).copied() else {
                return AssocResolution::NotFound;
            };
            // Per `docs/traits/implementation-resolution.md:65` (Issue 0120 Defect C):
            // never prematurely reduce an associated type using an overridable blanket/generic
            // impl while `subject` is still symbolic/rigid — preserve the residual projection
            // until monomorphization!
            if is_impl_overridable_for_subject_driving(
                pt,
                exec,
                query.trait_id,
                query.subject.core,
                selected.impl_decl,
            ) {
                return AssocResolution::Residual(make_assoc_residual(pt, query, is_value));
            }
            let recipe_decls = decode_decl_slice(&pt.fcu.pool, hdr.assoc_recipes);
            for recipe_decl in recipe_decls {
                let recipe = match fetch_assoc_recipe(pt, exec, recipe_decl) {
                    Ok(Some(r)) => r,
                    Ok(None) => continue,
                    Err(e) => return AssocResolution::ElabError(e),
                };
                if recipe.member_decl == query.member {
                    let Some(eq_term) = recipe.equation_term.get() else {
                        // Recipe has only an un-evaluated initializer body (`init_body`).
                        return AssocResolution::Residual(make_assoc_residual(pt, query, is_value));
                    };
                    let core_args: SmallVec<[TermId; 4]> =
                        selected.subst_args.iter().map(|tr| tr.core).collect();
                    let projected_core = if core_args.is_empty() {
                        eq_term
                    } else {
                        subst_term(&pt.fcu.pool, pt.tid, eq_term, 0, &core_args)
                    };
                    // Preserve subject runtime env if any substitution arg or subject had one.
                    let projected_env = selected
                        .subst_args
                        .iter()
                        .find(|tr| tr.env != fcu::RuntimeEnvId::EMPTY)
                        .map(|tr| tr.env)
                        .unwrap_or(query.subject.env);
                    return AssocResolution::Resolved {
                        value: TypeRef::new(projected_core, projected_env),
                        impl_decl: Some(selected.impl_decl),
                        subst_args: selected.subst_args,
                    };
                }
            }
            AssocResolution::NotFound
        }
        ImplSelection::Pending { blocked_on, .. } => AssocResolution::Pending(blocked_on),
        ImplSelection::Ambiguous {
            trait_id,
            candidates,
            ..
        } => AssocResolution::Ambiguous {
            trait_id,
            candidates,
        },
        ImplSelection::Cycle => AssocResolution::Cycle,
        ImplSelection::BudgetExhausted => AssocResolution::BudgetExhausted,
        ImplSelection::ElabError(e) => AssocResolution::ElabError(e),
        ImplSelection::NotFound => {
            // If subject contains a rigid/bound generic parameter (e.g. `T.as(Iter).Item`),
            // retaining the canonical residual `AssociatedType` / `AssociatedValue` is legal!
            if contains_symbolic_param(&pt.fcu.pool, query.subject.core) {
                AssocResolution::Residual(make_assoc_residual(pt, query, is_value))
            } else {
                AssocResolution::NotFound
            }
        }
    }
}

fn make_assoc_residual(pt: &PerThread<'_>, query: &AssocQuery, is_value: bool) -> TypeRef {
    let core = if is_value {
        pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::AssociatedValue {
                interface: query.trait_id,
                member: query.member,
                subject: query.subject.core,
                args: &query.trait_args,
            },
        )
    } else {
        pt.fcu.pool.intern_term(
            pt.tid,
            &TermKey::AssociatedType {
                interface: query.trait_id,
                member: query.member,
                subject: query.subject.core,
                args: &query.trait_args,
            },
        )
    };
    TypeRef::new(core, query.subject.env)
}

/// Recursively normalize all `AssociatedType` / `AssociatedValue` projections inside `ty_ref`,
/// with cycle detection and metered fuel budget. NEVER unfolds `NormalForm` heads!
#[allow(clippy::too_many_arguments)]
pub fn normalize_associated_types<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    ty_ref: TypeRef,
    phase: QueryPhase,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> Result<TypeRef, AssocResolution> {
    let mut active: SmallVec<[AssocQuery; 8]> = SmallVec::new();
    normalize_inner(
        pt,
        exec,
        qctx,
        caps,
        ty_ref,
        phase,
        &mut active,
        0,
        ptc,
        budget,
    )
}

#[allow(clippy::too_many_arguments)]
fn normalize_inner<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    ty_ref: TypeRef,
    phase: QueryPhase,
    active: &mut SmallVec<[AssocQuery; 8]>,
    depth: usize,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> Result<TypeRef, AssocResolution> {
    if budget.tick(depth).is_err() {
        return Err(AssocResolution::BudgetExhausted);
    }

    match pt.fcu.pool.view(ty_ref.core) {
        TermData::AssociatedType {
            interface,
            member,
            subject,
            args,
        } => {
            let norm_subj = normalize_inner(
                pt,
                exec,
                qctx,
                caps,
                TypeRef::new(subject, ty_ref.env),
                phase,
                active,
                depth + 1,
                ptc,
                budget,
            )?;
            let mut norm_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
            for a in args {
                let na = normalize_inner(
                    pt,
                    exec,
                    qctx,
                    caps,
                    TypeRef::new(a, ty_ref.env),
                    phase,
                    active,
                    depth + 1,
                    ptc,
                    budget,
                )?;
                norm_args.push(na.core);
            }
            let query = AssocQuery {
                subject: norm_subj,
                trait_id: interface,
                member,
                trait_args: norm_args,
                phase,
            };
            if active.contains(&query) {
                return Err(AssocResolution::Cycle);
            }
            active.push(query.clone());
            let step = project_associated_type(pt, exec, qctx, caps, &query, ptc, budget);
            let res = match step {
                AssocResolution::Resolved { value, .. } => normalize_inner(
                    pt,
                    exec,
                    qctx,
                    caps,
                    value,
                    phase,
                    active,
                    depth + 1,
                    ptc,
                    budget,
                ),
                AssocResolution::Residual(r) => Ok(r),
                other => Err(other),
            };
            active.pop();
            res
        }

        TermData::AssociatedValue {
            interface,
            member,
            subject,
            args,
        } => {
            let norm_subj = normalize_inner(
                pt,
                exec,
                qctx,
                caps,
                TypeRef::new(subject, ty_ref.env),
                phase,
                active,
                depth + 1,
                ptc,
                budget,
            )?;
            let mut norm_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
            for a in args {
                let na = normalize_inner(
                    pt,
                    exec,
                    qctx,
                    caps,
                    TypeRef::new(a, ty_ref.env),
                    phase,
                    active,
                    depth + 1,
                    ptc,
                    budget,
                )?;
                norm_args.push(na.core);
            }
            let query = AssocQuery {
                subject: norm_subj,
                trait_id: interface,
                member,
                trait_args: norm_args,
                phase,
            };
            if active.contains(&query) {
                return Err(AssocResolution::Cycle);
            }
            active.push(query.clone());
            let step = project_associated_value(pt, exec, qctx, caps, &query, ptc, budget);
            let res = match step {
                AssocResolution::Resolved { value, .. } => normalize_inner(
                    pt,
                    exec,
                    qctx,
                    caps,
                    value,
                    phase,
                    active,
                    depth + 1,
                    ptc,
                    budget,
                ),
                AssocResolution::Residual(r) => Ok(r),
                other => Err(other),
            };
            active.pop();
            res
        }

        TermData::Optional(inner) => {
            let n = normalize_inner(
                pt,
                exec,
                qctx,
                caps,
                TypeRef::new(inner, ty_ref.env),
                phase,
                active,
                depth + 1,
                ptc,
                budget,
            )?;
            if n.core == inner && n.env == ty_ref.env {
                Ok(ty_ref)
            } else {
                Ok(TypeRef::new(
                    pt.fcu.pool.intern_term(pt.tid, &TermKey::Optional(n.core)),
                    n.env,
                ))
            }
        }

        TermData::Pointer(inner) => {
            let n = normalize_inner(
                pt,
                exec,
                qctx,
                caps,
                TypeRef::new(inner, ty_ref.env),
                phase,
                active,
                depth + 1,
                ptc,
                budget,
            )?;
            if n.core == inner && n.env == ty_ref.env {
                Ok(ty_ref)
            } else {
                Ok(TypeRef::new(
                    pt.fcu.pool.intern_term(pt.tid, &TermKey::Pointer(n.core)),
                    n.env,
                ))
            }
        }

        TermData::Nominal { decl, args } => {
            let mut new_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
            let mut changed = false;
            for a in args {
                let n = normalize_inner(
                    pt,
                    exec,
                    qctx,
                    caps,
                    TypeRef::new(a, ty_ref.env),
                    phase,
                    active,
                    depth + 1,
                    ptc,
                    budget,
                )?;
                if n.core != a {
                    changed = true;
                }
                new_args.push(n.core);
            }
            if !changed {
                Ok(ty_ref)
            } else {
                let core = pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::Nominal {
                        decl,
                        args: &new_args,
                    },
                );
                Ok(TypeRef::new(core, ty_ref.env))
            }
        }

        // NormalForm: normalize arguments ONLY, NEVER unfold head!
        TermData::NormalForm { head, sort, args } => {
            let mut new_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
            let mut changed = false;
            for a in args {
                let n = normalize_inner(
                    pt,
                    exec,
                    qctx,
                    caps,
                    TypeRef::new(a, ty_ref.env),
                    phase,
                    active,
                    depth + 1,
                    ptc,
                    budget,
                )?;
                if n.core != a {
                    changed = true;
                }
                new_args.push(n.core);
            }
            if !changed {
                Ok(ty_ref)
            } else {
                let core = pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::NormalForm {
                        head,
                        sort,
                        args: &new_args,
                    },
                );
                Ok(TypeRef::new(core, ty_ref.env))
            }
        }

        TermData::ErrorResult { result, errors } => {
            let norm_ok = normalize_inner(
                pt,
                exec,
                qctx,
                caps,
                TypeRef::new(result, ty_ref.env),
                phase,
                active,
                depth + 1,
                ptc,
                budget,
            )?;
            let mut new_errs: SmallVec<[TermId; 4]> = SmallVec::with_capacity(errors.len());
            let mut changed = norm_ok.core != result || norm_ok.env != ty_ref.env;
            for e in errors {
                let ne = normalize_inner(
                    pt,
                    exec,
                    qctx,
                    caps,
                    TypeRef::new(e, ty_ref.env),
                    phase,
                    active,
                    depth + 1,
                    ptc,
                    budget,
                )?;
                if ne.core != e {
                    changed = true;
                }
                new_errs.push(ne.core);
            }
            if !changed {
                Ok(ty_ref)
            } else {
                let core = pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::ErrorResult {
                        result: norm_ok.core,
                        errors: &new_errs,
                    },
                );
                Ok(TypeRef::new(core, norm_ok.env))
            }
        }

        TermData::DeferredErrorResult { result, errors } => {
            let norm_ok = normalize_inner(
                pt,
                exec,
                qctx,
                caps,
                TypeRef::new(result, ty_ref.env),
                phase,
                active,
                depth + 1,
                ptc,
                budget,
            )?;
            let norm_errs = normalize_inner(
                pt,
                exec,
                qctx,
                caps,
                TypeRef::new(errors, ty_ref.env),
                phase,
                active,
                depth + 1,
                ptc,
                budget,
            )?;
            if norm_ok.core == result && norm_ok.env == ty_ref.env && norm_errs.core == errors {
                Ok(ty_ref)
            } else {
                let core = pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::DeferredErrorResult {
                        result: norm_ok.core,
                        errors: norm_errs.core,
                    },
                );
                Ok(TypeRef::new(core, norm_ok.env))
            }
        }

        TermData::ValListConcat { ty, parts } => {
            let norm_ty = normalize_inner(
                pt,
                exec,
                qctx,
                caps,
                TypeRef::new(ty, ty_ref.env),
                phase,
                active,
                depth + 1,
                ptc,
                budget,
            )?;
            let mut new_parts: SmallVec<[TermId; 8]> = SmallVec::with_capacity(parts.len());
            let mut changed = norm_ty.core != ty;
            for p in parts {
                let np = normalize_inner(
                    pt,
                    exec,
                    qctx,
                    caps,
                    TypeRef::new(p, ty_ref.env),
                    phase,
                    active,
                    depth + 1,
                    ptc,
                    budget,
                )?;
                if np.core != p {
                    changed = true;
                }
                new_parts.push(np.core);
            }
            if !changed {
                Ok(ty_ref)
            } else {
                let core = pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::ValListConcat {
                        ty: norm_ty.core,
                        parts: &new_parts,
                    },
                );
                Ok(TypeRef::new(core, ty_ref.env))
            }
        }

        _ => Ok(ty_ref),
    }
}
