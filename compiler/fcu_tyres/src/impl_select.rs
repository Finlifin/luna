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
//! - Two-phase protocol trait selection (`AGENTS.md` §3: single trait with
//!   `DeclAttrBits::COMPTIME_PHASE` selects comptime impl in comptime context & runtime impl in
//!   runtime context; `pure comptime trait` preferred in comptime unqualified member lookup!).

use fcu::{
    DeclAttrBits, DeclFlags, DeclId, Dependee, ElabError, ImplHeaderData, ImplPhase, ModuleId,
    PerThread, SymId, TypeHeadKey, TypeHeadKind, TypeRef, UnitExecutor,
};
use semantic_pool::{InferTermId, InferenceArena, MetaId};
use smallvec::SmallVec;

use crate::capabilities::{
    CapabilityEnv, CapabilityOutcome, CapabilityWitness, TraitGoal, discharge_clauses,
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
    /// A matching implementation relationship exists, but NOT for the requested phase
    /// (e.g. runtime-only impl queried in comptime context on a `^attrs.comptime_phase` trait).
    MissingPhase {
        trait_id: DeclId,
        matching_impl: DeclId,
        required: QueryPhase,
        available: ImplPhase,
    },
    /// Selection cannot commit yet because a candidate at >= highest applicable precision is
    /// blocked on unresolved inference variables (`Sample<?M>` vs `Sample<i32>`).
    Pending {
        trait_id: DeclId,
        blocked_on: SmallVec<[MetaId; 4]>,
    },
    /// No compatible implementation exists in the current world.
    NotFound,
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
    phase: QueryPhase,
) -> Result<Vec<ImplHeaderData>, ElabError> {
    let mut headers = Vec::new();
    for candidate in collect_candidates(pt, Some(exec), qctx, trait_id, head)? {
        if let Some(header) = fetch_impl_header(pt, Some(exec), candidate.decl)?
            && header.trait_decl == trait_id
            && phase.satisfied_by(header.phase)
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
    let mut active = Vec::new();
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
    let mut active = Vec::new();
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

enum TrialOutcome {
    Applicable(SelectedImpl),
    WrongPhase {
        precision: u32,
        decl: DeclId,
        available: ImplPhase,
    },
    Pending {
        precision: u32,
        blocked_on: SmallVec<[MetaId; 4]>,
    },
    Excluded,
    BudgetExhausted,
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
    active_goals: &mut Vec<TraitGoal>,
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
    let mut wrong_phase: Vec<(u32, DeclId, ImplPhase)> = Vec::new();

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
            active_goals,
            ptc,
            budget,
        );

        match outcome {
            TrialOutcome::Applicable(selected) => applicable.push(selected),
            TrialOutcome::WrongPhase {
                precision,
                decl,
                available,
            } => wrong_phase.push((precision, decl, available)),
            TrialOutcome::Pending {
                precision,
                blocked_on,
            } => pending.push((precision, blocked_on)),
            TrialOutcome::Excluded => {}
            TrialOutcome::BudgetExhausted => return ImplSelection::BudgetExhausted,
        }
    }

    // Determine the highest precision across the unified implementation world
    // (`applicable ∪ pending ∪ wrong_phase`) per `docs/comptime/the-comptime-phases-of-traits.md`:
    // both phases share structural precision ordering, and a more-specific relationship that lacks
    // the requested phase MUST diagnose `MissingPhase` instead of falling back to a coarser impl.
    let max_app_prec = applicable.iter().map(|s| s.precision).max();
    let max_pend_prec = pending.iter().map(|(p, _)| *p).max();
    let max_wrong_prec = wrong_phase.iter().map(|(p, _, _)| *p).max();
    let max_resolved_prec = match (max_app_prec, max_wrong_prec) {
        (Some(a), Some(w)) => Some(a.max(w)),
        (Some(a), None) => Some(a),
        (None, Some(w)) => Some(w),
        (None, None) => None,
    };

    // Flurry candidate-solving rule (`docs/compilation/candidate-solving.md`):
    // NEVER commit a broader candidate if a more-specific or equal-precision candidate is Pending!
    match (max_resolved_prec, max_pend_prec) {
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

    // If the most-specific matching implementation relationship exists ONLY in the OTHER phase,
    // immediately report `MissingPhase` — NEVER fall back to a lower-precision `applicable` impl!
    if let Some(wp) = max_wrong_prec
        && max_app_prec.is_none_or(|ap| wp > ap)
    {
        let (_, matching_impl, available) = wrong_phase
            .into_iter()
            .max_by_key(|(p, _, _)| *p)
            .expect("wrong_phase non-empty");
        return ImplSelection::MissingPhase {
            trait_id,
            matching_impl,
            required: phase,
            available,
        };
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
    active_goals: &mut Vec<TraitGoal>,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> TrialOutcome {
    let pool = &pt.fcu.pool;
    let type_params = decode_param_decls(pool, hdr.type_params);
    let clauses = decode_impl_clauses(pool, hdr.clauses);

    // 0. Reject runtime impls of `pure comptime trait`s and user impls matching closure subjects
    //    (`docs/comptime/the-comptime-phases-of-traits.md` & `docs/type/qualified-types/closure-type.md`).
    if is_pure_comptime_trait(pt, hdr.trait_decl) && hdr.phase != ImplPhase::Comptime {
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

    // 3. Discharge `requires` clauses of this impl before reporting applicability or `WrongPhase`,
    //    so a conditional impl in the other phase whose requirements fail is cleanly `Excluded`
    //    rather than blocking selection with a false `MissingPhase`.
    let phase_matches = phase.satisfied_by(hdr.phase);
    let check_phase = if phase_matches {
        phase
    } else {
        match hdr.phase {
            ImplPhase::Comptime => QueryPhase::Comptime,
            ImplPhase::Runtime | ImplPhase::Both => QueryPhase::Runtime,
        }
    };

    if clauses.requirements.is_empty() {
        if !phase_matches {
            return TrialOutcome::WrongPhase {
                precision,
                decl: cand.decl,
                available: hdr.phase,
            };
        }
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

    match discharge_clauses(
        pt,
        exec,
        qctx,
        caps,
        &clauses.requirements,
        &subst_args,
        check_phase,
        active_goals,
        ptc,
        budget,
    ) {
        Ok(witnesses) => {
            if !phase_matches {
                TrialOutcome::WrongPhase {
                    precision,
                    decl: cand.decl,
                    available: hdr.phase,
                }
            } else {
                TrialOutcome::Applicable(SelectedImpl {
                    impl_decl: cand.decl,
                    trait_id: hdr.trait_decl,
                    phase: hdr.phase,
                    subst_args,
                    precision,
                    source: cand.source,
                    witnesses,
                })
            }
        }
        Err(CapabilityOutcome::Pending(blocked_on)) => TrialOutcome::Pending {
            precision,
            blocked_on,
        },
        Err(CapabilityOutcome::BudgetExhausted) => TrialOutcome::BudgetExhausted,
        Err(_) => TrialOutcome::Excluded,
    }
}

// ── Two-Phase & `pure comptime trait` Cross-Source Priority (`AGENTS.md` §3) ─

/// Returns true if `trait_decl` is declared as a `pure comptime trait` (e.g. `ComptimeEq`).
pub fn is_pure_comptime_trait(pt: &PerThread<'_>, trait_decl: DeclId) -> bool {
    if let Some(sig) = pt.fcu.decls.sigs.get(trait_decl.0) {
        if sig.attrs.contains(DeclAttrBits::PURE_COMPTIME) {
            return true;
        }
    }
    if let Some(meta) = pt.fcu.decls.meta(trait_decl) {
        if meta.flags.contains(DeclFlags::IS_COMPTIME) && meta.flags.contains(DeclFlags::IS_PURE) {
            return true;
        }
    }
    false
}

/// Returns true if `trait_decl` is a single-trait two-phase protocol trait (`^attrs.comptime_phase`).
pub fn is_two_phase_protocol_trait(pt: &PerThread<'_>, trait_decl: DeclId) -> bool {
    pt.fcu
        .decls
        .sigs
        .get(trait_decl.0)
        .is_some_and(|sig| sig.attrs.contains(DeclAttrBits::COMPTIME_PHASE))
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
    /// A single trait matched, but its impl selection was ambiguous / missing-phase / pending.
    TraitSelection(DeclId, ImplSelection),
    /// No trait in scope supplies this member for `subject`.
    NotFound,
}

/// Unqualified trait-member source selection implementing `AGENTS.md` §3 &
/// `docs/traits/implementation-resolution.md` §名称来源:
/// - In `QueryPhase::Comptime`, `pure comptime trait` sources (`Comptime*`) take priority over
///   runtime traits supplying the same member name!
/// - In `QueryPhase::Runtime`, `pure comptime trait` sources are excluded.
/// - Two-phase protocol traits (`^attrs.comptime_phase`) automatically dispatch to their
///   `ImplPhase::Comptime` impl in comptime context and `ImplPhase::Runtime` impl in runtime context.
/// - Distinct traits NEVER compete by structural precision.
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
    // Partition candidate traits by pure-comptime status.
    let mut pure_comptime_matches: Vec<(DeclId, SelectedImpl)> = Vec::new();
    let mut regular_matches: Vec<(DeclId, SelectedImpl)> = Vec::new();
    let mut non_not_found: Vec<(DeclId, ImplSelection)> = Vec::new();

    for &trait_id in candidate_traits {
        let is_pure_ct = is_pure_comptime_trait(pt, trait_id);
        if phase == QueryPhase::Runtime && is_pure_ct {
            continue;
        }
        let sel = select_impl(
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
        );
        match sel {
            ImplSelection::Selected(s) => {
                if is_pure_ct {
                    pure_comptime_matches.push((trait_id, s));
                } else {
                    regular_matches.push((trait_id, s));
                }
            }
            ImplSelection::NotFound => {}
            other => non_not_found.push((trait_id, other)),
        }
    }

    // In comptime context, `pure comptime trait` sources win unconditionally over runtime traits!
    if phase == QueryPhase::Comptime && !pure_comptime_matches.is_empty() {
        return if pure_comptime_matches.len() == 1 {
            let (trait_id, selected) = pure_comptime_matches.into_iter().next().unwrap();
            MemberSourceSelection::Selected { trait_id, selected }
        } else {
            MemberSourceSelection::AmbiguousTraits(
                pure_comptime_matches.into_iter().map(|(t, _)| t).collect(),
            )
        };
    }

    if !regular_matches.is_empty() {
        return if regular_matches.len() == 1 {
            let (trait_id, selected) = regular_matches.into_iter().next().unwrap();
            MemberSourceSelection::Selected { trait_id, selected }
        } else {
            MemberSourceSelection::AmbiguousTraits(
                regular_matches.into_iter().map(|(t, _)| t).collect(),
            )
        };
    }

    if let Some((trait_id, other)) = non_not_found.into_iter().next() {
        return MemberSourceSelection::TraitSelection(trait_id, other);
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
