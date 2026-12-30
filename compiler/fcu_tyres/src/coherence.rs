//! Coherence checking, overlap detection (`COHERENCE_OVERLAP`), orphan ownership rules,
//! and 6-builtin-package impl exemption (`AGENTS.md` §3).
//!
//! Key guarantees:
//! - Builtin packages (`PackageFlags::BUILTIN_IMPL_EXEMPT`: `builtin`, `meta`, `build`, `attrs`,
//!   `std`, `verification`) may implement traits and inherent methods for compiler builtin types
//!   without orphan violations. User packages do NOT receive this exemption.
//! - Builtin exemption NEVER exempts duplicate or overlapping implementations!
//! - Two implementations with equal structural precision that unify (e.g., `Pair<T, T>` and
//!   `Pair<A, B>`, both precision 1) are rejected with `COHERENCE_OVERLAP`.
//! - Two implementations with strictly ordered structural precision (e.g., `Sample<i32>` precision 2
//!   vs `Sample<T>` precision 1) are legal Flurry specializations.
//! - Runtime and comptime phases (`ImplPhase::Runtime` vs `ImplPhase::Comptime`) of a trait share
//!   the same implementation world, structural precision order, and overlap coherence check:
//!   equal-precision overlap across phases is legal ONLY when both impls share the exact same
//!   normalized head and applicability conditions as complementary phase parts.

use fcu::{DeclFlags, DeclId, Fcu, ModuleId, PackageId, RuntimeEnvId, TermId, ThreadId, TypeRef};
use semantic_pool::{
    BumpArena, InferTerm, InferTermId, InferenceArena, MetaId, SemanticPool, TermData, subst_term,
};
use smallvec::SmallVec;

use crate::codec::{
    ClauseItem, DecodedImplClauses, ParamDecl, decode_impl_clauses, decode_param_decls,
};
use crate::error::{Budget, COHERENCE_OVERLAP_CODE, CoherenceConflict, OwnershipError, QueryPhase};
use crate::matching::{compute_impl_head_precision, is_builtin_type_head, type_head_key_of_term};
use crate::ptc_bridge::PtcOracle;
use crate::unify::{UnifyOptions, freeze_type_ref, unify_with_ptc};

/// Successful ownership justification for an `impl` or inherent `impl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnershipResult {
    /// The implemented trait is declared in the impl's own package.
    LocalTrait(DeclId),
    /// A covered nominal or trait-object type in the subject/args is declared in the impl's package.
    LocalNominal(DeclId),
    /// A normal-form type head is declared in the impl's package.
    LocalNormalForm(DeclId),
    /// One of the 6 builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`)
    /// implementing on a compiler builtin type (`PackageFlags::BUILTIN_IMPL_EXEMPT`).
    BuiltinExempt(PackageId),
}

/// Returns true if `pkg` is one of the 6 builtin packages granted builtin-type `impl` exemption.
#[inline]
pub fn is_builtin_impl_exempt_pkg(fcu: &Fcu, pkg: PackageId) -> bool {
    fcu.packages.is_builtin_impl_exempt(pkg)
        || fcu.protocols.builtin_implementation_packages.contains(&pkg)
}

/// Returns true if `term` refers to a compiler builtin type (primitive, pointer, optional, tuple,
/// function, error result, computation, closure, record, code type, or a builtin-owned nominal/NF).
pub fn is_builtin_target_type(fcu: &Fcu, term: TermId) -> bool {
    if is_builtin_type_head(&fcu.pool, term) {
        return true;
    }
    match fcu.pool.view(term) {
        TermData::Nominal { decl, .. } | TermData::NormalForm { head: decl, .. } => fcu
            .decls
            .meta(decl)
            .map(|m| is_builtin_impl_exempt_pkg(fcu, m.pkg))
            .unwrap_or(false),
        _ => false,
    }
}

/// Reject closure types (`%c T` / `Closure`) as the subject of user `impl` or `derive`
/// declarations (`docs/type/qualified-types/closure-type.md` & `implementation-resolution.md`).
///
/// Builtin-exempt packages retain internal capability wiring on closure types.
#[inline]
pub fn check_closure_subject(
    fcu: &Fcu,
    impl_pkg: PackageId,
    subject: TermId,
) -> Result<(), OwnershipError> {
    if !is_builtin_impl_exempt_pkg(fcu, impl_pkg)
        && matches!(
            fcu.pool.view(subject),
            TermData::Closure { .. } | TermData::ContextualClosure { .. }
        )
    {
        return Err(OwnershipError::ClosureSubjectForbidden { impl_pkg });
    }
    Ok(())
}

/// Check orphan / ownership rules for a trait implementation `impl Trait<trait_args> for subject`.
pub fn check_impl_ownership(
    fcu: &Fcu,
    impl_decl: DeclId,
    trait_id: DeclId,
    subject: TermId,
    trait_args: &[TermId],
) -> Result<OwnershipResult, OwnershipError> {
    let Some(impl_meta) = fcu.decls.meta(impl_decl) else {
        return Err(OwnershipError::OrphanViolation {
            impl_pkg: PackageId(0),
            trait_id,
            subject_head: type_head_key_of_term(&fcu.pool, subject),
        });
    };
    let impl_pkg = impl_meta.pkg;

    // 0. Closure types cannot be the subject of user `impl` declarations
    //    (`docs/type/qualified-types/closure-type.md` & `implementation-resolution.md`).
    check_closure_subject(fcu, impl_pkg, subject)?;

    // 1. Local trait always authorizes the implementation.
    if let Some(trait_meta) = fcu.decls.meta(trait_id) {
        if trait_meta.pkg == impl_pkg {
            return Ok(OwnershipResult::LocalTrait(trait_id));
        }
    }

    // 2. Six builtin packages (`PackageFlags::BUILTIN_IMPL_EXEMPT`) may implement any trait
    //    for compiler builtin types without orphan restriction (`AGENTS.md` §3).
    if is_builtin_impl_exempt_pkg(fcu, impl_pkg) && is_builtin_target_type(fcu, subject) {
        return Ok(OwnershipResult::BuiltinExempt(impl_pkg));
    }

    // 3. Otherwise, search subject (then trait arguments) in preorder before any uncovered open param.
    for &root in std::iter::once(&subject).chain(trait_args.iter()) {
        match find_local_identity(fcu, root, impl_pkg)? {
            Some(found) => return Ok(found),
            None => {}
        }
    }

    Err(OwnershipError::OrphanViolation {
        impl_pkg,
        trait_id,
        subject_head: type_head_key_of_term(&fcu.pool, subject),
    })
}

/// Check ownership for an inherent `impl subject { ... }`.
///
/// Inherent impls require the subject's own head to belong to the impl's package, unless the
/// impl's package is one of the 6 builtin exempt packages implementing on a builtin type.
/// Blanket inherent impls (`impl T where T`) are always rejected.
pub fn check_inherent_ownership(
    fcu: &Fcu,
    impl_decl: DeclId,
    subject: TermId,
) -> Result<OwnershipResult, OwnershipError> {
    let Some(impl_meta) = fcu.decls.meta(impl_decl) else {
        return Err(OwnershipError::InherentRequiresLocalHead {
            impl_pkg: PackageId(0),
            subject_head: type_head_key_of_term(&fcu.pool, subject),
        });
    };
    let impl_pkg = impl_meta.pkg;

    check_closure_subject(fcu, impl_pkg, subject)?;

    if is_builtin_impl_exempt_pkg(fcu, impl_pkg) && is_builtin_target_type(fcu, subject) {
        return Ok(OwnershipResult::BuiltinExempt(impl_pkg));
    }

    match fcu.pool.view(subject) {
        TermData::Nominal { decl, .. } => {
            if fcu.decls.meta(decl).is_some_and(|m| m.pkg == impl_pkg) {
                return Ok(OwnershipResult::LocalNominal(decl));
            }
        }
        TermData::TraitObject { interface, .. } => {
            if fcu.decls.meta(interface).is_some_and(|m| m.pkg == impl_pkg) {
                return Ok(OwnershipResult::LocalNominal(interface));
            }
        }
        TermData::NormalForm {
            head,
            sort: semantic_pool::Sort::Type,
            ..
        } => {
            if fcu.decls.meta(head).is_some_and(|m| m.pkg == impl_pkg) {
                return Ok(OwnershipResult::LocalNormalForm(head));
            }
        }
        _ => {}
    }

    Err(OwnershipError::InherentRequiresLocalHead {
        impl_pkg,
        subject_head: type_head_key_of_term(&fcu.pool, subject),
    })
}

impl OwnershipResult {
    /// The first covered local identity may occur in an explicit trait
    /// argument, even when the subject contains no local declaration.
    pub fn check_locality(
        self,
        fcu: &Fcu,
        impl_decl: DeclId,
        trait_id: DeclId,
        subject: TermId,
    ) -> Result<(), OwnershipError> {
        let anchor = match self {
            Self::LocalNominal(anchor) | Self::LocalNormalForm(anchor) => Some(anchor),
            Self::BuiltinExempt(_) => return Ok(()),
            Self::LocalTrait(_) => None,
        };
        check_impl_subtree(fcu, impl_decl, trait_id, subject, anchor)
    }
}

/// Check non-root module-subtree locality for anonymous `impl` blocks (`02-fcu-and-concurrency.md` §2.2.3).
///
/// Named `impl:name` blocks, block-local impls (`IS_LOCAL_IMPL`), and builtin-exempt packages on
/// builtin types bypass this check. Package root modules (`lib.fl` / `main.fl`) do NOT diffuse
/// downward to submodules (`docs/compilation/incremental-architecture.md`).
pub fn check_anonymous_subtree_locality(
    fcu: &Fcu,
    impl_decl: DeclId,
    trait_id: DeclId,
    subject: TermId,
) -> Result<(), OwnershipError> {
    check_impl_subtree(fcu, impl_decl, trait_id, subject, None)
}

fn check_impl_subtree(
    fcu: &Fcu,
    impl_decl: DeclId,
    trait_id: DeclId,
    subject: TermId,
    anchor: Option<DeclId>,
) -> Result<(), OwnershipError> {
    let Some(impl_meta) = fcu.decls.meta(impl_decl) else {
        return Ok(());
    };
    if impl_meta.flags.contains(DeclFlags::NAMED_IMPL)
        || impl_meta.flags.contains(DeclFlags::IS_LOCAL_IMPL)
    {
        return Ok(());
    }
    if is_builtin_impl_exempt_pkg(fcu, impl_meta.pkg) && is_builtin_target_type(fcu, subject) {
        return Ok(());
    }

    let within = |id: DeclId| {
        fcu.decls.meta(id).is_some_and(|m| {
            m.pkg == impl_meta.pkg && is_in_module_subtree(fcu, impl_meta.module, m.module)
        })
    };
    if trait_id != DeclId(u32::MAX) && within(trait_id) {
        return Ok(());
    }

    // A local trait authorizes the package independently of the subject.
    // Its impl can also reside under the local subject's defining module.
    let local = anchor.or_else(|| match find_local_identity(fcu, subject, impl_meta.pkg) {
        Ok(Some(
            OwnershipResult::LocalNominal(d)
            | OwnershipResult::LocalNormalForm(d)
            | OwnershipResult::LocalTrait(d),
        )) => Some(d),
        _ => None,
    });
    if local.is_some_and(within) {
        return Ok(());
    }
    Err(OwnershipError::AnonymousImplOutsideSubtree { impl_decl })
}

fn is_in_module_subtree(fcu: &Fcu, candidate: ModuleId, anchor: ModuleId) -> bool {
    if candidate == anchor {
        return true;
    }
    // Package root modules (`lib.fl` / `main.fl`) do NOT diffuse downward into submodules.
    if fcu.modules.is_pkg_root(anchor) {
        return false;
    }
    let mut cur = fcu.modules.parent(candidate);
    for _ in 0..256 {
        let Some(m) = cur else { break };
        if m == anchor {
            return true;
        }
        cur = fcu.modules.parent(m);
    }
    false
}

fn find_local_identity(
    fcu: &Fcu,
    root: TermId,
    impl_pkg: PackageId,
) -> Result<Option<OwnershipResult>, OwnershipError> {
    let mut stack: SmallVec<[TermId; 16]> = SmallVec::new();
    stack.push(root);
    let mut steps = 0usize;

    while let Some(term) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            break;
        }
        match fcu.pool.view(term) {
            // Uncovered open parameters or undetermined structures before a local nominal
            // identity immediately fail the ordered local identity rule (`docs/traits/coherence.md`).
            TermData::Bound { .. }
            | TermData::Rigid { .. }
            | TermData::Hole { .. }
            | TermData::AssociatedType { .. }
            | TermData::AssociatedValue { .. }
            | TermData::AssociatedTypeCall { .. }
            | TermData::ComptimeCall { .. }
            | TermData::FieldType { .. }
            | TermData::VariantFieldType { .. } => {
                return Err(OwnershipError::OpenBeforeLocalIdentity { impl_pkg });
            }
            TermData::Nominal { decl, args } => {
                if fcu.decls.meta(decl).is_some_and(|m| m.pkg == impl_pkg) {
                    return Ok(Some(OwnershipResult::LocalNominal(decl)));
                }
                for a in args.into_iter().rev() {
                    stack.push(a);
                }
            }
            TermData::TraitObject { interface, args } => {
                if fcu.decls.meta(interface).is_some_and(|m| m.pkg == impl_pkg) {
                    return Ok(Some(OwnershipResult::LocalNominal(interface)));
                }
                for a in args.into_iter().rev() {
                    stack.push(a);
                }
            }
            TermData::RefinedTrait {
                base,
                interface,
                args,
            } => {
                if fcu.decls.meta(interface).is_some_and(|m| m.pkg == impl_pkg) {
                    return Ok(Some(OwnershipResult::LocalNominal(interface)));
                }
                for a in args.into_iter().rev() {
                    stack.push(a);
                }
                stack.push(base);
            }
            TermData::RefinedCallback { base, .. } => {
                stack.push(base);
            }
            TermData::NormalForm { head, sort, args } => {
                if sort == semantic_pool::Sort::Type
                    && fcu.decls.meta(head).is_some_and(|m| m.pkg == impl_pkg)
                {
                    return Ok(Some(OwnershipResult::LocalNormalForm(head)));
                }
                for a in args.into_iter().rev() {
                    stack.push(a);
                }
            }
            TermData::Optional(a)
            | TermData::Pointer(a)
            | TermData::Lift(a)
            | TermData::ComptimeFunction(a)
            | TermData::UnsafeFunction(a)
            | TermData::PureFunction(a)
            | TermData::AbiFunction { inner: a, .. }
            | TermData::NormalFormFunction { inner: a, .. }
            | TermData::RuntimeField { base: a, .. } => stack.push(a),
            TermData::Tuple(items)
            | TermData::ClosureContextValue(items)
            | TermData::ValTuple(items) => {
                for a in items.into_iter().rev() {
                    stack.push(a);
                }
            }
            TermData::Record(fields) | TermData::ValRecord(fields) => {
                for (_, ty) in fields.into_iter().rev() {
                    stack.push(ty);
                }
            }
            TermData::Function { params, result } => {
                stack.push(result);
                for p in params.into_iter().rev() {
                    stack.push(p.ty);
                }
            }
            TermData::ErrorResult { errors, result } => {
                stack.push(result);
                for e in errors.into_iter().rev() {
                    stack.push(e);
                }
            }
            TermData::DeferredErrorResult { errors, result } => {
                stack.push(result);
                stack.push(errors);
            }
            TermData::Computation { effects, result } => {
                stack.push(result);
                for eff in effects.into_iter().rev() {
                    for a in eff.args.into_iter().rev() {
                        stack.push(a);
                    }
                }
            }
            TermData::Closure {
                environment,
                signature,
            } => {
                stack.push(signature);
                for e in environment.into_iter().rev() {
                    stack.push(e);
                }
            }
            TermData::ContextualClosure { context, signature } => {
                stack.push(signature);
                stack.push(context);
            }
            TermData::CodeExpr { context, result } => {
                stack.push(result);
                for (_, ty) in context.into_iter().rev() {
                    stack.push(ty);
                }
            }
            TermData::CodePattern { subject, context } => {
                for (_, ty) in context.into_iter().rev() {
                    stack.push(ty);
                }
                stack.push(subject);
            }
            TermData::TypeCore { holes, body } => {
                stack.push(body);
                for h in holes.into_iter().rev() {
                    stack.push(h.ty);
                }
            }
            TermData::ValNominal {
                ty,
                variant: _,
                fields,
            } => {
                for f in fields.into_iter().rev() {
                    stack.push(f);
                }
                stack.push(ty);
            }
            TermData::ValListConcat { ty, parts } => {
                for p in parts.into_iter().rev() {
                    stack.push(p);
                }
                stack.push(ty);
            }
            TermData::ValOptional { ty, value } => {
                if let Some(v) = value {
                    stack.push(v);
                }
                stack.push(ty);
            }
            TermData::ValError { ty, label, value } => {
                stack.push(value);
                if let Some(l) = label {
                    stack.push(l);
                }
                stack.push(ty);
            }
            TermData::ValFunction { args, .. } | TermData::ValClosureSnapshot { args, .. } => {
                for a in args.into_iter().rev() {
                    stack.push(a);
                }
            }
            TermData::ValMethod {
                subject,
                interface_args,
                method_args,
                ..
            } => {
                for a in method_args.into_iter().rev() {
                    stack.push(a);
                }
                for a in interface_args.into_iter().rev() {
                    stack.push(a);
                }
                stack.push(subject);
            }
            TermData::ValClosure { ty, captures, .. } => {
                for c in captures.into_iter().rev() {
                    stack.push(c);
                }
                stack.push(ty);
            }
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
            | TermData::ValStoreHandle { .. } => {}
            TermData::ValBuiltinAttr { payload, .. } => {
                stack.push(payload);
            }
        }
    }
    Ok(None)
}

// ── Pairwise Bucket & Blanket Coherence Checking ────────────────────────────

/// Outcome of comparing two implementations `(impl_a, impl_b)` for coherence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairAssessment {
    /// Different traits.
    SeparateDomain,
    /// Same trait with complementary phases (`Runtime` vs `Comptime`) sharing the exact same
    /// normalized head and applicability conditions.
    ComplementaryPhases {
        impl_a: DeclId,
        impl_b: DeclId,
        precision: u32,
    },
    /// Heads cannot unify under any valid substitution.
    Disjoint,
    /// Heads unify, and one has strictly higher Flurry structural precision (legal specialization).
    OrderedSpecialization {
        more_specific: DeclId,
        less_specific: DeclId,
        high_precision: u32,
        low_precision: u32,
    },
    /// Heads unify at IDENTICAL structural precision (`COHERENCE_OVERLAP`!).
    Overlap {
        impl_a: DeclId,
        impl_b: DeclId,
        precision: u32,
        witness: Option<TypeRef>,
    },
}

/// Complete coherence report for a set of implementations (e.g. an `(Trait, Head)` bucket + blankets).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoherenceReport {
    pub assessments: Vec<(DeclId, DeclId, PairAssessment)>,
    pub conflicts: Vec<CoherenceConflict>,
}

impl CoherenceReport {
    #[inline]
    pub fn is_coherent(&self) -> bool {
        self.conflicts.is_empty()
    }
}

/// Check ownership and pairwise overlap coherence across all `impl_decls` (already published in
/// `fcu.decls.impls`).
///
/// Builtin-exempt packages are still strictly checked for duplicate / equal-precision overlap!
pub fn check_bucket_coherence(
    fcu: &Fcu,
    tid: ThreadId,
    impl_decls: &[DeclId],
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> CoherenceReport {
    let mut report = CoherenceReport::default();
    let pool = &fcu.pool;

    // 1. Validate ownership for each impl declaration.
    for &decl in impl_decls {
        let Some(hdr) = fcu.decls.impls.get(decl.0) else {
            continue;
        };
        let clauses = decode_impl_clauses(pool, hdr.clauses);
        if let Err(error) =
            check_impl_ownership(fcu, decl, hdr.trait_decl, hdr.subject, &clauses.trait_args)
        {
            report.conflicts.push(CoherenceConflict::Ownership {
                impl_decl: decl,
                error,
            });
        }
    }

    // 2. Pairwise overlap & specialization precision assessment inside a unit-local BumpArena.
    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);

    for i in 0..impl_decls.len() {
        let decl_a = impl_decls[i];
        let Some(hdr_a) = fcu.decls.impls.get(decl_a.0) else {
            continue;
        };
        let params_a = decode_param_decls(pool, hdr_a.type_params);
        let clauses_a = decode_impl_clauses(pool, hdr_a.clauses);
        let prec_a =
            match compute_impl_head_precision(pool, hdr_a.subject, &clauses_a.trait_args, budget) {
                Ok(p) => p,
                Err(_) => {
                    report.conflicts.push(CoherenceConflict::BudgetExhausted);
                    return report;
                }
            };

        for &decl_b in &impl_decls[(i + 1)..] {
            if decl_a == decl_b {
                continue;
            }
            let Some(hdr_b) = fcu.decls.impls.get(decl_b.0) else {
                continue;
            };
            if hdr_a.trait_decl != hdr_b.trait_decl {
                report
                    .assessments
                    .push((decl_a, decl_b, PairAssessment::SeparateDomain));
                continue;
            }

            let params_b = decode_param_decls(pool, hdr_b.type_params);
            let clauses_b = decode_impl_clauses(pool, hdr_b.clauses);
            if clauses_a.trait_args.len() != clauses_b.trait_args.len() {
                report
                    .assessments
                    .push((decl_a, decl_b, PairAssessment::Disjoint));
                continue;
            }

            let prec_b = match compute_impl_head_precision(
                pool,
                hdr_b.subject,
                &clauses_b.trait_args,
                budget,
            ) {
                Ok(p) => p,
                Err(_) => {
                    report.conflicts.push(CoherenceConflict::BudgetExhausted);
                    return report;
                }
            };

            let cp = arena.checkpoint();
            let mut metas_a: SmallVec<[InferTermId; 4]> = SmallVec::with_capacity(params_a.len());
            for p in &params_a {
                let m = arena.fresh_meta(p.sort, false);
                metas_a.push(arena.meta_term(m));
            }
            let mut metas_b: SmallVec<[InferTermId; 4]> = SmallVec::with_capacity(params_b.len());
            for p in &params_b {
                let m = arena.fresh_meta(p.sort, false);
                metas_b.push(arena.meta_term(m));
            }

            let subj_a = if metas_a.is_empty() {
                arena.frozen(TypeRef::from_closed(hdr_a.subject))
            } else {
                arena.instantiate(hdr_a.subject, RuntimeEnvId::EMPTY, &metas_a)
            };
            let subj_b = if metas_b.is_empty() {
                arena.frozen(TypeRef::from_closed(hdr_b.subject))
            } else {
                arena.instantiate(hdr_b.subject, RuntimeEnvId::EMPTY, &metas_b)
            };

            let mut unified = unify_with_ptc(
                &mut arena,
                pool,
                tid,
                subj_a,
                subj_b,
                ptc,
                UnifyOptions::default(),
                budget,
            )
            .is_ok();

            if unified {
                for (&ta, &tb) in clauses_a.trait_args.iter().zip(clauses_b.trait_args.iter()) {
                    let ia = if metas_a.is_empty() {
                        arena.frozen(TypeRef::from_closed(ta))
                    } else {
                        arena.instantiate(ta, RuntimeEnvId::EMPTY, &metas_a)
                    };
                    let ib = if metas_b.is_empty() {
                        arena.frozen(TypeRef::from_closed(tb))
                    } else {
                        arena.instantiate(tb, RuntimeEnvId::EMPTY, &metas_b)
                    };
                    if unify_with_ptc(
                        &mut arena,
                        pool,
                        tid,
                        ia,
                        ib,
                        ptc,
                        UnifyOptions::default(),
                        budget,
                    )
                    .is_err()
                    {
                        unified = false;
                        break;
                    }
                }
            }

            let neg_a = fcu.decls.is_negative_impl(decl_a);
            let neg_b = fcu.decls.is_negative_impl(decl_b);
            let neg_pos_disjoint = unified
                && neg_a != neg_b
                && QueryPhase::phases_overlap(hdr_a.phase, hdr_b.phase)
                && clauses_mutually_contradictory(
                    pool,
                    tid,
                    &mut arena,
                    &metas_a,
                    &clauses_a.requirements,
                    &metas_b,
                    &clauses_b.requirements,
                );
            let witness = if unified {
                freeze_type_ref(&arena, pool, tid, subj_a).ok()
            } else {
                None
            };
            let complementary_same_relation = unified
                && neg_a == neg_b
                && prec_a == prec_b
                && !QueryPhase::phases_overlap(hdr_a.phase, hdr_b.phase)
                && complementary_heads_and_conditions_equivalent(
                    pool, tid, &arena, &params_a, &metas_a, &clauses_a, &params_b, &metas_b,
                    &clauses_b,
                );
            arena.rollback(cp);

            if !unified || neg_pos_disjoint {
                report
                    .assessments
                    .push((decl_a, decl_b, PairAssessment::Disjoint));
            } else if neg_a != neg_b && QueryPhase::phases_overlap(hdr_a.phase, hdr_b.phase) {
                // DR-0013 A1 (`docs/traits/coherence.md:52`): an explicit negative impl
                // (`impl not C for T`) conflicts with ANY overlapping positive impl in the
                // same phase regardless of structural precision (e.g. `impl not Send for Rc<T>`
                // statically blocks `unsafe impl Send for Rc<Local>`).
                report.assessments.push((
                    decl_a,
                    decl_b,
                    PairAssessment::Overlap {
                        impl_a: decl_a,
                        impl_b: decl_b,
                        precision: prec_a.max(prec_b),
                        witness,
                    },
                ));
                report.conflicts.push(CoherenceConflict::Overlap {
                    code: COHERENCE_OVERLAP_CODE,
                    trait_id: hdr_a.trait_decl,
                    impl_a: decl_a,
                    impl_b: decl_b,
                    precision: prec_a.max(prec_b),
                    witness,
                });
            } else if prec_a > prec_b {
                report.assessments.push((
                    decl_a,
                    decl_b,
                    PairAssessment::OrderedSpecialization {
                        more_specific: decl_a,
                        less_specific: decl_b,
                        high_precision: prec_a,
                        low_precision: prec_b,
                    },
                ));
            } else if prec_b > prec_a {
                report.assessments.push((
                    decl_a,
                    decl_b,
                    PairAssessment::OrderedSpecialization {
                        more_specific: decl_b,
                        less_specific: decl_a,
                        high_precision: prec_b,
                        low_precision: prec_a,
                    },
                ));
            } else if complementary_same_relation {
                report.assessments.push((
                    decl_a,
                    decl_b,
                    PairAssessment::ComplementaryPhases {
                        impl_a: decl_a,
                        impl_b: decl_b,
                        precision: prec_a,
                    },
                ));
            } else {
                report.assessments.push((
                    decl_a,
                    decl_b,
                    PairAssessment::Overlap {
                        impl_a: decl_a,
                        impl_b: decl_b,
                        precision: prec_a,
                        witness,
                    },
                ));
                report.conflicts.push(CoherenceConflict::Overlap {
                    code: COHERENCE_OVERLAP_CODE,
                    trait_id: hdr_a.trait_decl,
                    impl_a: decl_a,
                    impl_b: decl_b,
                    precision: prec_a,
                    witness,
                });
            }
        }
    }

    report
}

fn same_unified_clause_term(
    pool: &SemanticPool,
    tid: ThreadId,
    arena: &mut InferenceArena<'_>,
    ta: TermId,
    metas_a: &[InferTermId],
    tb: TermId,
    metas_b: &[InferTermId],
) -> bool {
    let ia = if metas_a.is_empty() {
        arena.frozen(TypeRef::from_closed(ta))
    } else {
        arena.instantiate(ta, RuntimeEnvId::EMPTY, metas_a)
    };
    let ib = if metas_b.is_empty() {
        arena.frozen(TypeRef::from_closed(tb))
    } else {
        arena.instantiate(tb, RuntimeEnvId::EMPTY, metas_b)
    };
    if let (Some(ma), Some(mb)) = (
        resolve_to_unbound_meta(pool, arena, ia),
        resolve_to_unbound_meta(pool, arena, ib),
    ) {
        return ma == mb;
    }
    if let (Ok(fa), Ok(fb)) = (
        freeze_type_ref(arena, pool, tid, ia),
        freeze_type_ref(arena, pool, tid, ib),
    ) {
        return fa == fb;
    }
    false
}

fn clauses_mutually_contradictory(
    pool: &SemanticPool,
    tid: ThreadId,
    arena: &mut InferenceArena<'_>,
    metas_a: &[InferTermId],
    reqs_a: &[ClauseItem],
    metas_b: &[InferTermId],
    reqs_b: &[ClauseItem],
) -> bool {
    for ca in reqs_a {
        for cb in reqs_b {
            match (ca, cb) {
                (
                    ClauseItem::TraitBound {
                        subject: s_pos,
                        trait_id: tr_pos,
                        trait_args: a_pos,
                    },
                    ClauseItem::NotTraitBound {
                        subject: s_neg,
                        trait_id: tr_neg,
                        trait_args: a_neg,
                    },
                ) => {
                    if tr_pos == tr_neg
                        && a_pos.len() == a_neg.len()
                        && same_unified_clause_term(
                            pool, tid, arena, *s_pos, metas_a, *s_neg, metas_b,
                        )
                        && a_pos.iter().zip(a_neg.iter()).all(|(&pa, &pb)| {
                            same_unified_clause_term(pool, tid, arena, pa, metas_a, pb, metas_b)
                        })
                    {
                        return true;
                    }
                }
                (
                    ClauseItem::NotTraitBound {
                        subject: s_neg,
                        trait_id: tr_neg,
                        trait_args: a_neg,
                    },
                    ClauseItem::TraitBound {
                        subject: s_pos,
                        trait_id: tr_pos,
                        trait_args: a_pos,
                    },
                ) => {
                    if tr_pos == tr_neg
                        && a_pos.len() == a_neg.len()
                        && same_unified_clause_term(
                            pool, tid, arena, *s_neg, metas_a, *s_pos, metas_b,
                        )
                        && a_neg.iter().zip(a_pos.iter()).all(|(&pa, &pb)| {
                            same_unified_clause_term(pool, tid, arena, pa, metas_a, pb, metas_b)
                        })
                    {
                        return true;
                    }
                }
                (
                    ClauseItem::TypeEq {
                        left: la,
                        right: ra,
                    },
                    ClauseItem::TypeNeq {
                        left: lb,
                        right: rb,
                    },
                )
                | (
                    ClauseItem::TypeNeq {
                        left: la,
                        right: ra,
                    },
                    ClauseItem::TypeEq {
                        left: lb,
                        right: rb,
                    },
                ) => {
                    let direct =
                        same_unified_clause_term(pool, tid, arena, *la, metas_a, *lb, metas_b)
                            && same_unified_clause_term(
                                pool, tid, arena, *ra, metas_a, *rb, metas_b,
                            );
                    let swapped =
                        same_unified_clause_term(pool, tid, arena, *la, metas_a, *rb, metas_b)
                            && same_unified_clause_term(
                                pool, tid, arena, *ra, metas_a, *lb, metas_b,
                            );
                    if direct || swapped {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

fn resolve_to_unbound_meta(
    pool: &SemanticPool,
    arena: &InferenceArena<'_>,
    mut id: InferTermId,
) -> Option<MetaId> {
    for _ in 0..64 {
        match arena.term(id) {
            InferTerm::Meta(m) => match arena.assigned(m) {
                Some(next) => id = next,
                None => return Some(m),
            },
            InferTerm::Instantiate { template, args, .. } => {
                if let TermData::Bound {
                    depth: 0, index, ..
                } = pool.view(template)
                    && let Some(&next) = args.get(index as usize)
                {
                    id = next;
                } else {
                    return None;
                }
            }
            InferTerm::Frozen(_) => return None,
        }
    }
    None
}

fn remap_clause_item(
    pool: &SemanticPool,
    tid: ThreadId,
    item: &ClauseItem,
    remap: &[TermId],
) -> ClauseItem {
    let sub = |t: TermId| {
        if remap.is_empty() {
            t
        } else {
            subst_term(pool, tid, t, 0, remap)
        }
    };
    match item {
        ClauseItem::TraitArg(t) => ClauseItem::TraitArg(sub(*t)),
        ClauseItem::TraitBound {
            subject,
            trait_id,
            trait_args,
        } => ClauseItem::TraitBound {
            subject: sub(*subject),
            trait_id: *trait_id,
            trait_args: trait_args.iter().map(|&a| sub(a)).collect(),
        },
        ClauseItem::NotTraitBound {
            subject,
            trait_id,
            trait_args,
        } => ClauseItem::NotTraitBound {
            subject: sub(*subject),
            trait_id: *trait_id,
            trait_args: trait_args.iter().map(|&a| sub(a)).collect(),
        },
        ClauseItem::TypeEq { left, right } => ClauseItem::TypeEq {
            left: sub(*left),
            right: sub(*right),
        },
        ClauseItem::TypeNeq { left, right } => ClauseItem::TypeNeq {
            left: sub(*left),
            right: sub(*right),
        },
        ClauseItem::Subtype { sub: s, sup } => ClauseItem::Subtype {
            sub: sub(*s),
            sup: sub(*sup),
        },
        ClauseItem::ComptimePred { expr, expected } => ClauseItem::ComptimePred {
            expr: sub(*expr),
            expected: *expected,
        },
        ClauseItem::TypePred {
            pred,
            subject,
            expected,
        } => ClauseItem::TypePred {
            pred: *pred,
            subject: sub(*subject),
            expected: *expected,
        },
    }
}

fn clause_items_equivalent(a: &ClauseItem, b: &ClauseItem) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (
            ClauseItem::TypeEq {
                left: l1,
                right: r1,
            },
            ClauseItem::TypeEq {
                left: l2,
                right: r2,
            },
        )
        | (
            ClauseItem::TypeNeq {
                left: l1,
                right: r1,
            },
            ClauseItem::TypeNeq {
                left: l2,
                right: r2,
            },
        ) => l1 == r2 && r1 == l2,
        _ => false,
    }
}

/// Returns `true` iff two already-unified impl heads (`metas_a` and `metas_b` unified inside
/// `arena`) represent the exact same normalized head and applicability conditions up to
/// alpha-renaming of bound clause parameters.
#[allow(clippy::too_many_arguments)]
fn complementary_heads_and_conditions_equivalent(
    pool: &SemanticPool,
    tid: ThreadId,
    arena: &InferenceArena<'_>,
    params_a: &[ParamDecl],
    metas_a: &[InferTermId],
    clauses_a: &DecodedImplClauses,
    params_b: &[ParamDecl],
    metas_b: &[InferTermId],
    clauses_b: &DecodedImplClauses,
) -> bool {
    if params_a.len() != params_b.len()
        || clauses_a.trait_args.len() != clauses_b.trait_args.len()
        || clauses_a.requirements.len() != clauses_b.requirements.len()
    {
        return false;
    }

    let n = params_a.len();
    let mut roots_a: SmallVec<[MetaId; 4]> = SmallVec::with_capacity(n);
    for &ma in metas_a {
        let Some(r) = resolve_to_unbound_meta(pool, arena, ma) else {
            return false;
        };
        if roots_a.contains(&r) {
            return false;
        }
        roots_a.push(r);
    }

    let mut roots_b: SmallVec<[MetaId; 4]> = SmallVec::with_capacity(n);
    for &mb in metas_b {
        let Some(r) = resolve_to_unbound_meta(pool, arena, mb) else {
            return false;
        };
        if roots_b.contains(&r) {
            return false;
        }
        roots_b.push(r);
    }

    // Build bijection from A's parameters to B's parameters (matching unified meta roots & sorts).
    let mut remap_a: SmallVec<[TermId; 4]> = SmallVec::with_capacity(n);
    for (i, &ra) in roots_a.iter().enumerate() {
        let Some(j) = roots_b.iter().position(|&rb| rb == ra) else {
            return false;
        };
        if params_a[i].sort != params_b[j].sort {
            return false;
        }
        remap_a.push(pool.intern_term(
            tid,
            &semantic_pool::TermKey::Bound {
                depth: 0,
                index: j as u32,
                sort: params_b[j].sort,
            },
        ));
    }

    // Check applicability requirements match 1-to-1 under the alpha-renaming bijection.
    let mut used_b: SmallVec<[bool; 8]> = smallvec::smallvec![false; clauses_b.requirements.len()];
    for req_a in &clauses_a.requirements {
        let remapped = remap_clause_item(pool, tid, req_a, &remap_a);
        let Some(j) = clauses_b
            .requirements
            .iter()
            .enumerate()
            .position(|(j, req_b)| !used_b[j] && clause_items_equivalent(&remapped, req_b))
        else {
            return false;
        };
        used_b[j] = true;
    }
    true
}

/// Helper to check whether two `TermId` heads overlap structurally in `pool`.
pub fn heads_overlap(
    pool: &SemanticPool,
    tid: ThreadId,
    params_a: &[crate::codec::ParamDecl],
    head_a: TermId,
    params_b: &[crate::codec::ParamDecl],
    head_b: TermId,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> bool {
    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let ma: SmallVec<[InferTermId; 4]> = params_a
        .iter()
        .map(|p| {
            let m = arena.fresh_meta(p.sort, false);
            arena.meta_term(m)
        })
        .collect();
    let mb: SmallVec<[InferTermId; 4]> = params_b
        .iter()
        .map(|p| {
            let m = arena.fresh_meta(p.sort, false);
            arena.meta_term(m)
        })
        .collect();
    let ta = if ma.is_empty() {
        arena.frozen(TypeRef::from_closed(head_a))
    } else {
        arena.instantiate(head_a, RuntimeEnvId::EMPTY, &ma)
    };
    let tb = if mb.is_empty() {
        arena.frozen(TypeRef::from_closed(head_b))
    } else {
        arena.instantiate(head_b, RuntimeEnvId::EMPTY, &mb)
    };
    unify_with_ptc(
        &mut arena,
        pool,
        tid,
        ta,
        tb,
        ptc,
        UnifyOptions::default(),
        budget,
    )
    .is_ok()
}
