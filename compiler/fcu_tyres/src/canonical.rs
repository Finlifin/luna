//! Open-goal canonicalization, answer-substitution replay, and cross-transaction
//! dependency revalidation (`docs/compilation/candidate-solving.md` §Pre-Commit Revalidation).
//!
//! Enforces:
//! - Distinct unresolved `MetaId`s in an open trait query are canonicalized in deterministic
//!   left-to-right traversal order while preserving `Sort` and `RuntimeEnvId`.
//! - Cached entries key on both the canonicalized open goal and [`ResolutionWorldStamp`]
//!   (local impl overlay, mounted named impls, lexical capability env, external PTC premises,
//!   and caller package), preventing stale reuse across transaction boundaries or distinct scopes.
//! - Replaying a cached entry re-records every observed `Dependee` edge on `PerThread`,
//!   replays any canonical meta bindings into the caller's active `InferenceArena` transaction
//!   (so rollback cleanly reverts them), and charges the original logical budget cost so warm
//!   caches never alter deterministic budget outcomes.
//! - `BudgetExhausted` and `ElabError` are NEVER cached.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use fcu::{
    DeclId, Dependee, PackageId, PerThread, RuntimeEnvId, Sort, TermId, TypeRef, UnitExecutor,
};
use semantic_pool::{BumpArena, InferTerm, InferTermId, InferenceArena, MetaId, SemanticPool};
use smallvec::SmallVec;

use crate::capabilities::{CapabilityEnv, GoalSearch};
use crate::error::{Budget, COHERENCE_OVERLAP_CODE, QueryPhase, UnifyError};
use crate::impl_select::{ImplQueryContext, ImplSelection, SelectedImpl, select_impl_with_caps};
use crate::matching::type_head_key_of_infer;
use crate::ptc_bridge::PtcOracle;
use crate::unify::{UnifyOptions, freeze_type_ref, resolve_infer_term, unify_with_ptc};

/// Canonical, arena-independent representation of an [`InferTermId`] for open-goal tabling.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CanonicalTerm {
    /// Fully frozen `TypeRef` preserving both `core` and `RuntimeEnvId`.
    Frozen(TypeRef),
    /// Canonicalized unresolved inference variable `0..k` with its semantic [`Sort`].
    CanonVar { index: u32, sort: Sort },
    /// Deferred template instantiation with canonicalized arguments and preserved `RuntimeEnvId`.
    Instantiate {
        template: TermId,
        env: RuntimeEnvId,
        args: Vec<CanonicalTerm>,
    },
}

/// Hashable canonical key for an open or closed trait selection query.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CanonicalGoalKey {
    pub trait_id: DeclId,
    pub subject: CanonicalTerm,
    pub trait_args: SmallVec<[CanonicalTerm; 4]>,
    pub phase: QueryPhase,
}

/// Result of canonicalizing a caller's open query: the hashable [`CanonicalGoalKey`] plus
/// the ordered list of original caller [`MetaId`]s mapped to `CanonVar(0..k)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalOpenGoal {
    pub key: CanonicalGoalKey,
    pub original_metas: SmallVec<[MetaId; 4]>,
}

/// Deterministic fingerprint of the active resolution world and external premise scope.
///
/// Any change to local impl overlays, mounted named impls, lexical capability bounds,
/// external PTC assumptions, or calling package changes this stamp, triggering automatic
/// revalidation / invalidation across transactions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResolutionWorldStamp {
    pub local_overlay_fp: u64,
    pub named_mounts_fp: u64,
    pub caps_fp: u64,
    pub ptc_premise_stamp: u64,
    pub caller_pkg: Option<PackageId>,
}

impl ResolutionWorldStamp {
    pub fn capture(qctx: &ImplQueryContext<'_>, caps: &CapabilityEnv, ptc: &dyn PtcOracle) -> Self {
        Self {
            local_overlay_fp: qctx.local_overlay.fingerprint(),
            named_mounts_fp: qctx.named_mounts.fingerprint(),
            caps_fp: caps.fingerprint(),
            ptc_premise_stamp: ptc.premise_stamp(),
            caller_pkg: qctx.caller_pkg,
        }
    }
}

/// Arena-independent canonical outcome for a [`CanonicalGoalKey`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanonicalAnswer {
    Selected {
        selected: SelectedImpl,
        /// Optional frozen bindings inferred for each canonical variable `0..k`.
        meta_bindings: SmallVec<[Option<TypeRef>; 4]>,
    },
    Pending {
        /// Indices into `original_metas` that blocked higher-or-equal-precision candidates.
        blocked_vars: SmallVec<[u32; 4]>,
    },
    Ambiguous {
        trait_id: DeclId,
        precision: u32,
        candidates: SmallVec<[DeclId; 4]>,
    },
    Cycle,
    NotFound,
}

#[derive(Clone, Debug)]
struct CachedCanonicalEntry {
    answer: CanonicalAnswer,
    observed_deps: SmallVec<[Dependee; 4]>,
    logical_cost: usize,
}

/// Canonicalize `query_subject` and `query_trait_args` into a [`CanonicalOpenGoal`].
pub fn canonicalize_open_goal(
    arena: &InferenceArena<'_>,
    pool: &SemanticPool,
    trait_id: DeclId,
    query_subject: InferTermId,
    query_trait_args: &[InferTermId],
    phase: QueryPhase,
) -> CanonicalOpenGoal {
    let mut original_metas = SmallVec::<[MetaId; 4]>::new();
    let subject = canonicalize_infer_term(arena, pool, query_subject, &mut original_metas, 0);
    let mut trait_args = SmallVec::with_capacity(query_trait_args.len());
    for &arg in query_trait_args {
        trait_args.push(canonicalize_infer_term(
            arena,
            pool,
            arg,
            &mut original_metas,
            0,
        ));
    }
    CanonicalOpenGoal {
        key: CanonicalGoalKey {
            trait_id,
            subject,
            trait_args,
            phase,
        },
        original_metas,
    }
}

fn canonicalize_infer_term(
    arena: &InferenceArena<'_>,
    pool: &SemanticPool,
    id: InferTermId,
    metas: &mut SmallVec<[MetaId; 4]>,
    depth: u32,
) -> CanonicalTerm {
    if depth >= 64 {
        return CanonicalTerm::Frozen(TypeRef::from_closed(TermId::ANY_TYPE));
    }
    let resolved = resolve_infer_term(arena, pool, id, 64);
    match arena.term(resolved) {
        InferTerm::Frozen(tr) => CanonicalTerm::Frozen(tr),
        InferTerm::Meta(meta) => {
            let index = match metas.iter().position(|&m| m == meta) {
                Some(i) => i as u32,
                None => {
                    let i = metas.len() as u32;
                    metas.push(meta);
                    i
                }
            };
            CanonicalTerm::CanonVar {
                index,
                sort: arena.meta_sort(meta),
            }
        }
        InferTerm::Instantiate {
            template,
            env,
            args,
        } => {
            let mut cargs = Vec::with_capacity(args.len());
            for &a in args {
                cargs.push(canonicalize_infer_term(arena, pool, a, metas, depth + 1));
            }
            CanonicalTerm::Instantiate {
                template,
                env,
                args: cargs,
            }
        }
    }
}

fn instantiate_canonical_term<'bump>(
    arena: &mut InferenceArena<'bump>,
    term: &CanonicalTerm,
    canon_metas: &[MetaId],
) -> InferTermId {
    match term {
        CanonicalTerm::Frozen(tr) => arena.frozen(*tr),
        CanonicalTerm::CanonVar { index, .. } => arena.meta_term(canon_metas[*index as usize]),
        CanonicalTerm::Instantiate {
            template,
            env,
            args,
        } => {
            let inst_args: SmallVec<[InferTermId; 4]> = args
                .iter()
                .map(|a| instantiate_canonical_term(arena, a, canon_metas))
                .collect();
            arena.instantiate(*template, *env, &inst_args)
        }
    }
}

fn collect_canonical_var_sorts(term: &CanonicalTerm, sorts: &mut SmallVec<[Sort; 4]>) {
    match term {
        CanonicalTerm::Frozen(_) => {}
        CanonicalTerm::CanonVar { index, sort } => {
            let idx = *index as usize;
            if idx >= sorts.len() {
                sorts.resize(idx + 1, Sort::Type);
            }
            sorts[idx] = *sort;
        }
        CanonicalTerm::Instantiate { args, .. } => {
            for a in args {
                collect_canonical_var_sorts(a, sorts);
            }
        }
    }
}

/// Cross-transaction validated cache of canonical open & closed trait selections.
///
/// Keyed by `(CanonicalGoalKey, ResolutionWorldStamp)` so local overlays, mounted named impls,
/// lexical assumptions, external PTC premises, and runtime environment identities are always
/// revalidated before reuse.
#[derive(Clone, Debug, Default)]
pub struct ValidatedSelectionCache {
    entries: HashMap<(CanonicalGoalKey, ResolutionWorldStamp), CachedCanonicalEntry>,
    pub hits: usize,
    pub misses: usize,
}

impl ValidatedSelectionCache {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.hits = 0;
        self.misses = 0;
    }

    /// Resolve an open or closed trait query with canonicalization, dependency revalidation,
    /// deterministic budget accounting, and transactional answer replay.
    #[allow(clippy::too_many_arguments)]
    pub fn select<'bump, E: UnitExecutor>(
        &mut self,
        pt: &mut PerThread<'_>,
        exec: Option<&E>,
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
        let open = canonicalize_open_goal(
            arena,
            &pt.fcu.pool,
            trait_id,
            query_subject,
            query_trait_args,
            phase,
        );
        let stamp = ResolutionWorldStamp::capture(qctx, caps, ptc);
        let cache_key = (open.key.clone(), stamp);

        if let Some(entry) = self.entries.get(&cache_key) {
            self.hits += 1;
            // Re-record every observed incremental dependency edge!
            for &dep in &entry.observed_deps {
                pt.record_dep(dep);
            }
            // Charge the exact logical work of the original proof so a warm cache
            // NEVER succeeds under a smaller budget than a cold solver!
            if budget.charge(entry.logical_cost).is_err() {
                return ImplSelection::BudgetExhausted;
            }
            return replay_canonical_answer(
                arena,
                &pt.fcu.pool,
                pt.tid,
                trait_id,
                &open.original_metas,
                &entry.answer,
                ptc,
                budget,
            );
        }

        self.misses += 1;

        // Solve in an isolated canonical `InferenceArena` so the cached answer is purely
        // expressed in canonical variable coordinates `0..k`.
        let mut var_sorts = SmallVec::<[Sort; 4]>::new();
        collect_canonical_var_sorts(&open.key.subject, &mut var_sorts);
        for a in &open.key.trait_args {
            collect_canonical_var_sorts(a, &mut var_sorts);
        }

        let bump = BumpArena::new();
        let mut canon_arena = InferenceArena::new(&bump);
        let mut canon_metas = SmallVec::<[MetaId; 4]>::with_capacity(var_sorts.len());
        for sort in var_sorts {
            canon_metas.push(canon_arena.fresh_meta(sort, false));
        }

        let canon_subj =
            instantiate_canonical_term(&mut canon_arena, &open.key.subject, &canon_metas);
        let canon_args: SmallVec<[InferTermId; 4]> = open
            .key
            .trait_args
            .iter()
            .map(|a| instantiate_canonical_term(&mut canon_arena, a, &canon_metas))
            .collect();

        let head = pt.fcu.canonicalize_type_head(type_head_key_of_infer(
            &canon_arena,
            &pt.fcu.pool,
            canon_subj,
        ));
        let mut observed_deps = SmallVec::<[Dependee; 4]>::new();
        observed_deps.push(Dependee::ImplSet { trait_id, head });
        observed_deps.push(Dependee::BlanketImplSet(trait_id));
        if head.kind == fcu::TypeHeadKind::Any {
            for &extra_head in qctx.extra_candidate_heads {
                observed_deps.push(Dependee::ImplSet {
                    trait_id,
                    head: extra_head,
                });
            }
        }

        let steps_before = budget.steps;
        let mut search = GoalSearch::default();
        let raw_sel = select_impl_with_caps(
            pt,
            exec,
            &mut canon_arena,
            qctx,
            caps,
            trait_id,
            canon_subj,
            &canon_args,
            phase,
            &mut search,
            ptc,
            budget,
        );
        let logical_cost = steps_before.saturating_sub(budget.steps).max(1);

        let answer = match raw_sel {
            ImplSelection::Selected(selected) => {
                let mut meta_bindings = SmallVec::with_capacity(canon_metas.len());
                for &cm in &canon_metas {
                    let term = canon_arena.meta_term(cm);
                    let bound = freeze_type_ref(&canon_arena, &pt.fcu.pool, pt.tid, term).ok();
                    meta_bindings.push(bound);
                }
                CanonicalAnswer::Selected {
                    selected,
                    meta_bindings,
                }
            }
            ImplSelection::Pending { blocked_on, .. } => {
                let mut blocked_vars = SmallVec::new();
                for m in blocked_on {
                    if let Some(idx) = canon_metas.iter().position(|&cm| cm == m) {
                        blocked_vars.push(idx as u32);
                    }
                }
                CanonicalAnswer::Pending { blocked_vars }
            }
            ImplSelection::Ambiguous {
                trait_id: amb_tr,
                precision,
                candidates,
                ..
            } => CanonicalAnswer::Ambiguous {
                trait_id: amb_tr,
                precision,
                candidates,
            },
            ImplSelection::Cycle => CanonicalAnswer::Cycle,
            ImplSelection::NotFound => CanonicalAnswer::NotFound,
            // NEVER cache BudgetExhausted or ElabError!
            ImplSelection::BudgetExhausted => return ImplSelection::BudgetExhausted,
            ImplSelection::ElabError(e) => return ImplSelection::ElabError(e),
        };

        self.entries.insert(
            cache_key,
            CachedCanonicalEntry {
                answer: answer.clone(),
                observed_deps,
                logical_cost,
            },
        );

        replay_canonical_answer(
            arena,
            &pt.fcu.pool,
            pt.tid,
            trait_id,
            &open.original_metas,
            &answer,
            ptc,
            budget,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn replay_canonical_answer<'bump>(
    arena: &mut InferenceArena<'bump>,
    pool: &SemanticPool,
    tid: fcu::ThreadId,
    query_trait_id: DeclId,
    original_metas: &[MetaId],
    answer: &CanonicalAnswer,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> ImplSelection {
    match answer {
        CanonicalAnswer::Selected {
            selected,
            meta_bindings,
        } => {
            // Replay any canonical variable bindings into the caller's active arena transaction.
            for (i, binding) in meta_bindings.iter().enumerate() {
                if let Some(bound_tr) = binding
                    && let Some(&orig_meta) = original_metas.get(i)
                {
                    let lhs = arena.meta_term(orig_meta);
                    let rhs = arena.frozen(*bound_tr);
                    match unify_with_ptc(
                        arena,
                        pool,
                        tid,
                        lhs,
                        rhs,
                        ptc,
                        UnifyOptions::default(),
                        budget,
                    ) {
                        Ok(()) => {}
                        Err(UnifyError::BudgetExhausted) => {
                            return ImplSelection::BudgetExhausted;
                        }
                        Err(UnifyError::ReservedMeta(m)) => {
                            return ImplSelection::Pending {
                                trait_id: query_trait_id,
                                blocked_on: SmallVec::from_elem(m, 1),
                            };
                        }
                        Err(_) => return ImplSelection::NotFound,
                    }
                }
            }
            ImplSelection::Selected(selected.clone())
        }
        CanonicalAnswer::Pending { blocked_vars } => {
            let mut blocked_on = SmallVec::new();
            for &v in blocked_vars {
                if let Some(&orig) = original_metas.get(v as usize) {
                    if !blocked_on.contains(&orig) {
                        blocked_on.push(orig);
                    }
                }
            }
            ImplSelection::Pending {
                trait_id: query_trait_id,
                blocked_on,
            }
        }
        CanonicalAnswer::Ambiguous {
            trait_id,
            precision,
            candidates,
        } => ImplSelection::Ambiguous {
            trait_id: *trait_id,
            precision: *precision,
            candidates: candidates.clone(),
            code: COHERENCE_OVERLAP_CODE,
        },
        CanonicalAnswer::Cycle => ImplSelection::Cycle,
        CanonicalAnswer::NotFound => ImplSelection::NotFound,
    }
}

/// Deterministic FNV-1a 64-bit hasher for lightweight world/premise fingerprints.
pub(crate) struct FnvHasher64(u64);

impl FnvHasher64 {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self(0xcbf29ce484222325)
    }

    #[inline]
    pub(crate) fn finish_u64(self) -> u64 {
        self.0
    }
}

impl Hasher for FnvHasher64 {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }
}
