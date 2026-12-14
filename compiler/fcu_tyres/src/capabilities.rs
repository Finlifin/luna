//! Capability (`requires T :- Trait<args>`) discharge, lexical assumption closure,
//! super-trait expansion, and recursive cycle/budget protection.
//!
//! Enforces `docs/compilation/candidate-solving.md`:
//! - A recursive goal is NEVER evidence for itself (`CapabilityOutcome::Cycle`).
//! - Fuel exhaustion returns `CapabilityOutcome::BudgetExhausted` — NEVER `Unsatisfied`.
//! - `dyn Trait<args>` inherently satisfies `Trait<args>`.

use fcu::{DeclId, PerThread, TermId, TypeRef, UnitExecutor};
use semantic_pool::{BumpArena, InferenceArena, MetaId, TermData, subst_term};
use smallvec::SmallVec;

use crate::codec::{ClauseItem, decode_clauses};
use crate::error::{Budget, QueryPhase};
use crate::impl_select::{ImplQueryContext, ImplSelection, select_impl_with_caps};
use crate::ptc_bridge::{PtcDecision, PtcOracle};

/// A concrete or parametric capability goal `subject :- trait_id<trait_args>` in `phase`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TraitGoal {
    pub subject: TypeRef,
    pub trait_id: DeclId,
    pub trait_args: SmallVec<[TermId; 4]>,
    pub phase: QueryPhase,
}

impl TraitGoal {
    #[inline]
    pub fn new(
        subject: TypeRef,
        trait_id: DeclId,
        trait_args: SmallVec<[TermId; 4]>,
        phase: QueryPhase,
    ) -> Self {
        Self {
            subject,
            trait_id,
            trait_args,
            phase,
        }
    }
}

/// Lexical capability assumption environment (e.g. `where T, requires T :- Clone`).
#[derive(Clone, Debug, Default)]
pub struct CapabilityEnv {
    assumptions: Vec<TraitGoal>,
}

impl CapabilityEnv {
    #[inline]
    pub fn new() -> Self {
        Self {
            assumptions: Vec::new(),
        }
    }

    #[inline]
    pub fn push(&mut self, goal: TraitGoal) {
        if !self.assumptions.contains(&goal) {
            self.assumptions.push(goal);
        }
    }

    #[inline]
    pub fn assumptions(&self) -> &[TraitGoal] {
        &self.assumptions
    }

    #[inline]
    pub fn checkpoint(&self) -> usize {
        self.assumptions.len()
    }

    #[inline]
    pub fn rollback(&mut self, len: usize) {
        self.assumptions.truncate(len);
    }

    /// Keep the bound subjects in signature coordinates. Both callers and
    /// body verification need the same closure before substituting a type.
    pub fn from_signature(pt: &PerThread<'_>, caps: fcu::ExtraSlice) -> Self {
        let mut env = Self::new();
        for clause in decode_clauses(&pt.fcu.pool, caps) {
            if let ClauseItem::TraitBound {
                subject,
                trait_id,
                trait_args,
            } = clause
            {
                env.push(TraitGoal::new(
                    TypeRef::from_closed(subject),
                    trait_id,
                    trait_args.into_iter().collect(),
                    QueryPhase::Runtime,
                ));
            }
        }
        env
    }

    pub fn exact_use_inputs(&self, pt: &PerThread<'_>) -> SmallVec<[TermId; 4]> {
        Self::exact_inputs(pt, &self.expand_super_traits(pt))
    }

    fn exact_inputs(
        pt: &PerThread<'_>,
        expanded: &[(usize, TraitGoal, Option<DeclId>)],
    ) -> SmallVec<[TermId; 4]> {
        expanded
            .iter()
            .filter(|(_, g, _)| {
                pt.fcu.protocols.linear_trait == Some(g.trait_id)
                    && !expanded.iter().any(|(_, other, _)| {
                        other.subject == g.subject
                            && pt.fcu.protocols.once_trait == Some(other.trait_id)
                    })
            })
            .map(|(_, g, _)| g.subject.core)
            .collect()
    }

    /// Expand all lexical assumptions through declared `TraitHeaderData::super_capabilities`
    /// with cycle detection (so cyclic super-traits never infinite-loop).
    pub fn expand_super_traits(
        &self,
        pt: &PerThread<'_>,
    ) -> Vec<(usize, TraitGoal, Option<DeclId>)> {
        let pool = &pt.fcu.pool;
        let mut expanded: Vec<(usize, TraitGoal, Option<DeclId>)> = Vec::new();
        let mut worklist: Vec<(usize, TraitGoal, Option<DeclId>)> = self
            .assumptions
            .iter()
            .enumerate()
            .map(|(i, g)| (i, g.clone(), None))
            .collect();

        let mut depth_guard = 0usize;
        while let Some((orig_idx, goal, via_super)) = worklist.pop() {
            depth_guard += 1;
            if depth_guard > 256 {
                break;
            }
            if expanded.iter().any(|(_, g, _)| g == &goal) {
                continue;
            }
            expanded.push((orig_idx, goal.clone(), via_super));

            // Read super-capabilities from `fcu.decls.traits`.
            if let Some(trait_hdr) = pt.fcu.decls.traits.get(goal.trait_id.0) {
                // Build substitution frame: [Self, trait_arg_0, trait_arg_1, ...]
                let mut subst_frame: SmallVec<[TermId; 4]> =
                    SmallVec::with_capacity(1 + goal.trait_args.len());
                subst_frame.push(goal.subject.core);
                subst_frame.extend_from_slice(&goal.trait_args);

                for clause in decode_clauses(pool, trait_hdr.super_capabilities) {
                    if let ClauseItem::TraitBound {
                        subject,
                        trait_id: super_trait,
                        trait_args: super_args,
                    } = clause
                    {
                        let raw_subj = if matches!(
                            pool.view(subject),
                            TermData::Rigid { decl, .. } if decl == goal.trait_id
                        ) {
                            goal.subject.core
                        } else {
                            subst_term(pool, pt.tid, subject, 0, &subst_frame)
                        };
                        let inst_subj = raw_subj;
                        let inst_args: SmallVec<[TermId; 4]> = super_args
                            .iter()
                            .map(|&a| {
                                if matches!(
                                    pool.view(a),
                                    TermData::Rigid { decl, .. } if decl == goal.trait_id
                                ) {
                                    goal.subject.core
                                } else {
                                    subst_term(pool, pt.tid, a, 0, &subst_frame)
                                }
                            })
                            .collect();
                        let super_goal = TraitGoal {
                            subject: TypeRef::new(inst_subj, goal.subject.env),
                            trait_id: super_trait,
                            trait_args: inst_args,
                            phase: goal.phase,
                        };
                        if !expanded.iter().any(|(_, g, _)| g == &super_goal) {
                            worklist.push((orig_idx, super_goal, Some(goal.trait_id)));
                        }
                    }
                }
            }
        }
        expanded
    }
}

/// Replayable witness proving a [`TraitGoal`] was satisfied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapabilityWitness {
    /// Every value can be transferred exactly once, including affine values.
    LinearTransfer,
    /// Satisfied by lexical `requires` assumption `index` (possibly via a super-trait edge).
    Given {
        assumption_index: usize,
        via_super: Option<DeclId>,
    },
    /// Satisfied by a selected implementation and its recursively discharged `requires` clauses.
    Impl {
        impl_decl: DeclId,
        subst_args: SmallVec<[TypeRef; 4]>,
        sub_witnesses: Vec<CapabilityWitness>,
    },
    /// `dyn Trait<args>` inherently satisfies `Trait<args>`.
    TraitObjectSelf { interface: DeclId },
    /// Proved by `PtcOracle` from lexical type propositions.
    PtcProved,
}

/// Outcome of discharging a capability goal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapabilityOutcome {
    Satisfied(CapabilityWitness),
    Pending(SmallVec<[MetaId; 4]>),
    Ambiguous {
        trait_id: DeclId,
        candidates: SmallVec<[DeclId; 4]>,
    },
    Unsatisfied,
    Cycle,
    BudgetExhausted,
}

/// Discharge a [`TraitGoal`] using lexical assumptions, `dyn Trait` reflexivity, PTC premises,
/// and `Fcu::impl_index` selection (recursively discharging the selected impl's `requires` clauses).
pub fn discharge_trait_goal<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    goal: &TraitGoal,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> CapabilityOutcome {
    let mut active_goals = Vec::new();
    discharge_trait_goal_inner(pt, exec, qctx, caps, goal, &mut active_goals, ptc, budget)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn discharge_trait_goal_inner<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    goal: &TraitGoal,
    active_goals: &mut Vec<TraitGoal>,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> CapabilityOutcome {
    if budget.tick(active_goals.len()).is_err() {
        return CapabilityOutcome::BudgetExhausted;
    }

    // 1. Cycle detection: a recursive goal is NEVER evidence for itself!
    if active_goals.contains(goal) {
        return CapabilityOutcome::Cycle;
    }

    // 2. Check lexical `requires` assumptions (including expanded super-traits).
    let expanded = caps.expand_super_traits(pt);
    for (idx, assumed, via_super) in &expanded {
        if assumed.trait_id == goal.trait_id
            && assumed.trait_args.len() == goal.trait_args.len()
            && assumed.phase == goal.phase
        {
            let subj_eq = assumed.subject == goal.subject
                || matches!(
                    ptc.prove_type_eq(assumed.subject, goal.subject, budget),
                    PtcDecision::Valid
                );
            if subj_eq {
                let mut args_eq = true;
                for (&a, &b) in assumed.trait_args.iter().zip(goal.trait_args.iter()) {
                    if a != b
                        && !matches!(
                            ptc.prove_type_eq(
                                TypeRef::new(a, assumed.subject.env),
                                TypeRef::new(b, goal.subject.env),
                                budget,
                            ),
                            PtcDecision::Valid
                        )
                    {
                        args_eq = false;
                        break;
                    }
                }
                if args_eq {
                    return CapabilityOutcome::Satisfied(CapabilityWitness::Given {
                        assumption_index: *idx,
                        via_super: *via_super,
                    });
                }
            }
        }
    }

    if goal.trait_args.is_empty() {
        if pt.fcu.protocols.linear_trait == Some(goal.trait_id) {
            return CapabilityOutcome::Satisfied(CapabilityWitness::LinearTransfer);
        }
        if pt.fcu.protocols.once_trait == Some(goal.trait_id) {
            let exact = CapabilityEnv::exact_inputs(pt, &expanded);
            if pt.fcu.requires_exact_use(goal.subject.core, &exact) {
                return CapabilityOutcome::Unsatisfied;
            }
        }
    }

    // 3. `dyn Trait<args>` inherently satisfies `Trait<args>`.
    if let TermData::TraitObject { interface, args } = pt.fcu.pool.view(goal.subject.core) {
        if interface == goal.trait_id
            && args.len() == goal.trait_args.len()
            && args.iter().zip(goal.trait_args.iter()).all(|(a, b)| a == b)
        {
            return CapabilityOutcome::Satisfied(CapabilityWitness::TraitObjectSelf { interface });
        }
    }

    // 4. Ask PTC oracle for direct premise entailment.
    match ptc.prove_trait_bound(goal.subject.core, goal.trait_id, &goal.trait_args, budget) {
        PtcDecision::Valid => return CapabilityOutcome::Satisfied(CapabilityWitness::PtcProved),
        PtcDecision::BudgetExhausted => return CapabilityOutcome::BudgetExhausted,
        PtcDecision::Refuted | PtcDecision::Unknown => {}
    }

    // 5. Select a matching implementation from `Fcu::impl_index` + overlays, guarding recursion.
    active_goals.push(goal.clone());
    let bump = BumpArena::new();
    let mut arena = InferenceArena::new(&bump);
    let subj_infer = arena.frozen(goal.subject);
    let arg_infers: SmallVec<[_; 4]> = goal
        .trait_args
        .iter()
        .map(|&a| arena.frozen(TypeRef::new(a, goal.subject.env)))
        .collect();

    let selection = select_impl_with_caps(
        pt,
        exec,
        &mut arena,
        qctx,
        caps,
        goal.trait_id,
        subj_infer,
        &arg_infers,
        goal.phase,
        active_goals,
        ptc,
        budget,
    );
    active_goals.pop();

    match selection {
        ImplSelection::Selected(sel) => CapabilityOutcome::Satisfied(CapabilityWitness::Impl {
            impl_decl: sel.impl_decl,
            subst_args: sel.subst_args,
            sub_witnesses: sel.witnesses,
        }),
        ImplSelection::Pending { blocked_on, .. } => CapabilityOutcome::Pending(blocked_on),
        ImplSelection::Ambiguous {
            trait_id,
            candidates,
            ..
        } => CapabilityOutcome::Ambiguous {
            trait_id,
            candidates,
        },
        ImplSelection::BudgetExhausted => CapabilityOutcome::BudgetExhausted,
        ImplSelection::NotFound
        | ImplSelection::MissingPhase { .. }
        | ImplSelection::ElabError(_) => CapabilityOutcome::Unsatisfied,
    }
}

/// Discharge a list of instantiated `requires` [`ClauseItem`]s (from an `impl` or generic fn).
#[allow(clippy::too_many_arguments)]
pub fn discharge_clauses<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    clauses: &[ClauseItem],
    subst_args: &[TypeRef],
    phase: QueryPhase,
    active_goals: &mut Vec<TraitGoal>,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> Result<Vec<CapabilityWitness>, CapabilityOutcome> {
    let core_args: SmallVec<[TermId; 4]> = subst_args.iter().map(|tr| tr.core).collect();
    let default_env = subst_args
        .iter()
        .find(|tr| tr.env != fcu::RuntimeEnvId::EMPTY)
        .map(|tr| tr.env)
        .unwrap_or(fcu::RuntimeEnvId::EMPTY);
    let normalize = |pt: &mut PerThread<'_>, term: TermId| -> TermId {
        match exec {
            Some(e) => e.normalize_term(pt, term),
            None => term,
        }
    };

    let mut witnesses = Vec::new();
    for clause in clauses {
        match clause {
            ClauseItem::TraitArg(_) | ClauseItem::NotTraitBound { .. } => {}
            ClauseItem::TraitBound {
                subject,
                trait_id,
                trait_args,
            } => {
                let raw_subj = if core_args.is_empty() {
                    *subject
                } else {
                    subst_term(&pt.fcu.pool, pt.tid, *subject, 0, &core_args)
                };
                let inst_subj = normalize(pt, raw_subj);
                let mut inst_args: SmallVec<[TermId; 4]> =
                    SmallVec::with_capacity(trait_args.len());
                for &a in trait_args {
                    let raw_a = if core_args.is_empty() {
                        a
                    } else {
                        subst_term(&pt.fcu.pool, pt.tid, a, 0, &core_args)
                    };
                    inst_args.push(normalize(pt, raw_a));
                }
                let sub_goal = TraitGoal {
                    subject: TypeRef::new(inst_subj, default_env),
                    trait_id: *trait_id,
                    trait_args: inst_args,
                    phase,
                };
                match discharge_trait_goal_inner(
                    pt,
                    exec,
                    qctx,
                    caps,
                    &sub_goal,
                    active_goals,
                    ptc,
                    budget,
                ) {
                    CapabilityOutcome::Satisfied(w) => witnesses.push(w),
                    other => return Err(other),
                }
            }
            ClauseItem::TypeEq { left, right } => {
                let raw_l = if core_args.is_empty() {
                    *left
                } else {
                    subst_term(&pt.fcu.pool, pt.tid, *left, 0, &core_args)
                };
                let raw_r = if core_args.is_empty() {
                    *right
                } else {
                    subst_term(&pt.fcu.pool, pt.tid, *right, 0, &core_args)
                };
                let l = normalize(pt, raw_l);
                let r = normalize(pt, raw_r);
                let tl = TypeRef::new(l, default_env);
                let tr = TypeRef::new(r, default_env);
                if tl != tr {
                    match ptc.prove_type_eq(tl, tr, budget) {
                        PtcDecision::Valid => witnesses.push(CapabilityWitness::PtcProved),
                        PtcDecision::BudgetExhausted => {
                            return Err(CapabilityOutcome::BudgetExhausted);
                        }
                        PtcDecision::Refuted | PtcDecision::Unknown => {
                            return Err(CapabilityOutcome::Unsatisfied);
                        }
                    }
                }
            }
            ClauseItem::TypeNeq { left, right } => {
                let raw_l = if core_args.is_empty() {
                    *left
                } else {
                    subst_term(&pt.fcu.pool, pt.tid, *left, 0, &core_args)
                };
                let raw_r = if core_args.is_empty() {
                    *right
                } else {
                    subst_term(&pt.fcu.pool, pt.tid, *right, 0, &core_args)
                };
                let l = normalize(pt, raw_l);
                let r = normalize(pt, raw_r);
                let tl = TypeRef::new(l, default_env);
                let tr = TypeRef::new(r, default_env);
                if tl == tr {
                    return Err(CapabilityOutcome::Unsatisfied);
                }
                match ptc.prove_type_neq(tl, tr, budget) {
                    PtcDecision::Valid => witnesses.push(CapabilityWitness::PtcProved),
                    PtcDecision::BudgetExhausted => return Err(CapabilityOutcome::BudgetExhausted),
                    PtcDecision::Refuted | PtcDecision::Unknown => {
                        return Err(CapabilityOutcome::Unsatisfied);
                    }
                }
            }
            ClauseItem::Subtype { sub, sup } => {
                let raw_s = if core_args.is_empty() {
                    *sub
                } else {
                    subst_term(&pt.fcu.pool, pt.tid, *sub, 0, &core_args)
                };
                let raw_u = if core_args.is_empty() {
                    *sup
                } else {
                    subst_term(&pt.fcu.pool, pt.tid, *sup, 0, &core_args)
                };
                let s = normalize(pt, raw_s);
                let u = normalize(pt, raw_u);
                let ts = TypeRef::new(s, default_env);
                let tu = TypeRef::new(u, default_env);
                if ts != tu {
                    match ptc.prove_subtype(ts, tu, budget) {
                        PtcDecision::Valid => witnesses.push(CapabilityWitness::PtcProved),
                        PtcDecision::BudgetExhausted => {
                            return Err(CapabilityOutcome::BudgetExhausted);
                        }
                        PtcDecision::Refuted | PtcDecision::Unknown => {
                            return Err(CapabilityOutcome::Unsatisfied);
                        }
                    }
                }
            }
            ClauseItem::ComptimePred { expr, expected } => {
                let raw_e = if core_args.is_empty() {
                    *expr
                } else {
                    subst_term(&pt.fcu.pool, pt.tid, *expr, 0, &core_args)
                };
                let e = normalize(pt, raw_e);
                if let semantic_pool::TermData::ValBool(actual) = pt.fcu.pool.view(e) {
                    if actual != *expected {
                        return Err(CapabilityOutcome::Unsatisfied);
                    }
                }
            }
        }
    }
    Ok(witnesses)
}
