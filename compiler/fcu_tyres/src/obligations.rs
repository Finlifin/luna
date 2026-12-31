//! Unit-local candidate-owned obligation queue (`ObligationQueue`) with O(1)
//! checkpoint/rollback and cooperative fixpoint solving.
//!
//! Zero global `AtomicU64` counters; all `ObligationId(u32)` handles are dense within the
//! owning `ObligationQueue` / `UnitElab`.

use fcu::{DeclId, PerThread, TermId, TypeRef, UnitExecutor};
use semantic_pool::{InferTermId, InferenceArena, MetaId};
use smallvec::SmallVec;

use crate::associated::{AssocQuery, AssocResolution, project_associated_type};
use crate::capabilities::{CapabilityEnv, CapabilityOutcome, TraitGoal, discharge_trait_goal};
use crate::error::{Budget, QueryPhase, UnifyError};
use crate::impl_select::ImplQueryContext;
use crate::ptc_bridge::{PtcDecision, PtcOracle};
use crate::unify::{UnifyOptions, collect_unresolved_metas, freeze_type_ref, unify_with_ptc};

/// Dense unit-local obligation handle.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObligationId(pub u32);

/// A deferred semantic obligation waiting inside a call/expression candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Obligation {
    /// Two inference terms must unify (or be proved equal by PTC).
    TypeEq {
        left: InferTermId,
        right: InferTermId,
    },
    /// `sub <: sup` subtype obligation.
    Subtype { sub: InferTermId, sup: InferTermId },
    /// Trait capability bound `subject :- trait_id<trait_args>` in `phase`.
    TraitBound {
        subject: InferTermId,
        trait_id: DeclId,
        trait_args: SmallVec<[InferTermId; 2]>,
        phase: QueryPhase,
    },
    /// Associated type projection `subject.as(trait_id<trait_args>).member == expected`.
    AssocProjection {
        subject: InferTermId,
        trait_id: DeclId,
        member: DeclId,
        trait_args: SmallVec<[InferTermId; 2]>,
        expected: InferTermId,
        phase: QueryPhase,
    },
}

/// Failure reason recorded when an obligation is definitively refuted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObligationError {
    Unify(UnifyError),
    SubtypeFailed {
        sub: TypeRef,
        sup: TypeRef,
    },
    TraitUnsatisfied {
        trait_id: DeclId,
        subject: TypeRef,
    },
    TraitAmbiguous {
        trait_id: DeclId,
        candidates: SmallVec<[DeclId; 4]>,
    },
    AssocNotFound {
        trait_id: DeclId,
        member: DeclId,
    },
    Cycle,
    BudgetExhausted,
    ElabError(fcu::ElabError),
}

/// Current status of a queued obligation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObligationStatus {
    Pending { blocked_on: SmallVec<[MetaId; 4]> },
    Satisfied,
    Failed(ObligationError),
}

#[derive(Clone, Debug)]
struct ObligationSlot {
    obligation: Obligation,
    status: ObligationStatus,
}

/// Zero-allocation checkpoint for rolling back an [`ObligationQueue`] in O(writes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObligationCheckpoint {
    slots_len: usize,
    undo_len: usize,
}

/// Summary outcome of running [`ObligationQueue::solve_fixpoint`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SolveOutcome {
    /// Every queued obligation was discharged cleanly.
    AllSatisfied,
    /// No failures, but one or more obligations remain blocked on unresolved metas.
    Pending {
        pending_ids: SmallVec<[ObligationId; 4]>,
        blocked_on: SmallVec<[MetaId; 4]>,
    },
    /// One or more obligations definitively failed.
    Failed {
        id: ObligationId,
        error: ObligationError,
    },
    /// Deterministic fuel exhausted.
    BudgetExhausted,
}

/// Unit-local rollback-capable obligation queue.
#[derive(Clone, Debug, Default)]
pub struct ObligationQueue {
    slots: Vec<ObligationSlot>,
    undo_log: Vec<(usize, ObligationStatus)>,
}

impl ObligationQueue {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Push a new pending obligation and return its dense [`ObligationId`].
    pub fn push(&mut self, obligation: Obligation) -> ObligationId {
        let id = ObligationId(self.slots.len() as u32);
        self.slots.push(ObligationSlot {
            obligation,
            status: ObligationStatus::Pending {
                blocked_on: SmallVec::new(),
            },
        });
        id
    }

    #[inline]
    pub fn status(&self, id: ObligationId) -> &ObligationStatus {
        &self.slots[id.0 as usize].status
    }

    #[inline]
    pub fn checkpoint(&self) -> ObligationCheckpoint {
        ObligationCheckpoint {
            slots_len: self.slots.len(),
            undo_len: self.undo_log.len(),
        }
    }

    /// O(writes) rollback restoring all modified statuses and truncating newly pushed obligations.
    pub fn rollback(&mut self, cp: ObligationCheckpoint) {
        while self.undo_log.len() > cp.undo_len {
            let (idx, prev) = self.undo_log.pop().expect("undo entry");
            if idx < cp.slots_len {
                self.slots[idx].status = prev;
            }
        }
        self.slots.truncate(cp.slots_len);
    }

    #[inline]
    pub fn commit(&mut self, _cp: ObligationCheckpoint) {}

    fn set_status(&mut self, idx: usize, new_status: ObligationStatus) {
        if self.slots[idx].status != new_status {
            let prev = std::mem::replace(&mut self.slots[idx].status, new_status);
            self.undo_log.push((idx, prev));
        }
    }

    /// Run cooperative fixpoint solving until all obligations are satisfied, a failure occurs,
    /// or no further progress can be made (genuine pending metas).
    #[allow(clippy::too_many_arguments)]
    pub fn solve_fixpoint<'bump, E: UnitExecutor>(
        &mut self,
        pt: &mut PerThread<'_>,
        exec: Option<&E>,
        arena: &mut InferenceArena<'bump>,
        qctx: &ImplQueryContext<'_>,
        caps: &CapabilityEnv,
        ptc: &mut dyn PtcOracle,
        budget: &mut Budget,
    ) -> SolveOutcome {
        let max_rounds = 64usize;
        for _round in 0..max_rounds {
            let mut made_progress = false;

            for idx in 0..self.slots.len() {
                if !matches!(self.slots[idx].status, ObligationStatus::Pending { .. }) {
                    continue;
                }
                if budget.charge(1).is_err() {
                    return SolveOutcome::BudgetExhausted;
                }

                let ob = self.slots[idx].obligation.clone();
                let next_status = match ob {
                    Obligation::TypeEq { left, right } => {
                        match unify_with_ptc(
                            arena,
                            &pt.fcu.pool,
                            pt.tid,
                            left,
                            right,
                            ptc,
                            UnifyOptions::default(),
                            budget,
                        ) {
                            Ok(()) => {
                                made_progress = true;
                                ObligationStatus::Satisfied
                            }
                            Err(UnifyError::BudgetExhausted) => {
                                return SolveOutcome::BudgetExhausted;
                            }
                            Err(UnifyError::ReservedMeta(m)) => ObligationStatus::Pending {
                                blocked_on: SmallVec::from_elem(m, 1),
                            },
                            Err(err) => ObligationStatus::Failed(ObligationError::Unify(err)),
                        }
                    }

                    Obligation::Subtype { sub, sup } => {
                        match (
                            freeze_type_ref(arena, &pt.fcu.pool, pt.tid, sub),
                            freeze_type_ref(arena, &pt.fcu.pool, pt.tid, sup),
                        ) {
                            (Ok(sub_tr), Ok(sup_tr)) => {
                                if sub_tr == sup_tr || sub_tr.core == TermId::NEVER {
                                    made_progress = true;
                                    ObligationStatus::Satisfied
                                } else {
                                    match ptc.prove_subtype(sub_tr, sup_tr, budget) {
                                        PtcDecision::Valid => {
                                            made_progress = true;
                                            ObligationStatus::Satisfied
                                        }
                                        PtcDecision::BudgetExhausted => {
                                            return SolveOutcome::BudgetExhausted;
                                        }
                                        PtcDecision::Refuted | PtcDecision::Unknown => {
                                            ObligationStatus::Failed(
                                                ObligationError::SubtypeFailed {
                                                    sub: sub_tr,
                                                    sup: sup_tr,
                                                },
                                            )
                                        }
                                    }
                                }
                            }
                            _ => {
                                let mut blocked =
                                    collect_unresolved_metas(arena, &pt.fcu.pool, sub);
                                for m in collect_unresolved_metas(arena, &pt.fcu.pool, sup) {
                                    if !blocked.contains(&m) {
                                        blocked.push(m);
                                    }
                                }
                                ObligationStatus::Pending {
                                    blocked_on: blocked,
                                }
                            }
                        }
                    }

                    Obligation::TraitBound {
                        subject,
                        trait_id,
                        trait_args,
                        phase,
                    } => {
                        let subj_frozen = freeze_type_ref(arena, &pt.fcu.pool, pt.tid, subject);
                        let mut args_frozen: SmallVec<[TermId; 4]> =
                            SmallVec::with_capacity(trait_args.len());
                        let mut blocked = SmallVec::new();
                        if subj_frozen.is_err() {
                            blocked.extend(collect_unresolved_metas(arena, &pt.fcu.pool, subject));
                        }
                        for &a in &trait_args {
                            match freeze_type_ref(arena, &pt.fcu.pool, pt.tid, a) {
                                Ok(tr) => args_frozen.push(tr.core),
                                Err(_) => {
                                    for m in collect_unresolved_metas(arena, &pt.fcu.pool, a) {
                                        if !blocked.contains(&m) {
                                            blocked.push(m);
                                        }
                                    }
                                }
                            }
                        }
                        if !blocked.is_empty() {
                            ObligationStatus::Pending {
                                blocked_on: blocked,
                            }
                        } else {
                            let goal = TraitGoal {
                                subject: subj_frozen.unwrap(),
                                trait_id,
                                trait_args: args_frozen,
                                phase,
                            };
                            match discharge_trait_goal(pt, exec, qctx, caps, &goal, ptc, budget) {
                                CapabilityOutcome::Satisfied(_) => {
                                    made_progress = true;
                                    ObligationStatus::Satisfied
                                }
                                CapabilityOutcome::Pending(ms) => {
                                    ObligationStatus::Pending { blocked_on: ms }
                                }
                                CapabilityOutcome::Ambiguous {
                                    trait_id,
                                    candidates,
                                } => ObligationStatus::Failed(ObligationError::TraitAmbiguous {
                                    trait_id,
                                    candidates,
                                }),
                                CapabilityOutcome::Cycle => {
                                    ObligationStatus::Failed(ObligationError::Cycle)
                                }
                                CapabilityOutcome::BudgetExhausted => {
                                    return SolveOutcome::BudgetExhausted;
                                }
                                CapabilityOutcome::ElabError(e) => {
                                    ObligationStatus::Failed(ObligationError::ElabError(e))
                                }
                                CapabilityOutcome::Unsatisfied => {
                                    ObligationStatus::Failed(ObligationError::TraitUnsatisfied {
                                        trait_id,
                                        subject: goal.subject,
                                    })
                                }
                            }
                        }
                    }

                    Obligation::AssocProjection {
                        subject,
                        trait_id,
                        member,
                        trait_args,
                        expected,
                        phase,
                    } => {
                        let subj_frozen = freeze_type_ref(arena, &pt.fcu.pool, pt.tid, subject);
                        let mut args_frozen: SmallVec<[TermId; 4]> =
                            SmallVec::with_capacity(trait_args.len());
                        let mut blocked = SmallVec::new();
                        if subj_frozen.is_err() {
                            blocked.extend(collect_unresolved_metas(arena, &pt.fcu.pool, subject));
                        }
                        for &a in &trait_args {
                            match freeze_type_ref(arena, &pt.fcu.pool, pt.tid, a) {
                                Ok(tr) => args_frozen.push(tr.core),
                                Err(_) => {
                                    for m in collect_unresolved_metas(arena, &pt.fcu.pool, a) {
                                        if !blocked.contains(&m) {
                                            blocked.push(m);
                                        }
                                    }
                                }
                            }
                        }
                        if !blocked.is_empty() {
                            ObligationStatus::Pending {
                                blocked_on: blocked,
                            }
                        } else {
                            let query = AssocQuery {
                                subject: subj_frozen.unwrap(),
                                trait_id,
                                member,
                                trait_args: args_frozen,
                                phase,
                            };
                            match project_associated_type(pt, exec, qctx, caps, &query, ptc, budget)
                            {
                                AssocResolution::Resolved { value, .. }
                                | AssocResolution::Residual(value) => {
                                    let val_inf = arena.frozen(value);
                                    match unify_with_ptc(
                                        arena,
                                        &pt.fcu.pool,
                                        pt.tid,
                                        val_inf,
                                        expected,
                                        ptc,
                                        UnifyOptions::default(),
                                        budget,
                                    ) {
                                        Ok(()) => {
                                            made_progress = true;
                                            ObligationStatus::Satisfied
                                        }
                                        Err(UnifyError::BudgetExhausted) => {
                                            return SolveOutcome::BudgetExhausted;
                                        }
                                        Err(err) => {
                                            ObligationStatus::Failed(ObligationError::Unify(err))
                                        }
                                    }
                                }
                                AssocResolution::Pending(ms) => {
                                    ObligationStatus::Pending { blocked_on: ms }
                                }
                                AssocResolution::Ambiguous {
                                    trait_id,
                                    candidates,
                                } => ObligationStatus::Failed(ObligationError::TraitAmbiguous {
                                    trait_id,
                                    candidates,
                                }),
                                AssocResolution::Cycle => {
                                    ObligationStatus::Failed(ObligationError::Cycle)
                                }
                                AssocResolution::BudgetExhausted => {
                                    return SolveOutcome::BudgetExhausted;
                                }
                                AssocResolution::ElabError(e) => {
                                    ObligationStatus::Failed(ObligationError::ElabError(e))
                                }
                                AssocResolution::NotFound => {
                                    ObligationStatus::Failed(ObligationError::AssocNotFound {
                                        trait_id,
                                        member,
                                    })
                                }
                            }
                        }
                    }
                };

                if let ObligationStatus::Failed(err) = next_status {
                    self.set_status(idx, ObligationStatus::Failed(err.clone()));
                    return SolveOutcome::Failed {
                        id: ObligationId(idx as u32),
                        error: err,
                    };
                }
                self.set_status(idx, next_status);
            }

            if !made_progress {
                break;
            }
        }

        // Collect any remaining pending obligations.
        let mut pending_ids = SmallVec::new();
        let mut blocked_on = SmallVec::new();
        for (i, slot) in self.slots.iter().enumerate() {
            if let ObligationStatus::Pending { blocked_on: ref ms } = slot.status {
                pending_ids.push(ObligationId(i as u32));
                for &m in ms {
                    if !blocked_on.contains(&m) {
                        blocked_on.push(m);
                    }
                }
            }
        }

        if pending_ids.is_empty() {
            SolveOutcome::AllSatisfied
        } else {
            SolveOutcome::Pending {
                pending_ids,
                blocked_on,
            }
        }
    }
}
