//! FCU-native trait implementation & inherent method selection engine.
//!
//! Operates directly on:
//! - `Fcu::impl_index: FrozenImplIndex` (O(1) SwissTable lookup by `(TraitId, TypeHeadKey)` +
//!   blanket list), automatically recording `Dependee::ImplSet` and `Dependee::BlanketImplSet`
//!   on `PerThread`!
//! - `Fcu::inherent_index: FrozenInherentIndex` (O(1) SwissTable lookup by `(TypeHeadKey, SymId)`),
//!   automatically recording `Dependee::InherentSet` on `PerThread`!
//! - `LocalImplOverlay` (block-local anonymous impls — NEVER mutates `Fcu::impl_index`!).
//! - `MountedNamedImpls` (explicit `impl:name` mounts via `.as(name)` / `impl use`).
//!
//! Enforces:
//! - Flurry uniform-depth structural precision ordering (`docs/traits/implementation-resolution.md`):
//!   higher precision must be completely excluded before a broader impl can win; unresolved
//!   higher-precision candidates (`Sample<?M>` vs `Sample<i32>`) yield `Pending`.
//! - Equal-precision ambiguity detection (`COHERENCE_OVERLAP`).
//! - Builtin-package impl exemption (`PackageFlags::BUILTIN_IMPL_EXEMPT`).
//! - The trait definition fixes the implementation kind. Only unqualified source lookup
//!   prioritizes definitions by expression context.

use fcu::{
    DeclId, Dependee, ElabError, ImplHeaderData, ImplPhase, ModuleId, PerThread, SymId,
    TypeHeadKey, TypeHeadKind, TypeRef, UnitExecutor,
};
use semantic_pool::{InferTermId, InferenceArena, MetaId};
use smallvec::SmallVec;

use crate::capabilities::{
    CapabilityEnv, CapabilityOutcome, CapabilityWitness, GoalSearch, discharge_clauses_inner,
};
use crate::codec::{decode_impl_clauses, decode_param_decls};
use crate::coherence::check_impl_ownership;
use crate::error::{Budget, COHERENCE_OVERLAP_CODE, QueryPhase};
use crate::matching::{HeadMatchResult, match_impl_head, type_head_key_of_infer};
use crate::ptc_bridge::PtcOracle;

// ── Unit-Local Overlays & Named Mounts ──────────────────────────────────────

/// Unit-local anonymous `impl` blocks (scoped strictly to the current `UnitElab`;
/// NEVER mutates global `Fcu::impl_index`!).
#[derive(Clone, Debug, Default)]
pub struct LocalImplOverlay {
    entries: Vec<(DeclId, TypeHeadKey, DeclId)>, // (trait_id, head, impl_decl)
}

impl LocalImplOverlay {
    #[inline]
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    #[inline]
    pub fn push(&mut self, trait_id: DeclId, head: TypeHeadKey, impl_decl: DeclId) {
        self.entries.push((trait_id, head, impl_decl));
    }

    #[inline]
    pub fn checkpoint(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn rollback(&mut self, len: usize) {
        self.entries.truncate(len);
    }

    /// Deterministic fingerprint of all active local impl entries.
    pub fn fingerprint(&self) -> u64 {
        use std::hash::Hash;
        let mut h = crate::canonical::FnvHasher64::new();
        self.entries.len().hash(&mut h);
        for &(tid, head, decl) in &self.entries {
            tid.hash(&mut h);
            head.hash(&mut h);
            decl.hash(&mut h);
        }
        h.finish_u64()
    }

    /// Retrieve local candidates matching `trait_id` and compatible with `head`.
    pub fn candidates(&self, trait_id: DeclId, head: TypeHeadKey) -> SmallVec<[DeclId; 4]> {
        let mut out = SmallVec::new();
        for &(tid, h, decl) in &self.entries {
            if tid == trait_id
                && (h == head || h.kind == TypeHeadKind::Any || head.kind == TypeHeadKind::Any)
            {
                if !out.contains(&decl) {
                    out.push(decl);
                }
            }
        }
        out
    }
}

/// Explicitly mounted named `impl:name` implementations (activated via `.as(name)` / `impl use`).
/// Named impls NEVER enter `FrozenImplIndex`; they live in `ModuleTree::exports`.
#[derive(Clone, Debug, Default)]
pub struct MountedNamedImpls {
    mounts: Vec<(SymId, DeclId)>,
}

impl MountedNamedImpls {
    #[inline]
    pub fn new() -> Self {
        Self { mounts: Vec::new() }
    }

    /// Mount a named implementation directly by `(name, impl_decl)`.
    #[inline]
    pub fn mount(&mut self, name: SymId, impl_decl: DeclId) {
        if !self.mounts.iter().any(|&(_, d)| d == impl_decl) {
            self.mounts.push((name, impl_decl));
        }
    }

    /// Resolve a named `impl:name` from `ModuleTree::lookup_export` (recording `ModuleExport` dep)
    /// and mount it into this scope.
    pub fn mount_from_module(
        &mut self,
        pt: &mut PerThread<'_>,
        module: ModuleId,
        name: SymId,
    ) -> Option<DeclId> {
        pt.record_dep(Dependee::ModuleExport { module, name });
        let decl = pt.fcu.modules.lookup_export(module, name)?;
        self.mount(name, decl);
        Some(decl)
    }

    #[inline]
    pub fn checkpoint(&self) -> usize {
        self.mounts.len()
    }

    #[inline]
    pub fn rollback(&mut self, len: usize) {
        self.mounts.truncate(len);
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (SymId, DeclId)> + '_ {
        self.mounts.iter().copied()
    }

    /// Deterministic fingerprint of all mounted named impls.
    pub fn fingerprint(&self) -> u64 {
        use std::hash::Hash;
        let mut h = crate::canonical::FnvHasher64::new();
        self.mounts.len().hash(&mut h);
        for &(name, decl) in &self.mounts {
            name.hash(&mut h);
            decl.hash(&mut h);
        }
        h.finish_u64()
    }
}

/// Read-only query context combining unit-local overlays and mounted named impls.
#[derive(Clone, Copy, Debug)]
pub struct ImplQueryContext<'a> {
    pub local_overlay: &'a LocalImplOverlay,
    pub named_mounts: &'a MountedNamedImpls,
    /// Optional additional heads to probe when subject is `TypeHeadKind::Any` (unresolved meta).
    pub extra_candidate_heads: &'a [TypeHeadKey],
    /// Calling package identity for open-world negative trait bound checks (DR-0013 A1:
    /// closed local orphan pair requires both trait and subject to be owned by `caller_pkg`).
    pub caller_pkg: Option<fcu::PackageId>,
}

impl<'a> ImplQueryContext<'a> {
    #[inline]
    pub fn new(local_overlay: &'a LocalImplOverlay, named_mounts: &'a MountedNamedImpls) -> Self {
        Self {
            local_overlay,
            named_mounts,
            extra_candidate_heads: &[],
            caller_pkg: None,
        }
    }

    #[inline]
    pub fn with_caller_pkg(mut self, pkg: fcu::PackageId) -> Self {
        self.caller_pkg = Some(pkg);
        self
    }
}

// ── Selection Results ───────────────────────────────────────────────────────

/// Provenance of a selected implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImplSource {
    FrozenIndex,
    BlanketIndex,
    LocalOverlay,
    NamedMount(SymId),
}

/// Winning implementation selected for a trait query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedImpl {
    pub impl_decl: DeclId,
    pub trait_id: DeclId,
    pub phase: ImplPhase,
    pub subst_args: SmallVec<[TypeRef; 4]>,
    pub precision: u32,
    pub source: ImplSource,
    pub witnesses: Vec<CapabilityWitness>,
}

/// Full outcome of trait implementation selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImplSelection {
    /// Unique highest-precision applicable implementation selected.
    Selected(SelectedImpl),
    /// Multiple applicable implementations at the same highest precision (`COHERENCE_OVERLAP`).
    Ambiguous {
        trait_id: DeclId,
        precision: u32,
        candidates: SmallVec<[DeclId; 4]>,
        code: &'static str,
    },
    /// Selection cannot commit yet because a candidate at >= highest applicable precision is
    /// blocked on unresolved inference variables (`Sample<?M>` vs `Sample<i32>`).
    Pending {
        trait_id: DeclId,
        blocked_on: SmallVec<[MetaId; 4]>,
    },
    /// No compatible implementation exists in the current world.
    NotFound,
    /// Selection encountered an unresolved recursive trait cycle.
    Cycle,
    /// Deterministic solver fuel exhausted (NEVER converted to `NotFound`!).
    BudgetExhausted,
    /// Underlying single-flight elaboration error while driving a bucket/impl header.
    ElabError(ElabError),
}

// ── Candidate Collection (with Automatic DepGraph Edge Recording) ───────────

#[derive(Clone, Copy, Debug)]
struct RawCandidate {
    decl: DeclId,
    source: ImplSource,
}

fn collect_candidates<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    trait_id: DeclId,
    raw_head: TypeHeadKey,
) -> Result<Vec<RawCandidate>, ElabError> {
    let head = pt.fcu.canonicalize_type_head(raw_head);
    // Always record DepGraph edges on `PerThread`!
    pt.record_dep(Dependee::ImplSet { trait_id, head });
    pt.record_dep(Dependee::BlanketImplSet(trait_id));

    let mut out: Vec<RawCandidate> = Vec::new();
    let mut push_unique = |decl: DeclId, source: ImplSource| {
        if !out.iter().any(|c| c.decl == decl) {
            out.push(RawCandidate { decl, source });
        }
    };

    // 1. Named `impl:name` mounts active in scope.
    for (name, decl) in qctx.named_mounts.iter() {
        if let Some(hdr) = fetch_impl_header(pt, exec, decl)? {
            if hdr.trait_decl == trait_id {
                push_unique(decl, ImplSource::NamedMount(name));
            }
        }
    }

    // 2. Unit-local anonymous impl overlay.
    for decl in qctx.local_overlay.candidates(trait_id, head) {
        push_unique(decl, ImplSource::LocalOverlay);
    }

    // 3. `Fcu::impl_index` O(1) SwissTable head bucket.
    let bucket_decls = if let Some(ex) = exec {
        pt.ensure_impl_bucket(trait_id, head, ex)?
    } else {
        pt.fcu.impl_index.lookup_bucket(trait_id, head)
    };
    for decl in bucket_decls {
        push_unique(decl, ImplSource::FrozenIndex);
    }

    // 4. If query subject head is unknown (`Any`), probe any extra registered heads for completeness.
    if head.kind == TypeHeadKind::Any {
        for &extra_head in qctx.extra_candidate_heads {
            pt.record_dep(Dependee::ImplSet {
                trait_id,
                head: extra_head,
            });
            let extra = if let Some(ex) = exec {
                pt.ensure_impl_bucket(trait_id, extra_head, ex)?
            } else {
                pt.fcu.impl_index.lookup_bucket(trait_id, extra_head)
            };
            for decl in extra {
                push_unique(decl, ImplSource::FrozenIndex);
            }
        }
    }

    // 5. `Fcu::impl_index` blanket list for `trait_id`.
    for decl in pt.fcu.impl_index.lookup_blankets(trait_id) {
        push_unique(decl, ImplSource::BlanketIndex);
    }

    // Explicit negative trait impls (`impl not C for T`) never satisfy positive queries.
    out.retain(|c| !pt.fcu.decls.is_negative_impl(c.decl));

    Ok(out)
}

/// Contextual typing may use agreement among visible input signatures.
/// These are hints only. The completed call still requires normal selection.
pub fn candidate_headers<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: &E,
    qctx: &ImplQueryContext<'_>,
    trait_id: DeclId,
    head: TypeHeadKey,
    _phase: QueryPhase,
) -> Result<Vec<ImplHeaderData>, ElabError> {
    let mut headers = Vec::new();
    for candidate in collect_candidates(pt, Some(exec), qctx, trait_id, head)? {
        if let Some(header) = fetch_impl_header(pt, Some(exec), candidate.decl)?
            && header.trait_decl == trait_id
            && impl_matches_trait(pt, trait_id, header.phase)
        {
            headers.push(header);
        }
    }
    Ok(headers)
}

fn fetch_impl_header<'fcu, E: UnitExecutor>(
    pt: &mut PerThread<'fcu>,
    exec: Option<&E>,
    decl: DeclId,
) -> Result<Option<ImplHeaderData>, ElabError> {
    if let Some(hdr) = pt.fcu.decls.impls.get(decl.0) {
        return Ok(Some(*hdr));
    }
    if let Some(ex) = exec {
        let hdr = pt.ensure_impl_header(decl, ex)?;
        return Ok(Some(*hdr));
    }
    Ok(None)
}

// ── Main Trait Implementation Selection Entry Points ────────────────────────

/// Convenience no-op [`UnitExecutor`] type parameter for read-only queries (`None::<&NoExec>`).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoExec;

impl UnitExecutor for NoExec {
    fn execute_unit(&self, _pt: &mut PerThread<'_>, unit: fcu::AnalUnit) -> fcu::ElabResult<u32> {
        Err(ElabError::MissingData(unit))
    }
}

/// Select the winning trait implementation for `query_subject :- trait_id<query_trait_args>`
/// in `phase` without driving new single-flight units (reads already-populated `Fcu` tables).
#[allow(clippy::too_many_arguments)]
pub fn select_impl<'bump>(
    pt: &mut PerThread<'_>,
    arena: &mut InferenceArena<'bump>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    trait_id: DeclId,
    query_subject: InferTermId,
    query_trait_args: &[InferTermId],
    phase: QueryPhase,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> ImplSelection {
    let mut active = GoalSearch::default();
    select_impl_with_caps::<NoExec>(
        pt,
        None,
        arena,
        qctx,
        caps,
        trait_id,
        query_subject,
        query_trait_args,
        phase,
        &mut active,
        ptc,
        budget,
    )
}

/// Select the winning trait implementation while driving on-demand single-flight `ImplBucket`
/// and `ImplHeader` units via `exec`.
#[allow(clippy::too_many_arguments)]
pub fn select_impl_driving<'bump, E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: &E,
    arena: &mut InferenceArena<'bump>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    trait_id: DeclId,
    query_subject: InferTermId,
    query_trait_args: &[InferTermId],
    phase: QueryPhase,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> ImplSelection {
    let mut active = GoalSearch::default();
    select_impl_with_caps(
        pt,
        Some(exec),
        arena,
        qctx,
        caps,
        trait_id,
        query_subject,
        query_trait_args,
        phase,
        &mut active,
        ptc,
        budget,
    )
}

/// Select an implementation when a member projection omits some trait
/// arguments. Derive complete instance candidates from the receiver and
/// explicit prefix, then discharge *all* their requirements through the
/// ordinary solver. A fresh omitted argument is local to this search,
/// unlike an unresolved metavariable supplied by the caller.
#[allow(clippy::too_many_arguments)]
pub fn select_member_impl_driving<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: &E,
    arena: &mut InferenceArena<'_>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    trait_id: DeclId,
    subject: InferTermId,
    prefix: &[InferTermId],
    phase: QueryPhase,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> ImplSelection {
    select_member_impl_driving_with_success(
        pt, exec, arena, qctx, caps, trait_id, subject, prefix, None, phase, ptc, budget,
    )
}

/// When the caller preserves a computation's success value, constrain the
/// success component of the omitted final argument. Keep each candidate's
/// actual error row for the full selection and capability checks below.
#[allow(clippy::too_many_arguments)]
pub fn select_member_impl_driving_with_success<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: &E,
    arena: &mut InferenceArena<'_>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    trait_id: DeclId,
    subject: InferTermId,
    prefix: &[InferTermId],
    success: Option<TypeRef>,
    phase: QueryPhase,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> ImplSelection {
    let header = match pt.ensure_trait_header(trait_id, exec) {
        Ok(h) => *h,
        Err(e) => return ImplSelection::ElabError(e),
    };
    let params = decode_param_decls(&pt.fcu.pool, header.type_params);
    if prefix.len() >= params.len() || prefix.is_empty() {
        let result = select_impl_driving(
            pt, exec, arena, qctx, caps, trait_id, subject, prefix, phase, ptc, budget,
        );
        if prefix.len() >= params.len() || !matches!(result, ImplSelection::NotFound) {
            return result;
        }
    }
    let head = type_head_key_of_infer(arena, &pt.fcu.pool, subject);
    let candidates = match candidate_headers(pt, exec, qctx, trait_id, head, phase) {
        Ok(headers) => headers,
        Err(e) => return ImplSelection::ElabError(e),
    };
    let mut instances = Vec::<SmallVec<[TypeRef; 4]>>::new();
    let mut winner: Option<SelectedImpl> = None;
    for candidate in candidates {
        let pool = &pt.fcu.pool;
        let args = decode_impl_clauses(pool, candidate.clauses).trait_args;
        if args.len() != params.len() {
            continue;
        }
        let binders = decode_param_decls(pool, candidate.type_params);
        let mut pattern = SmallVec::<[_; 4]>::from_slice(&args[..prefix.len()]);
        let mut inputs = SmallVec::<[_; 4]>::from_slice(prefix);
        if let Some(success) = success
            && args.len() == prefix.len() + 1
        {
            let output = args[prefix.len()];
            let value = match pool.view(output) {
                semantic_pool::TermData::ErrorResult { result, .. }
                | semantic_pool::TermData::DeferredErrorResult { result, .. } => result,
                _ => output,
            };
            // Diverging handlers can serve any success type.
            if value != fcu::TermId::NEVER {
                pattern.push(value);
                inputs.push(arena.frozen(success));
            }
        }
        let subst = match match_impl_head(
            arena,
            pool,
            pt.tid,
            &binders,
            candidate.subject,
            &pattern,
            subject,
            &inputs,
            ptc,
            budget,
        ) {
            HeadMatchResult::Matched { subst_args, .. } => subst_args,
            HeadMatchResult::Pending { blocked_on, .. } => {
                return ImplSelection::Pending {
                    trait_id,
                    blocked_on,
                };
            }
            HeadMatchResult::Excluded(crate::error::UnifyError::BudgetExhausted) => {
                return ImplSelection::BudgetExhausted;
            }
            HeadMatchResult::Excluded(_) => continue,
        };
        let mut tail = SmallVec::<[TypeRef; 4]>::new();
        // Compose the complete runtime environments as well as the cores.
        // A result-only binder can itself carry runtime dependencies.
        let frozen: SmallVec<[_; 4]> = subst.iter().map(|&ty| arena.frozen(ty)).collect();
        for &arg in &args[prefix.len()..] {
            let inst = arena.instantiate(arg, fcu::RuntimeEnvId::EMPTY, &frozen);
            let ty = crate::unify::freeze_type_ref(arena, pool, pt.tid, inst)
                .expect("an instance of already frozen substitutions is closed");
            tail.push(ty);
        }
        if instances.contains(&tail) {
            continue;
        }
        let mut complete = SmallVec::<[InferTermId; 4]>::from_slice(prefix);
        complete.extend(tail.iter().map(|&ty| arena.frozen(ty)));
        instances.push(tail);
        match select_impl_driving(
            pt, exec, arena, qctx, caps, trait_id, subject, &complete, phase, ptc, budget,
        ) {
            ImplSelection::Selected(selected) => {
                if let Some(first) = winner {
                    // Precision orders implementations within an instance,
                    // never distinct trait arguments.
                    return ImplSelection::Ambiguous {
                        trait_id,
                        precision: first.precision,
                        candidates: smallvec::smallvec![first.impl_decl, selected.impl_decl],
                        code: COHERENCE_OVERLAP_CODE,
                    };
                }
                winner = Some(selected);
            }
            ImplSelection::NotFound => {}
            other => return other,
        }
    }
    winner.map_or(ImplSelection::NotFound, ImplSelection::Selected)
}

enum TrialOutcome {
    Applicable(SelectedImpl),
    Pending {
        precision: u32,
        blocked_on: SmallVec<[MetaId; 4]>,
    },
    Ambiguous {
        precision: u32,
        trait_id: DeclId,
        candidates: SmallVec<[DeclId; 4]>,
    },
    Cycle {
        precision: u32,
    },
    Excluded,
    BudgetExhausted,
    ElabError(ElabError),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn select_impl_with_caps<'bump, E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    arena: &mut InferenceArena<'bump>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    trait_id: DeclId,
    query_subject: InferTermId,
    query_trait_args: &[InferTermId],
    phase: QueryPhase,
    search: &mut GoalSearch,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> ImplSelection {
    if budget.charge(1).is_err() {
        return ImplSelection::BudgetExhausted;
    }

    let head = type_head_key_of_infer(arena, &pt.fcu.pool, query_subject);
    let candidates = match collect_candidates(pt, exec, qctx, trait_id, head) {
        Ok(c) => c,
        Err(e) => return ImplSelection::ElabError(e),
    };

    if candidates.is_empty() {
        return ImplSelection::NotFound;
    }

    let mut applicable: Vec<SelectedImpl> = Vec::new();
    let mut pending: Vec<(u32, SmallVec<[MetaId; 4]>)> = Vec::new();
    let mut ambiguous_subgoals: Vec<(u32, DeclId, SmallVec<[DeclId; 4]>)> = Vec::new();
    let mut cycles: Vec<u32> = Vec::new();

    for cand in candidates {
        let hdr = match fetch_impl_header(pt, exec, cand.decl) {
            Ok(Some(h)) => h,
            Ok(None) => continue,
            Err(e) => return ImplSelection::ElabError(e),
        };
        if hdr.trait_decl != trait_id {
            continue;
        }

        let outcome = evaluate_candidate(
            pt,
            exec,
            arena,
            qctx,
            caps,
            cand,
            hdr,
            query_subject,
            query_trait_args,
            phase,
            search,
            ptc,
            budget,
        );

        match outcome {
            TrialOutcome::Applicable(selected) => applicable.push(selected),
            TrialOutcome::Pending {
                precision,
                blocked_on,
            } => pending.push((precision, blocked_on)),
            TrialOutcome::Ambiguous {
                precision,
                trait_id: amb_trait,
                candidates: amb_cands,
            } => ambiguous_subgoals.push((precision, amb_trait, amb_cands)),
            TrialOutcome::Cycle { precision } => cycles.push(precision),
            TrialOutcome::Excluded => {}
            TrialOutcome::BudgetExhausted => return ImplSelection::BudgetExhausted,
            TrialOutcome::ElabError(e) => return ImplSelection::ElabError(e),
        }
    }

    let max_app_prec = applicable.iter().map(|s| s.precision).max();
    let max_pend_prec = pending.iter().map(|(p, _)| *p).max();
    let max_amb_prec = ambiguous_subgoals.iter().map(|(p, _, _)| *p).max();
    let max_cyc_prec = cycles.iter().copied().max();
    // Flurry candidate-solving rule (`docs/compilation/candidate-solving.md`):
    // NEVER commit a broader candidate if a more-specific or equal-precision candidate is
    // Pending, Ambiguous, or Cycle!
    match (max_app_prec, max_pend_prec) {
        (Some(rp), Some(pp)) if pp >= rp => {
            let mut blocked = SmallVec::new();
            for (p, ms) in &pending {
                if *p >= rp {
                    for &m in ms {
                        if !blocked.contains(&m) {
                            blocked.push(m);
                        }
                    }
                }
            }
            return ImplSelection::Pending {
                trait_id,
                blocked_on: blocked,
            };
        }
        (None, Some(_)) => {
            let mut blocked = SmallVec::new();
            for (_, ms) in &pending {
                for &m in ms {
                    if !blocked.contains(&m) {
                        blocked.push(m);
                    }
                }
            }
            return ImplSelection::Pending {
                trait_id,
                blocked_on: blocked,
            };
        }
        _ => {}
    }

    if let Some(ap) = max_amb_prec
        && max_app_prec.is_none_or(|rp| ap >= rp)
    {
        let (_, amb_trait, amb_cands) = ambiguous_subgoals
            .into_iter()
            .find(|(p, _, _)| *p == ap)
            .unwrap();
        return ImplSelection::Ambiguous {
            trait_id: amb_trait,
            precision: ap,
            candidates: amb_cands,
            code: COHERENCE_OVERLAP_CODE,
        };
    }

    if let Some(cp) = max_cyc_prec
        && max_app_prec.is_none_or(|rp| cp >= rp)
    {
        return ImplSelection::Cycle;
    }

    if let Some(best_prec) = max_app_prec {
        let winners: Vec<SelectedImpl> = applicable
            .into_iter()
            .filter(|s| s.precision == best_prec)
            .collect();
        if winners.len() == 1 {
            return ImplSelection::Selected(winners.into_iter().next().unwrap());
        }
        // Check if an explicit named mount breaks tie over anonymous impls?
        // In Flurry, named `impl:name` mounts are explicit perspectives; if multiple anonymous
        // impls tie at the same precision, report `COHERENCE_OVERLAP`.
        let named_winners: Vec<SelectedImpl> = winners
            .iter()
            .filter(|w| matches!(w.source, ImplSource::NamedMount(_)))
            .cloned()
            .collect();
        if named_winners.len() == 1 {
            return ImplSelection::Selected(named_winners.into_iter().next().unwrap());
        }
        let ids: SmallVec<[DeclId; 4]> = winners.iter().map(|w| w.impl_decl).collect();
        return ImplSelection::Ambiguous {
            trait_id,
            precision: best_prec,
            candidates: ids,
            code: COHERENCE_OVERLAP_CODE,
        };
    }

    ImplSelection::NotFound
}

#[allow(clippy::too_many_arguments)]
fn evaluate_candidate<'bump, E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    arena: &mut InferenceArena<'bump>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    cand: RawCandidate,
    hdr: ImplHeaderData,
    query_subject: InferTermId,
    query_trait_args: &[InferTermId],
    phase: QueryPhase,
    search: &mut GoalSearch,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> TrialOutcome {
    let pool = &pt.fcu.pool;
    let type_params = decode_param_decls(pool, hdr.type_params);
    let clauses = decode_impl_clauses(pool, hdr.clauses);

    if !impl_matches_trait(pt, hdr.trait_decl, hdr.phase) {
        return TrialOutcome::Excluded;
    }
    let impl_is_builtin = pt
        .fcu
        .decls
        .meta(cand.decl)
        .is_some_and(|m| crate::coherence::is_builtin_impl_exempt_pkg(pt.fcu, m.pkg));
    if !impl_is_builtin {
        let query_head = type_head_key_of_infer(arena, pool, query_subject);
        if query_head.kind == fcu::TypeHeadKind::Closure {
            return TrialOutcome::Excluded;
        }
    }

    // 1. Check ownership eligibility (includes 6-builtin-package exemption).
    //    Named `impl:name` mounts bypass anonymous orphan restrictions.
    if !matches!(cand.source, ImplSource::NamedMount(_)) {
        if check_impl_ownership(
            pt.fcu,
            cand.decl,
            hdr.trait_decl,
            hdr.subject,
            &clauses.trait_args,
        )
        .is_err()
        {
            return TrialOutcome::Excluded;
        }
    }

    // 2. Match impl head in an isolated `InferenceCheckpoint` trial.
    let match_res = match_impl_head(
        arena,
        pool,
        pt.tid,
        &type_params,
        hdr.subject,
        &clauses.trait_args,
        query_subject,
        query_trait_args,
        ptc,
        budget,
    );

    let (subst_args, precision) = match match_res {
        HeadMatchResult::Matched {
            subst_args,
            precision,
        } => (subst_args, precision),
        HeadMatchResult::Pending {
            blocked_on,
            precision,
        } => {
            return TrialOutcome::Pending {
                precision,
                blocked_on,
            };
        }
        HeadMatchResult::Excluded(crate::error::UnifyError::BudgetExhausted) => {
            return TrialOutcome::BudgetExhausted;
        }
        HeadMatchResult::Excluded(_) => return TrialOutcome::Excluded,
    };

    // Member execution is checked after selection. The expression context
    // cannot change the definition named by a bound or projection.
    if clauses.requirements.is_empty() {
        return TrialOutcome::Applicable(SelectedImpl {
            impl_decl: cand.decl,
            trait_id: hdr.trait_decl,
            phase: hdr.phase,
            subst_args,
            precision,
            source: cand.source,
            witnesses: Vec::new(),
        });
    }

    match discharge_clauses_inner(
        pt,
        exec,
        qctx,
        caps,
        &clauses.requirements,
        &subst_args,
        phase,
        search,
        ptc,
        budget,
    ) {
        Ok(witnesses) => TrialOutcome::Applicable(SelectedImpl {
            impl_decl: cand.decl,
            trait_id: hdr.trait_decl,
            phase: hdr.phase,
            subst_args,
            precision,
            source: cand.source,
            witnesses,
        }),
        Err(CapabilityOutcome::Pending(blocked_on)) => TrialOutcome::Pending {
            precision,
            blocked_on,
        },
        Err(CapabilityOutcome::Ambiguous {
            trait_id: amb_trait,
            candidates: amb_cands,
        }) => TrialOutcome::Ambiguous {
            precision,
            trait_id: amb_trait,
            candidates: amb_cands,
        },
        Err(CapabilityOutcome::Cycle) => TrialOutcome::Cycle { precision },
        Err(CapabilityOutcome::BudgetExhausted) => TrialOutcome::BudgetExhausted,
        Err(CapabilityOutcome::ElabError(e)) => TrialOutcome::ElabError(e),
        Err(CapabilityOutcome::Unsatisfied) => TrialOutcome::Excluded,
        Err(CapabilityOutcome::Satisfied(_)) => unreachable!(),
    }
}

/// The declaration kind is independent of the purity and execution stage
/// of any of the trait's methods.
pub fn is_comptime_trait(pt: &PerThread<'_>, trait_decl: DeclId) -> bool {
    pt.fcu.trait_impl_kind(trait_decl) == ImplPhase::Comptime
}

pub fn impl_matches_trait(pt: &PerThread<'_>, trait_decl: DeclId, phase: ImplPhase) -> bool {
    pt.fcu.trait_impl_kind(trait_decl) == phase
}

/// Result of selecting a trait source for an unqualified member call (e.g. `x.eq(y)`) across
/// multiple candidate traits in scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberSourceSelection {
    /// Unique winning trait + selected impl.
    Selected {
        trait_id: DeclId,
        selected: SelectedImpl,
    },
    /// Ambiguous across multiple distinct traits (never broken by structural precision!).
    AmbiguousTraits(SmallVec<[DeclId; 4]>),
    /// A single trait matched, but its impl selection was ambiguous or pending.
    TraitSelection(DeclId, ImplSelection),
    /// No trait in scope supplies this member for `subject`.
    NotFound,
}

/// Search the preferred group first. A pending or failed probe cannot
/// establish absence, even if another source is immediately applicable.
#[allow(clippy::too_many_arguments)]
pub fn select_member_trait_source<'bump>(
    pt: &mut PerThread<'_>,
    arena: &mut InferenceArena<'bump>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    candidate_traits: &[DeclId],
    query_subject: InferTermId,
    phase: QueryPhase,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> MemberSourceSelection {
    let comptime = phase == QueryPhase::Comptime;
    for group in [comptime, !comptime] {
        let mut winners = SmallVec::<[DeclId; 4]>::new();
        let mut sole = None;
        for (i, &trait_id) in candidate_traits.iter().enumerate() {
            if candidate_traits[..i].contains(&trait_id) || is_comptime_trait(pt, trait_id) != group
            {
                continue;
            }
            match select_impl(
                pt,
                arena,
                qctx,
                caps,
                trait_id,
                query_subject,
                &[],
                phase,
                ptc,
                budget,
            ) {
                ImplSelection::Selected(s) => {
                    winners.push(trait_id);
                    sole = Some(s);
                }
                ImplSelection::NotFound => {}
                other => return MemberSourceSelection::TraitSelection(trait_id, other),
            }
        }
        if winners.len() > 1 {
            return MemberSourceSelection::AmbiguousTraits(winners);
        }
        if let Some(selected) = sole {
            return MemberSourceSelection::Selected {
                trait_id: selected.trait_id,
                selected,
            };
        }
    }
    MemberSourceSelection::NotFound
}

// ── Inherent Member Lookup (`FrozenInherentIndex`) ──────────────────────────

/// Lookup inherent methods/consts for `(subject, name)` via `Fcu::inherent_index`,
/// automatically recording `Dependee::InherentSet { head, name }` on `PerThread`.
pub fn resolve_inherent_members(
    pt: &mut PerThread<'_>,
    arena: &InferenceArena<'_>,
    subject: InferTermId,
    name: SymId,
) -> Vec<DeclId> {
    let head = pt
        .fcu
        .canonicalize_type_head(type_head_key_of_infer(arena, &pt.fcu.pool, subject));
    pt.record_dep(Dependee::InherentSet { head, name });
    pt.fcu.inherent_index.lookup(head, name)
}
