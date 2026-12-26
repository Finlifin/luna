//! Structural pattern matching (`match_impl_head`, `match_signature`), `TypeHeadKey` extraction,
//! and Flurry uniform-depth structural precision (`docs/traits/implementation-resolution.md`).
//!
//! Enforces `AGENTS.md` §5:
//! - ZERO special-casing for `Tuple` or `meta.List<Type>`: `NormalForm` heads stay generic
//!   (`TypeHeadKind::NormalForm`) and NEVER unfold.
//! - Repeated variables (`Pair<T, T>` vs `Pair<A, B>`) have identical structural precision (1).
//! - Structural matching runs inside isolated `InferenceCheckpoint` trials with `PtcOracle` fallback.

use fcu::{
    DeclId, RuntimeEnvId, Sort, SymId, TermId, ThreadId, TypeHeadKey, TypeHeadKind, TypeRef,
};
use semantic_pool::{InferTerm, InferTermId, InferenceArena, MetaId, SemanticPool, TermData};
use smallvec::SmallVec;

use crate::codec::ParamDecl;
use crate::error::{Budget, BudgetExhausted, UnifyError};
use crate::ptc_bridge::PtcOracle;
use crate::unify::{
    UnifyOptions, collect_unresolved_metas, freeze_type_ref, resolve_infer_term, unify_with_ptc,
};

// ── TypeHeadKey Extraction (O(1) SwissTable Secondary Key) ──────────────────

/// Extract the [`TypeHeadKey`] discriminant of a canonical [`TermId`] for O(1) SwissTable lookup
/// in `Fcu::impl_index` and `Fcu::inherent_index`.
///
/// Open / unresolved terms (`Bound`, `Rigid`, `Hole`, `AssociatedType`, `ComptimeCall`) map to
/// `TypeHeadKey::new(TypeHeadKind::Any, 0)` so callers know to consult compatible buckets.
pub fn type_head_key_of_term(pool: &SemanticPool, term: TermId) -> TypeHeadKey {
    match pool.view(term) {
        TermData::Nominal { decl, .. } => TypeHeadKey::nominal(decl),
        TermData::NormalForm { head, .. } => TypeHeadKey::normal_form(head),
        TermData::TraitObject { interface, .. } => TypeHeadKey::trait_object(interface),
        TermData::Primitive(p) => match p.fixed_id() {
            Some(id) => TypeHeadKey::primitive(id),
            None => match p {
                semantic_pool::Primitive::BitVec(_) => {
                    TypeHeadKey::new(TypeHeadKind::PrimitiveBitVec, 0)
                }
                _ => TypeHeadKey::new(TypeHeadKind::Any, 0),
            },
        },
        TermData::Pointer(_) => TypeHeadKey::pointer(),
        TermData::Optional(_) => TypeHeadKey::optional(),
        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. } => {
            TypeHeadKey::new(TypeHeadKind::ErrorResult, 0)
        }
        TermData::Computation { .. } => TypeHeadKey::new(TypeHeadKind::Computation, 0),
        TermData::Tuple(_) => TypeHeadKey::new(TypeHeadKind::Tuple, 0),
        TermData::Record(_) => TypeHeadKey::new(TypeHeadKind::Record, 0),
        TermData::Function { .. }
        | TermData::ComptimeFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::PureFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::NormalFormFunction { .. } => TypeHeadKey::new(TypeHeadKind::Function, 0),
        TermData::RefinedCallback { base, .. } => type_head_key_of_term(pool, base),
        TermData::Closure { .. } | TermData::ContextualClosure { .. } => {
            TypeHeadKey::new(TypeHeadKind::Closure, 0)
        }
        TermData::CodeExpr { .. } => TypeHeadKey::new(TypeHeadKind::CodeExpr, 0),
        TermData::CodePattern { .. } => TypeHeadKey::new(TypeHeadKind::CodePattern, 0),
        _ => TypeHeadKey::new(TypeHeadKind::Any, 0),
    }
}

/// Extract the [`TypeHeadKey`] of an [`InferTermId`] (following assigned metas).
/// Unresolved `Meta`s map to `TypeHeadKind::Any`.
pub fn type_head_key_of_infer(
    arena: &InferenceArena<'_>,
    pool: &SemanticPool,
    id: InferTermId,
) -> TypeHeadKey {
    let resolved = resolve_infer_term(arena, pool, id, 64);
    match arena.term(resolved) {
        InferTerm::Frozen(tr) => type_head_key_of_term(pool, tr.core),
        InferTerm::Meta(_) => TypeHeadKey::new(TypeHeadKind::Any, 0),
        InferTerm::Instantiate { template, .. } => type_head_key_of_term(pool, template),
    }
}

/// Returns true if `head` represents a builtin language type (eligible for the 6-builtin-package
/// impl exemption in `coherence::check_impl_ownership`).
#[inline]
pub fn is_builtin_type_head(pool: &SemanticPool, term: TermId) -> bool {
    matches!(
        pool.view(term),
        TermData::Primitive(_)
            | TermData::Pointer(_)
            | TermData::Optional(_)
            | TermData::ErrorResult { .. }
            | TermData::DeferredErrorResult { .. }
            | TermData::Computation { .. }
            | TermData::Tuple(_)
            | TermData::Record(_)
            | TermData::Function { .. }
            | TermData::ComptimeFunction(_)
            | TermData::UnsafeFunction(_)
            | TermData::PureFunction(_)
            | TermData::AbiFunction { .. }
            | TermData::NormalFormFunction { .. }
            | TermData::Closure { .. }
            | TermData::ContextualClosure { .. }
            | TermData::RefinedCallback { .. }
            | TermData::CodeExpr { .. }
            | TermData::CodePattern { .. }
            | TermData::Lift(_)
    )
}

// ── Uniform-Depth Structural Key & Precision (`implementation-resolution.md`) ─

/// Head constructor tag in a [`StructuralKey`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StructuralHead {
    Nominal(DeclId),
    NormalForm {
        head: DeclId,
        sort: Sort,
    },
    TraitObject(DeclId),
    Tuple,
    Record(SmallVec<[SymId; 4]>),
    Optional,
    Pointer,
    Lift,
    ComptimeFunction,
    NormalFormFunction(Option<u32>),
    UnsafeFunction,
    PureFunction,
    AbiFunction {
        abi: semantic_pool::AbiKind,
        variadic: bool,
    },
    Function(SmallVec<[Sort; 4]>),
    Closure,
    ContextualClosure,
    ErrorResult,
    Computation,
}

/// Uniform-depth cut of an implementation head (`◇` = `Wildcard`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StructuralKey {
    /// Wildcard slot `◇` (unknown parameter or cut boundary).
    Wildcard,
    /// Concrete leaf identity (`i32`, `bool`, concrete value, etc.).
    Leaf(TermId),
    /// Constructor node with uniformly cut children.
    Node(StructuralHead, Vec<StructuralKey>),
}

/// Structural precision metric per `docs/traits/implementation-resolution.md`:
/// - `T` -> `0` (`◇`)
/// - `Box<T>` -> `1` (`Box<◇>`)
/// - `Box<Pair<T, U>>` -> `2` (`Box<Pair<◇, ◇>>`)
/// - `Box<Pair<i32, u32>>` -> `3` (`Box<Pair<i32, u32>>`)
/// - `Pair<Box<T>, U>` -> `1` (`Pair<◇, ◇>`)
/// - `Pair<Box<T>, i32>` -> `2` (`Pair<Box<◇>, i32>`)
/// - `Pair<T, T>` and `Pair<A, B>` -> BOTH `1` (repeated vars NEVER increase precision!).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuralPrecision {
    pub depth: u32,
    pub key: StructuralKey,
}

/// Compute the Flurry uniform-depth structural precision and canonical [`StructuralKey`] for `head`.
pub fn compute_structural_precision(
    pool: &SemanticPool,
    head: TermId,
    budget: &mut Budget,
) -> Result<StructuralPrecision, BudgetExhausted> {
    let mut min_open: Option<u32> = None;
    let mut max_leaf: u32 = 0;
    measure_depths(pool, head, 0, &mut min_open, &mut max_leaf, budget)?;

    let depth = match min_open {
        Some(d) => d,
        None => max_leaf.saturating_add(1),
    };
    let key = cut_term(pool, head, depth, 0, budget)?;
    Ok(StructuralPrecision { depth, key })
}

/// Compute the Flurry uniform-depth structural precision over a **full trait impl head**
/// `(subject, trait_args...)` per `docs/traits/coherence.md#L50` &
/// `docs/traits/implementation-resolution.md#L63`.
///
/// - When `trait_args.is_empty()`, reduces identically to [`compute_structural_precision`].
/// - When `trait_args` is non-empty, treats the full relation `(subject, trait_args...)`
///   as a root constructor whose children are `subject` and every trait argument at
///   distance `1`:
///   - `impl Convert<T> for i32` -> open `T` at depth `1` -> precision `1`
///   - `impl Convert<i32> for i32` -> closed leaves at depth `1` -> precision `2`
///   - `impl Convert<i32> for T` vs `impl Convert<U> for i32` -> both precision `1` (`COHERENCE_OVERLAP`)
///   - `impl Convert<T> for T` vs `impl Convert<U> for T` -> both precision `1` (repeated var never increases precision)
pub fn compute_impl_head_precision(
    pool: &SemanticPool,
    subject: TermId,
    trait_args: &[TermId],
    budget: &mut Budget,
) -> Result<u32, BudgetExhausted> {
    if trait_args.is_empty() {
        return Ok(compute_structural_precision(pool, subject, budget)?.depth);
    }
    let mut min_open: Option<u32> = None;
    let mut max_leaf: u32 = 0;
    measure_depths(pool, subject, 1, &mut min_open, &mut max_leaf, budget)?;
    for &arg in trait_args {
        measure_depths(pool, arg, 1, &mut min_open, &mut max_leaf, budget)?;
    }
    Ok(match min_open {
        Some(d) => d,
        None => max_leaf.saturating_add(1),
    })
}

fn measure_depths(
    pool: &SemanticPool,
    term: TermId,
    dist: u32,
    min_open: &mut Option<u32>,
    max_leaf: &mut u32,
    budget: &mut Budget,
) -> Result<(), BudgetExhausted> {
    budget.tick(dist as usize)?;

    match pool.view(term) {
        // Open / unknown parameters stop uniform expansion at `dist`.
        TermData::Bound { .. }
        | TermData::Rigid { .. }
        | TermData::Hole { .. }
        | TermData::AssociatedType { .. }
        | TermData::AssociatedValue { .. }
        | TermData::AssociatedTypeCall { .. }
        | TermData::ComptimeCall { .. }
        | TermData::FieldType { .. }
        | TermData::VariantFieldType { .. } => {
            *min_open = Some(match *min_open {
                Some(prev) => prev.min(dist),
                None => dist,
            });
            Ok(())
        }

        // Concrete `BitVec<W>` is semantically a 1-arg constructor `BitVec` applied to leaf `W`
        // at distance `dist + 1`, so `BitVec<8>` (precision 2) strictly specializes generic
        // `BitVec<N>` (precision 1) just like `Array<u8, 8>` specializes `Array<u8, N>`.
        TermData::Primitive(semantic_pool::Primitive::BitVec(_)) => {
            *max_leaf = (*max_leaf).max(dist.saturating_add(1));
            Ok(())
        }

        // Concrete leaves record their distance from root.
        TermData::Primitive(_)
        | TermData::DomainMarker(_)
        | TermData::RuntimeGlobal(_)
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
        | TermData::ValSymbol(_)
        | TermData::ValStoreHandle { .. } => {
            *max_leaf = (*max_leaf).max(dist);
            Ok(())
        }

        // Nullary constructors are concrete leaves at `dist`.
        TermData::Nominal { ref args, .. }
        | TermData::TraitObject { ref args, .. }
        | TermData::NormalForm { ref args, .. }
        | TermData::Tuple(ref args)
        | TermData::ValTuple(ref args)
        | TermData::ClosureContextValue(ref args)
            if args.is_empty() =>
        {
            *max_leaf = (*max_leaf).max(dist);
            Ok(())
        }

        TermData::Nominal { args, .. }
        | TermData::TraitObject { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::Tuple(args)
        | TermData::ValTuple(args)
        | TermData::ClosureContextValue(args) => {
            for a in args {
                measure_depths(pool, a, dist + 1, min_open, max_leaf, budget)?;
            }
            Ok(())
        }

        TermData::Optional(a)
        | TermData::Pointer(a)
        | TermData::Lift(a)
        | TermData::ComptimeFunction(a)
        | TermData::UnsafeFunction(a)
        | TermData::PureFunction(a)
        | TermData::AbiFunction { inner: a, .. }
        | TermData::NormalFormFunction { inner: a, .. }
        | TermData::RuntimeField { base: a, .. } => {
            measure_depths(pool, a, dist + 1, min_open, max_leaf, budget)
        }

        TermData::Record(fields) | TermData::ValRecord(fields) => {
            if fields.is_empty() {
                *max_leaf = (*max_leaf).max(dist);
            } else {
                for (_, ty) in fields {
                    measure_depths(pool, ty, dist + 1, min_open, max_leaf, budget)?;
                }
            }
            Ok(())
        }

        TermData::Function { params, result } => {
            for p in params {
                measure_depths(pool, p.ty, dist + 1, min_open, max_leaf, budget)?;
            }
            measure_depths(pool, result, dist + 1, min_open, max_leaf, budget)
        }

        TermData::Closure {
            environment,
            signature,
        } => {
            for e in environment {
                measure_depths(pool, e, dist + 1, min_open, max_leaf, budget)?;
            }
            measure_depths(pool, signature, dist + 1, min_open, max_leaf, budget)
        }

        TermData::ContextualClosure { context, signature } => {
            measure_depths(pool, context, dist + 1, min_open, max_leaf, budget)?;
            measure_depths(pool, signature, dist + 1, min_open, max_leaf, budget)
        }

        TermData::ErrorResult { errors, result } => {
            for e in errors {
                measure_depths(pool, e, dist + 1, min_open, max_leaf, budget)?;
            }
            measure_depths(pool, result, dist + 1, min_open, max_leaf, budget)
        }

        TermData::Computation { effects, result } => {
            for op in effects {
                for a in op.args {
                    measure_depths(pool, a, dist + 1, min_open, max_leaf, budget)?;
                }
            }
            measure_depths(pool, result, dist + 1, min_open, max_leaf, budget)
        }

        _ => {
            *max_leaf = (*max_leaf).max(dist);
            Ok(())
        }
    }
}

fn cut_term(
    pool: &SemanticPool,
    term: TermId,
    remaining_depth: u32,
    rec_depth: usize,
    budget: &mut Budget,
) -> Result<StructuralKey, BudgetExhausted> {
    budget.tick(rec_depth)?;
    if remaining_depth == 0 {
        return Ok(StructuralKey::Wildcard);
    }

    match pool.view(term) {
        TermData::Bound { .. }
        | TermData::Rigid { .. }
        | TermData::Hole { .. }
        | TermData::AssociatedType { .. }
        | TermData::AssociatedValue { .. }
        | TermData::AssociatedTypeCall { .. }
        | TermData::ComptimeCall { .. }
        | TermData::FieldType { .. }
        | TermData::VariantFieldType { .. } => Ok(StructuralKey::Wildcard),

        TermData::Primitive(_)
        | TermData::DomainMarker(_)
        | TermData::RuntimeGlobal(_)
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
        | TermData::ValSymbol(_)
        | TermData::ValStoreHandle { .. } => Ok(StructuralKey::Leaf(term)),

        TermData::Nominal { decl, args } => {
            let children = cut_slice(pool, &args, remaining_depth - 1, rec_depth + 1, budget)?;
            Ok(StructuralKey::Node(StructuralHead::Nominal(decl), children))
        }
        TermData::TraitObject { interface, args } => {
            let children = cut_slice(pool, &args, remaining_depth - 1, rec_depth + 1, budget)?;
            Ok(StructuralKey::Node(
                StructuralHead::TraitObject(interface),
                children,
            ))
        }
        TermData::NormalForm { head, sort, args } => {
            let children = cut_slice(pool, &args, remaining_depth - 1, rec_depth + 1, budget)?;
            Ok(StructuralKey::Node(
                StructuralHead::NormalForm { head, sort },
                children,
            ))
        }
        TermData::Tuple(items) => {
            let children = cut_slice(pool, &items, remaining_depth - 1, rec_depth + 1, budget)?;
            Ok(StructuralKey::Node(StructuralHead::Tuple, children))
        }
        TermData::Optional(a) => Ok(StructuralKey::Node(
            StructuralHead::Optional,
            vec![cut_term(
                pool,
                a,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?],
        )),
        TermData::Pointer(a) => Ok(StructuralKey::Node(
            StructuralHead::Pointer,
            vec![cut_term(
                pool,
                a,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?],
        )),
        TermData::Lift(a) => Ok(StructuralKey::Node(
            StructuralHead::Lift,
            vec![cut_term(
                pool,
                a,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?],
        )),
        TermData::ComptimeFunction(a) => Ok(StructuralKey::Node(
            StructuralHead::ComptimeFunction,
            vec![cut_term(
                pool,
                a,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?],
        )),
        TermData::UnsafeFunction(a) => Ok(StructuralKey::Node(
            StructuralHead::UnsafeFunction,
            vec![cut_term(
                pool,
                a,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?],
        )),
        TermData::AbiFunction {
            abi,
            variadic,
            inner,
        } => Ok(StructuralKey::Node(
            StructuralHead::AbiFunction { abi, variadic },
            vec![cut_term(
                pool,
                inner,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?],
        )),
        TermData::PureFunction(a) => Ok(StructuralKey::Node(
            StructuralHead::PureFunction,
            vec![cut_term(
                pool,
                a,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?],
        )),
        TermData::NormalFormFunction {
            inner,
            collector_index,
        } => Ok(StructuralKey::Node(
            StructuralHead::NormalFormFunction(collector_index),
            vec![cut_term(
                pool,
                inner,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?],
        )),
        TermData::Record(fields) => {
            let names: SmallVec<[SymId; 4]> = fields.iter().map(|(n, _)| *n).collect();
            let mut children = Vec::with_capacity(fields.len());
            for (_, ty) in fields {
                children.push(cut_term(
                    pool,
                    ty,
                    remaining_depth - 1,
                    rec_depth + 1,
                    budget,
                )?);
            }
            Ok(StructuralKey::Node(StructuralHead::Record(names), children))
        }
        TermData::Function { params, result } => {
            let sorts: SmallVec<[Sort; 4]> = params.iter().map(|p| p.sort).collect();
            let mut children = Vec::with_capacity(params.len() + 1);
            for p in params {
                children.push(cut_term(
                    pool,
                    p.ty,
                    remaining_depth - 1,
                    rec_depth + 1,
                    budget,
                )?);
            }
            children.push(cut_term(
                pool,
                result,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?);
            Ok(StructuralKey::Node(
                StructuralHead::Function(sorts),
                children,
            ))
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            let mut children = cut_slice(
                pool,
                &environment,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?;
            children.push(cut_term(
                pool,
                signature,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?);
            Ok(StructuralKey::Node(StructuralHead::Closure, children))
        }
        TermData::ContextualClosure { context, signature } => Ok(StructuralKey::Node(
            StructuralHead::ContextualClosure,
            vec![
                cut_term(pool, context, remaining_depth - 1, rec_depth + 1, budget)?,
                cut_term(pool, signature, remaining_depth - 1, rec_depth + 1, budget)?,
            ],
        )),
        TermData::ErrorResult { errors, result } => {
            let mut children =
                cut_slice(pool, &errors, remaining_depth - 1, rec_depth + 1, budget)?;
            children.push(cut_term(
                pool,
                result,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?);
            Ok(StructuralKey::Node(StructuralHead::ErrorResult, children))
        }
        TermData::Computation { result, .. } => Ok(StructuralKey::Node(
            StructuralHead::Computation,
            vec![cut_term(
                pool,
                result,
                remaining_depth - 1,
                rec_depth + 1,
                budget,
            )?],
        )),
        _ => Ok(StructuralKey::Leaf(term)),
    }
}

fn cut_slice(
    pool: &SemanticPool,
    items: &[TermId],
    remaining_depth: u32,
    rec_depth: usize,
    budget: &mut Budget,
) -> Result<Vec<StructuralKey>, BudgetExhausted> {
    let mut out = Vec::with_capacity(items.len());
    for &item in items {
        out.push(cut_term(pool, item, remaining_depth, rec_depth, budget)?);
    }
    Ok(out)
}

// ── Impl Head Matching & Signature Matching ─────────────────────────────────

/// Result of attempting to match an implementation header against a trait query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadMatchResult {
    /// Head matched cleanly; `subst_args` holds the solved impl parameter arguments
    /// (length == `impl_type_params.len()`), and `precision` is the impl head's structural depth.
    Matched {
        subst_args: SmallVec<[TypeRef; 4]>,
        precision: u32,
    },
    /// Head is still pending because caller query metas are unresolved (e.g. `Sample<?M>` vs
    /// `impl Trait for Sample<i32>` — MUST NOT be excluded prematurely!).
    Pending {
        blocked_on: SmallVec<[MetaId; 4]>,
        precision: u32,
    },
    /// Head is provably incompatible with the query.
    Excluded(UnifyError),
}

/// Match an implementation header (`impl_type_params`, `impl_subject`, `impl_trait_args`)
/// against a query `(query_subject, query_trait_args)` inside an isolated `InferenceCheckpoint`
/// trial so caller inference state is NEVER mutated by speculative probing.
///
/// Key Flurry invariant (`candidate-solving.md`):
/// If `query_subject` contains an unresolved caller `MetaId` (e.g., `Sample<?M>`) and matching
/// `Sample<i32>` would have to constrain that caller `?M := i32`, this returns
/// `HeadMatchResult::Pending { blocked_on: [?M], precision }` instead of mutating `?M` or
/// falsely excluding `Sample<i32>`!
#[allow(clippy::too_many_arguments)]
pub fn match_impl_head<'bump>(
    arena: &mut InferenceArena<'bump>,
    pool: &SemanticPool,
    tid: ThreadId,
    impl_type_params: &[ParamDecl],
    impl_subject: TermId,
    impl_trait_args: &[TermId],
    query_subject: InferTermId,
    query_trait_args: &[InferTermId],
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> HeadMatchResult {
    let precision = match compute_impl_head_precision(pool, impl_subject, impl_trait_args, budget) {
        Ok(p) => p,
        Err(_) => return HeadMatchResult::Excluded(UnifyError::BudgetExhausted),
    };

    if impl_trait_args.len() != query_trait_args.len() {
        return HeadMatchResult::Excluded(UnifyError::Mismatch {
            left: TypeRef::from_closed(impl_subject),
            right: TypeRef::from_closed(TermId::UNIT),
        });
    }

    // Collect caller's unresolved metas BEFORE starting the isolated trial so we can detect
    // whether matching this impl head required constraining a caller meta!
    let mut caller_unresolved: SmallVec<[MetaId; 4]> =
        collect_unresolved_metas(arena, pool, query_subject);
    for &qa in query_trait_args {
        for m in collect_unresolved_metas(arena, pool, qa) {
            if !caller_unresolved.contains(&m) {
                caller_unresolved.push(m);
            }
        }
    }

    let cp = arena.checkpoint();

    // Allocate fresh metas for each of the impl's own type/value/runtime parameters.
    let mut impl_param_terms: SmallVec<[InferTermId; 4]> =
        SmallVec::with_capacity(impl_type_params.len());
    for p in impl_type_params {
        let m = arena.fresh_meta(p.sort, false);
        impl_param_terms.push(arena.meta_term(m));
    }

    let impl_subj_term = if impl_type_params.is_empty() {
        arena.frozen(TypeRef::from_closed(impl_subject))
    } else {
        arena.instantiate(impl_subject, RuntimeEnvId::EMPTY, &impl_param_terms)
    };

    // Unify impl subject against query subject.
    if let Err(err) = unify_with_ptc(
        arena,
        pool,
        tid,
        impl_subj_term,
        query_subject,
        ptc,
        UnifyOptions::default(),
        budget,
    ) {
        arena.rollback(cp);
        return HeadMatchResult::Excluded(err);
    }

    // Unify impl trait arguments against query trait arguments.
    for (&ita, &qta) in impl_trait_args.iter().zip(query_trait_args.iter()) {
        let impl_arg_term = if impl_type_params.is_empty() {
            arena.frozen(TypeRef::from_closed(ita))
        } else {
            arena.instantiate(ita, RuntimeEnvId::EMPTY, &impl_param_terms)
        };
        if let Err(err) = unify_with_ptc(
            arena,
            pool,
            tid,
            impl_arg_term,
            qta,
            ptc,
            UnifyOptions::default(),
            budget,
        ) {
            arena.rollback(cp);
            return HeadMatchResult::Excluded(err);
        }
    }

    // Check if any caller meta had to be assigned during this match!
    let mut constrained_caller_metas: SmallVec<[MetaId; 4]> = SmallVec::new();
    for &cm in &caller_unresolved {
        if arena.assigned(cm).is_some() {
            constrained_caller_metas.push(cm);
        }
    }

    if !constrained_caller_metas.is_empty() {
        // Matching this impl required narrowing caller unknowns (e.g., `Sample<?M>` matched
        // `Sample<i32>` by guessing `?M := i32`). Roll back and mark as Pending!
        arena.rollback(cp);
        return HeadMatchResult::Pending {
            blocked_on: constrained_caller_metas,
            precision,
        };
    }

    // Freeze solved impl parameter substitutions.
    let mut subst_args: SmallVec<[TypeRef; 4]> = SmallVec::with_capacity(impl_param_terms.len());
    let mut pending_metas: SmallVec<[MetaId; 4]> = SmallVec::new();
    for &pt in &impl_param_terms {
        match freeze_type_ref(arena, pool, tid, pt) {
            Ok(tr) => subst_args.push(tr),
            Err(semantic_pool::InferenceError::Unresolved(m)) => {
                // If an impl param is still constrained only by a caller unresolved meta, collect it.
                let blockers = collect_unresolved_metas(arena, pool, pt);
                for b in blockers {
                    if caller_unresolved.contains(&b) && !pending_metas.contains(&b) {
                        pending_metas.push(b);
                    }
                }
                if pending_metas.is_empty() {
                    pending_metas.push(m);
                }
            }
            Err(e) => {
                arena.rollback(cp);
                return HeadMatchResult::Excluded(UnifyError::Inference(e));
            }
        }
    }

    // Always roll back the trial checkpoint so matching is side-effect free!
    arena.rollback(cp);

    if !pending_metas.is_empty() {
        return HeadMatchResult::Pending {
            blocked_on: pending_metas,
            precision,
        };
    }

    HeadMatchResult::Matched {
        subst_args,
        precision,
    }
}

/// Match an expected callable/value signature template (possibly containing `Bound(0, i)` slots
/// bound to `clause_metas`) against an actual [`InferTermId`], updating `arena` on success or
/// rolling back cleanly on failure.
#[allow(clippy::too_many_arguments)]
pub fn match_signature<'bump>(
    arena: &mut InferenceArena<'bump>,
    pool: &SemanticPool,
    tid: ThreadId,
    expected_template: TermId,
    expected_env: RuntimeEnvId,
    clause_args: &[InferTermId],
    actual: InferTermId,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> Result<(), UnifyError> {
    let expected_term = if clause_args.is_empty() {
        arena.frozen(TypeRef::new(expected_template, expected_env))
    } else {
        arena.instantiate(expected_template, expected_env, clause_args)
    };
    unify_with_ptc(
        arena,
        pool,
        tid,
        expected_term,
        actual,
        ptc,
        UnifyOptions::default(),
        budget,
    )
}
