//! Capability (`requires T :- Trait<args>`) discharge, lexical assumption closure,
//! super-trait expansion, and recursive cycle/budget protection.
//!
//! Enforces `docs/compilation/candidate-solving.md`:
//! - A recursive goal is NEVER evidence for itself (`CapabilityOutcome::Cycle`).
//! - Fuel exhaustion returns `CapabilityOutcome::BudgetExhausted` — NEVER `Unsatisfied`.
//! - `dyn Trait<args>` inherently satisfies `Trait<args>`.

use std::collections::HashMap;
use std::sync::Arc;

use fcu::{
    DeclId, DeclKind, Dependee, PackageId, PerThread, RuntimeEnvId, TermId, TypeRef, UnitExecutor,
};
use semantic_pool::{
    BumpArena, InferTermId, InferenceArena, MetaId, Primitive, TermData, subst_term,
};
use smallvec::SmallVec;

use crate::codec::{ClauseItem, decode_clauses, decode_impl_clauses, decode_param_decls};
use crate::error::{Budget, QueryPhase};
use crate::impl_select::{ImplQueryContext, ImplSelection, ImplSource, select_impl_with_caps};
use crate::matching::type_head_key_of_term;
use crate::ptc_bridge::{PtcDecision, PtcOracle};
use crate::unify::{UnifyOptions, freeze_type_ref, unify_with_ptc};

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

    /// Check a premise without allowing the implementation under validation
    /// to supply its own evidence through another impl's where clauses.
    #[allow(clippy::too_many_arguments)]
    pub fn discharge_requirement<E: UnitExecutor>(
        &self,
        pt: &mut PerThread<'_>,
        exec: Option<&E>,
        qctx: &ImplQueryContext<'_>,
        caps: &CapabilityEnv,
        requirement: &TraitGoal,
        ptc: &mut dyn PtcOracle,
        budget: &mut Budget,
    ) -> CapabilityOutcome {
        let mut search = GoalSearch::default();
        search.seed_forbidden(self.clone());
        discharge_trait_goal_inner(pt, exec, qctx, caps, requirement, &mut search, ptc, budget)
    }

    /// Instantiate the positive requirements of this trait application.
    /// Self has its own rigid identity. Declared parameters start at Bound(0, 0).
    pub fn direct_requirements(
        &self,
        pt: &PerThread<'_>,
        hdr: &fcu::TraitHeaderData,
    ) -> Vec<TraitGoal> {
        if hdr.super_capabilities.is_empty() {
            return Vec::new();
        }
        let pool = &pt.fcu.pool;
        let mut args = self.trait_args.clone();
        for (i, pd) in crate::codec::decode_param_decls(pool, hdr.type_params)
            .iter()
            .enumerate()
        {
            if args.get(i).is_none_or(|&a| a == TermId::ANY_TYPE) {
                let default = subst_term(pool, pt.tid, pd.default_val, 0, &args);
                if i == args.len() {
                    args.push(default);
                } else {
                    args[i] = default;
                }
            }
        }
        let instantiate = |term| {
            if term == hdr.self_param {
                return self.subject.core;
            }
            let term = subst_term(pool, pt.tid, term, 0, &args);
            semantic_pool::subst_rigids(pool, pt.tid, term, &mut |decl, _| {
                (decl == self.trait_id).then_some(self.subject.core)
            })
        };
        decode_clauses(pool, hdr.super_capabilities)
            .into_iter()
            .filter_map(|clause| {
                let ClauseItem::TraitBound {
                    subject,
                    trait_id,
                    trait_args,
                } = clause
                else {
                    return None;
                };
                Some(TraitGoal::new(
                    TypeRef::new(instantiate(subject), self.subject.env),
                    trait_id,
                    trait_args.into_iter().map(instantiate).collect(),
                    self.phase,
                ))
            })
            .collect()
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

    /// Deterministic fingerprint of all active lexical capability assumptions (including `RuntimeEnvId`).
    pub fn fingerprint(&self) -> u64 {
        use std::hash::Hash;
        let mut h = crate::canonical::FnvHasher64::new();
        self.assumptions.len().hash(&mut h);
        for goal in &self.assumptions {
            goal.hash(&mut h);
        }
        h.finish_u64()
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
                for super_goal in goal.direct_requirements(pt, trait_hdr) {
                    if !expanded.iter().any(|(_, g, _)| g == &super_goal) {
                        worklist.push((orig_idx, super_goal, Some(goal.trait_id)));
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
        source: ImplSource,
        sub_witnesses: Arc<[CapabilityWitness]>,
    },
    /// `dyn Trait<args>` inherently satisfies `Trait<args>`.
    TraitObjectSelf { interface: DeclId },
    /// Structural marker-trait propagation across a closure's captured environment
    /// (`Closure` / `ContextualClosure` satisfies `Send`/`Sync` iff every capture does).
    ClosureStructural {
        sub_witnesses: Arc<[CapabilityWitness]>,
    },
    /// Structural `Copy` propagation for built-in compound types (`Tuple`, `Record`,
    /// `ErrorResult`, `Closure`, `Array`, pointers, function pointers, and scalar primitives).
    StructuralCopy {
        sub_witnesses: Arc<[CapabilityWitness]>,
    },
    /// Proved by `PtcOracle` from lexical type propositions.
    PtcProved,
}

impl CapabilityWitness {
    /// Extract the selected concrete `impl` declaration, substitution arguments, and provenance
    /// if this witness was discharged by an implementation.
    #[inline]
    pub fn resolved_impl(&self) -> Option<(DeclId, &[TypeRef], ImplSource)> {
        match self {
            Self::Impl {
                impl_decl,
                subst_args,
                source,
                ..
            } => Some((*impl_decl, subst_args.as_slice(), *source)),
            _ => None,
        }
    }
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
    ElabError(fcu::ElabError),
}

/// A signature may spell a projection as Self.'member before resolution.
/// Match it to the declaring trait's own associated type, preserving the
/// runtime environment and never equating projections from other traits.
fn same_self_projection(pt: &PerThread<'_>, left: TypeRef, right: TypeRef) -> bool {
    if left.env != right.env {
        return false;
    }
    let pool = &pt.fcu.pool;
    let (assoc, field_ty) = match (pool.view(left.core), pool.view(right.core)) {
        (a @ TermData::AssociatedType { .. }, f @ TermData::FieldType { .. })
        | (f @ TermData::FieldType { .. }, a @ TermData::AssociatedType { .. }) => (a, f),
        _ => return false,
    };
    let TermData::AssociatedType {
        interface,
        member,
        subject,
        args,
    } = assoc
    else {
        return false;
    };
    let TermData::FieldType {
        subject: base,
        field,
    } = field_ty
    else {
        return false;
    };
    args.is_empty()
        && subject == base
        && matches!(pool.view(base), TermData::Rigid { decl, .. } if decl == interface)
        && matches!(pool.view(field), TermData::ValSymbol(name)
            if pt.fcu.decls.meta(member).is_some_and(|m| m.parent.get() == Some(interface) && m.name == name))
}

/// Diagnostic/instrumentation counters for one tabled trait search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchStats {
    /// Distinct goals expanded for the first time.
    pub unique_expansions: usize,
    /// Table hits on completed or active goals.
    pub table_hits: usize,
    /// Total dependency edges traversed between goals (subgoal queries from an active goal).
    pub dependency_edges: usize,
    /// SCC fixed-point re-evaluation passes performed.
    pub scc_fixpoint_rounds: usize,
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
    let mut search = GoalSearch::default();
    discharge_trait_goal_inner(pt, exec, qctx, caps, goal, &mut search, ptc, budget)
}

/// Discharge a [`TraitGoal`] and return both its outcome and intra-query tabling statistics.
#[allow(clippy::too_many_arguments)]
pub fn discharge_trait_goal_with_stats<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    goal: &TraitGoal,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> (CapabilityOutcome, SearchStats) {
    let mut search = GoalSearch::default();
    let outcome = discharge_trait_goal_inner(pt, exec, qctx, caps, goal, &mut search, ptc, budget);
    (outcome, search.stats)
}

#[derive(Clone, Debug)]
enum GoalEntryState {
    /// Pre-seeded ancestor (e.g. an `impl` currently under validation) that must never
    /// supply its own proof.
    ForbiddenCycle,
    /// Currently on the Tarjan SCC stack (either actively executing or waiting in an open SCC).
    Active {
        dfs_index: u32,
        lowlink: u32,
        /// Grounded, cycle-free proof established in a previous or current SCC iteration.
        answer: Option<CapabilityWitness>,
        /// True iff the latest evaluation encountered an unfinished active goal with no answer.
        saw_unfinished_cycle: bool,
        /// True iff this goal invoked stratified negation (forbids naive positive monotonicity).
        touched_negation: bool,
        /// Most recent non-`Satisfied` outcome produced while expanding this goal.
        last_outcome: Option<CapabilityOutcome>,
    },
    /// Permanently finalized within this query (NEVER caches `BudgetExhausted` or `ElabError`).
    Complete(CapabilityOutcome),
}

/// Intra-query tabled solver with Tarjan SCC fixed-point iteration, dependency tracking,
/// and waiter wakeup.
///
/// One top-level search borrows a fixed impl world, lexical environment, oracle and
/// dependency recorder. A table never crosses a caller checkpoint or an independent query.
#[derive(Default)]
pub(crate) struct GoalSearch {
    goal_ids: HashMap<TraitGoal, usize>,
    goals: Vec<TraitGoal>,
    states: Vec<GoalEntryState>,
    /// Tarjan stack of active SCC members.
    scc_stack: Vec<usize>,
    /// Active call stack of currently expanding goals (for depth tracking and edge attribution).
    call_stack: Vec<usize>,
    next_dfs_index: u32,
    pub stats: SearchStats,
}

impl GoalSearch {
    pub(crate) fn seed_forbidden(&mut self, goal: TraitGoal) {
        if self.goal_ids.contains_key(&goal) {
            return;
        }
        let id = self.goals.len();
        self.goal_ids.insert(goal.clone(), id);
        self.goals.push(goal);
        self.states.push(GoalEntryState::ForbiddenCycle);
    }

    fn is_active_or_forbidden(&self, goal: &TraitGoal) -> bool {
        self.goal_ids.get(goal).is_some_and(|&id| {
            matches!(
                self.states[id],
                GoalEntryState::Active { .. } | GoalEntryState::ForbiddenCycle
            )
        })
    }

    fn push_temp_forbidden(&mut self, goal: TraitGoal) -> Option<(usize, GoalEntryState)> {
        if let Some(&id) = self.goal_ids.get(&goal) {
            let prev = std::mem::replace(&mut self.states[id], GoalEntryState::ForbiddenCycle);
            Some((id, prev))
        } else {
            let id = self.goals.len();
            self.goal_ids.insert(goal.clone(), id);
            self.goals.push(goal);
            self.states.push(GoalEntryState::ForbiddenCycle);
            None
        }
    }

    fn pop_temp_forbidden(&mut self, goal: &TraitGoal, saved: Option<(usize, GoalEntryState)>) {
        if let Some((id, prev)) = saved {
            self.states[id] = prev;
        } else {
            self.goal_ids.remove(goal);
        }
    }

    fn mark_caller_negation(&mut self) {
        if let Some(&caller) = self.call_stack.last()
            && let GoalEntryState::Active {
                touched_negation, ..
            } = &mut self.states[caller]
        {
            *touched_negation = true;
        }
    }

    fn abort_scc_from_pos(&mut self, scc_start: usize) {
        for member in self.scc_stack.drain(scc_start..) {
            self.goal_ids.remove(&self.goals[member]);
        }
    }

    fn abort_goal(&mut self, gid: usize) {
        if let Some(pos) = self.scc_stack.iter().position(|&id| id == gid) {
            self.abort_scc_from_pos(pos);
        } else {
            self.goal_ids.remove(&self.goals[gid]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn discharge_trait_goal_inner<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    goal: &TraitGoal,
    search: &mut GoalSearch,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> CapabilityOutcome {
    if !search.call_stack.is_empty() {
        search.stats.dependency_edges += 1;
    }
    if budget.tick(search.call_stack.len()).is_err() {
        return CapabilityOutcome::BudgetExhausted;
    }

    if let Some(&gid) = search.goal_ids.get(goal) {
        match &search.states[gid] {
            GoalEntryState::Complete(outcome) => {
                search.stats.table_hits += 1;
                return outcome.clone();
            }
            GoalEntryState::ForbiddenCycle => {
                search.stats.table_hits += 1;
                if let Some(&caller) = search.call_stack.last()
                    && let GoalEntryState::Active {
                        saw_unfinished_cycle,
                        ..
                    } = &mut search.states[caller]
                {
                    *saw_unfinished_cycle = true;
                }
                return CapabilityOutcome::Cycle;
            }
            GoalEntryState::Active {
                dfs_index, answer, ..
            } => {
                search.stats.table_hits += 1;
                if let Some(witness) = answer.clone() {
                    return CapabilityOutcome::Satisfied(witness);
                }
                let target_dfs = *dfs_index;
                if let Some(&caller) = search.call_stack.last()
                    && let GoalEntryState::Active {
                        lowlink,
                        saw_unfinished_cycle,
                        ..
                    } = &mut search.states[caller]
                {
                    *lowlink = (*lowlink).min(target_dfs);
                    *saw_unfinished_cycle = true;
                }
                return CapabilityOutcome::Cycle;
            }
        }
    }

    let gid = search.goals.len();
    let dfs = search.next_dfs_index;
    search.next_dfs_index = search.next_dfs_index.saturating_add(1);
    search.goal_ids.insert(goal.clone(), gid);
    search.goals.push(goal.clone());
    search.states.push(GoalEntryState::Active {
        dfs_index: dfs,
        lowlink: dfs,
        answer: None,
        saw_unfinished_cycle: false,
        touched_negation: false,
        last_outcome: None,
    });
    search.scc_stack.push(gid);
    search.call_stack.push(gid);
    search.stats.unique_expansions += 1;

    let result = expand_goal(pt, exec, qctx, caps, goal, search, ptc, budget);
    search.call_stack.pop();

    if matches!(
        result,
        CapabilityOutcome::BudgetExhausted | CapabilityOutcome::ElabError(_)
    ) {
        search.abort_goal(gid);
        return result;
    }

    let (gid_low, gid_saw_cycle, gid_neg) = match &mut search.states[gid] {
        GoalEntryState::Active {
            lowlink,
            answer,
            saw_unfinished_cycle,
            touched_negation,
            last_outcome,
            ..
        } => {
            match &result {
                CapabilityOutcome::Satisfied(w) => {
                    *answer = Some(w.clone());
                    *last_outcome = None;
                }
                other => {
                    *last_outcome = Some(other.clone());
                }
            }
            (*lowlink, *saw_unfinished_cycle, *touched_negation)
        }
        _ => return result,
    };

    if let Some(&parent) = search.call_stack.last()
        && let GoalEntryState::Active {
            lowlink,
            saw_unfinished_cycle,
            touched_negation,
            ..
        } = &mut search.states[parent]
    {
        *lowlink = (*lowlink).min(gid_low);
        if gid_saw_cycle && !matches!(result, CapabilityOutcome::Satisfied(_)) {
            *saw_unfinished_cycle = true;
        }
        if gid_neg {
            *touched_negation = true;
        }
    }

    // If `gid` is not the root of its SCC, leave it on `scc_stack` so the SCC root can
    // wake it up if another member establishes a grounded proof.
    if gid_low < dfs {
        return result;
    }

    // `gid` is the root of a closed Tarjan SCC: no member has an unresolved edge to any
    // ancestor outside this SCC. Iterate to least fixed point over positive cyclic waiters!
    let Some(scc_start) = search.scc_stack.iter().position(|&id| id == gid) else {
        return result;
    };

    if search.scc_stack.len() - scc_start > 1 {
        loop {
            let member_count = search.scc_stack.len() - scc_start;
            let mut has_proved = false;
            let mut has_waiting = false;
            let mut has_negation = false;
            for offset in 0..member_count {
                let m = search.scc_stack[scc_start + offset];
                if let GoalEntryState::Active {
                    answer,
                    saw_unfinished_cycle,
                    touched_negation,
                    ..
                } = &search.states[m]
                {
                    if answer.is_some() {
                        has_proved = true;
                    } else if *saw_unfinished_cycle {
                        has_waiting = true;
                    }
                    if *touched_negation {
                        has_negation = true;
                    }
                }
            }
            if !has_proved || !has_waiting || has_negation {
                break;
            }

            search.stats.scc_fixpoint_rounds += 1;
            let mut any_new_answer = false;
            let snapshot: SmallVec<[usize; 8]> = search.scc_stack[scc_start..].into();
            for m in snapshot {
                let should_retry = matches!(
                    search.states[m],
                    GoalEntryState::Active {
                        answer: None,
                        saw_unfinished_cycle: true,
                        ..
                    }
                );
                if !should_retry {
                    continue;
                }
                if budget.charge(1).is_err() {
                    search.abort_scc_from_pos(scc_start);
                    return CapabilityOutcome::BudgetExhausted;
                }
                let m_goal = search.goals[m].clone();
                if let GoalEntryState::Active {
                    saw_unfinished_cycle,
                    ..
                } = &mut search.states[m]
                {
                    *saw_unfinished_cycle = false;
                }
                search.call_stack.push(m);
                let retry_res = expand_goal(pt, exec, qctx, caps, &m_goal, search, ptc, budget);
                search.call_stack.pop();

                if matches!(
                    retry_res,
                    CapabilityOutcome::BudgetExhausted | CapabilityOutcome::ElabError(_)
                ) {
                    search.abort_scc_from_pos(scc_start);
                    return retry_res;
                }
                if let GoalEntryState::Active {
                    answer,
                    last_outcome,
                    ..
                } = &mut search.states[m]
                {
                    if let CapabilityOutcome::Satisfied(w) = retry_res {
                        *answer = Some(w);
                        *last_outcome = None;
                        any_new_answer = true;
                    } else {
                        *last_outcome = Some(retry_res);
                    }
                }
            }
            if !any_new_answer {
                break;
            }
        }
    }

    // Finalize every member of the stabilized SCC.
    for member in search.scc_stack.drain(scc_start..) {
        let final_outcome = match &search.states[member] {
            GoalEntryState::Active {
                answer: Some(w), ..
            } => CapabilityOutcome::Satisfied(w.clone()),
            GoalEntryState::Active {
                answer: None,
                last_outcome: Some(out),
                ..
            } => out.clone(),
            GoalEntryState::Active {
                answer: None,
                saw_unfinished_cycle: true,
                ..
            } => CapabilityOutcome::Cycle,
            GoalEntryState::Active { .. } => CapabilityOutcome::Unsatisfied,
            GoalEntryState::Complete(out) => out.clone(),
            GoalEntryState::ForbiddenCycle => CapabilityOutcome::Cycle,
        };
        search.states[member] = GoalEntryState::Complete(final_outcome);
    }

    match &search.states[gid] {
        GoalEntryState::Complete(out) => out.clone(),
        _ => result,
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_goal<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    goal: &TraitGoal,
    search: &mut GoalSearch,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> CapabilityOutcome {
    // 2. Check lexical `requires` assumptions (including expanded super-traits).
    let expanded = caps.expand_super_traits(pt);
    for (idx, assumed, via_super) in &expanded {
        if assumed.trait_id == goal.trait_id && assumed.trait_args.len() == goal.trait_args.len() {
            let subj_eq = assumed.subject == goal.subject
                || same_self_projection(pt, assumed.subject, goal.subject)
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
        if pt.fcu.protocols.once_trait == Some(goal.trait_id)
            || pt.fcu.protocols.copy_trait == Some(goal.trait_id)
        {
            let exact = CapabilityEnv::exact_inputs(pt, &expanded);
            if pt.fcu.requires_exact_use(goal.subject.core, &exact) {
                return CapabilityOutcome::Unsatisfied;
            }
        }
    }

    // 3. `dyn Trait<args>` inherently satisfies `Trait<args>` (except `Copy`, since unsized
    //    trait objects cannot be copied by value).
    if let TermData::TraitObject { interface, args } = pt.fcu.pool.view(goal.subject.core) {
        if interface == goal.trait_id
            && pt.fcu.protocols.copy_trait != Some(interface)
            && args.len() == goal.trait_args.len()
            && args.iter().zip(goal.trait_args.iter()).all(|(a, b)| a == b)
        {
            return CapabilityOutcome::Satisfied(CapabilityWitness::TraitObjectSelf { interface });
        }
    }

    // 4. Ask PTC oracle for direct premise entailment.
    //    `fcu_ptc::Atom::HasTrait` is keyed by `TermId` (no `RuntimeEnvId`), so only consult it
    //    when the subject carries the empty runtime environment; non-empty runtime environments
    //    are matched with full `TypeRef` identity in lexical `caps` (step 2).
    if goal.subject.env == RuntimeEnvId::EMPTY {
        match ptc.prove_trait_bound(goal.subject.core, goal.trait_id, &goal.trait_args, budget) {
            PtcDecision::Valid => {
                return CapabilityOutcome::Satisfied(CapabilityWitness::PtcProved);
            }
            PtcDecision::BudgetExhausted => return CapabilityOutcome::BudgetExhausted,
            PtcDecision::Refuted | PtcDecision::Unknown => {}
        }
    }

    // 4.5. General structural marker-trait propagation for closures (`TermData::Closure` and
    //      concrete `TermData::ContextualClosure`): a closure satisfies `std.sync.{Send,Sync}`
    //      if and only if every captured binding's type in its environment satisfies that marker
    //      trait. Open closure variables (`c: Type.vars.Closure` without concrete context) are
    //      NOT propagated and require an explicit lexical `requires` bound.
    if goal.trait_args.is_empty() && is_structural_closure_marker_trait(pt, goal.trait_id) {
        if let Some(captures) = extract_concrete_closure_captures(&pt.fcu.pool, goal.subject.core) {
            let mut sub_witnesses = Vec::with_capacity(captures.len());
            for cap_ty in captures {
                let cap_goal = TraitGoal {
                    subject: TypeRef::new(cap_ty, goal.subject.env),
                    trait_id: goal.trait_id,
                    trait_args: SmallVec::new(),
                    phase: goal.phase,
                };
                match discharge_trait_goal_inner(
                    pt, exec, qctx, caps, &cap_goal, search, ptc, budget,
                ) {
                    CapabilityOutcome::Satisfied(w) => sub_witnesses.push(w),
                    other => return other,
                }
            }

            return CapabilityOutcome::Satisfied(CapabilityWitness::ClosureStructural {
                sub_witnesses: sub_witnesses.into(),
            });
        }
    }

    // 4.6. Structural `Copy` satisfaction for built-in structural type constructors
    //      (primitives except `Continuation`/`Object`, pointers, function pointers,
    //      optionals, error rows, tuples, records, closures, and builtin `Array`).
    if goal.trait_args.is_empty() && pt.fcu.protocols.copy_trait == Some(goal.trait_id) {
        if let Some(structural_outcome) =
            discharge_structural_copy_goal(pt, exec, qctx, caps, goal, search, ptc, budget)
        {
            return structural_outcome;
        }
    }

    // 5. Select a matching implementation from `Fcu::impl_index` + overlays, guarding recursion.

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
        search,
        ptc,
        budget,
    );

    match selection {
        ImplSelection::Selected(sel) => CapabilityOutcome::Satisfied(CapabilityWitness::Impl {
            impl_decl: sel.impl_decl,
            subst_args: sel.subst_args,
            source: sel.source,
            sub_witnesses: sel.witnesses.into(),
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
        ImplSelection::Cycle => CapabilityOutcome::Cycle,
        ImplSelection::BudgetExhausted => CapabilityOutcome::BudgetExhausted,
        ImplSelection::ElabError(e) => CapabilityOutcome::ElabError(e),
        ImplSelection::NotFound => CapabilityOutcome::Unsatisfied,
    }
}

/// Result of open-world negative trait bound discharge (`requires not (T :- C)`, DR-0013 A1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NegativeBoundOutcome {
    /// Proven `not (T :- C)` via PTC premise, explicit `impl not`, built-in exclusion,
    /// or closed local orphan pair (`caller_pkg` owns both `T` and `C`).
    Proved,
    /// Violated: positive `T :- C` holds (or is ambiguous/cyclic).
    Violated,
    /// Cannot prove `not (T :- C)` in open world (no positive impl found, but no valid
    /// negative proof either — closed-world NAF is forbidden on cross-package/open pairs).
    Unproved,
    /// Blocked on unresolved inference metavariables.
    Pending(SmallVec<[MetaId; 4]>),
    /// Solver budget exhausted.
    BudgetExhausted,
    /// Underlying elaboration error while checking candidates.
    ElabError(fcu::ElabError),
}

fn subject_owned_by_pkg(fcu: &fcu::Fcu, subject: TermId, pkg: PackageId) -> bool {
    match fcu.pool.view(subject) {
        TermData::Nominal { decl, .. } => fcu.decls.meta(decl).is_some_and(|m| m.pkg == pkg),
        TermData::NormalForm { head, .. } => fcu.decls.meta(head).is_some_and(|m| m.pkg == pkg),
        _ => false,
    }
}

/// Authoritative DR-0013 A1 negative trait bound discharge (`docs/traits/coherence.md:52`).
///
/// Proves `not (subject :- trait_id<trait_args>)` iff positive `subject :- trait_id<trait_args>`
/// does not hold AND at least one open-world-stable negative proof applies:
/// 1. PTC / lexical negative premise (`requires not (T :- C)`),
/// 2. Explicit negative impl (`impl not C for ... where ...`) whose head unifies and whose
///    clauses are discharged,
/// 3. Built-in mutual exclusion (`Linear` vs `Copy`/`Clone`/`Once`/`Drop`, `Copy` vs `Drop`),
/// 4. Closed local orphan pair: concrete `subject` and `trait_args` with BOTH `trait_id` and
///    `subject` owned by `qctx.caller_pkg`.
#[allow(clippy::too_many_arguments)]
pub fn prove_negative_trait_bound<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    subject: TypeRef,
    trait_id: DeclId,
    trait_args: &[TermId],
    phase: QueryPhase,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> NegativeBoundOutcome {
    let mut search = GoalSearch::default();
    prove_negative_trait_bound_inner(
        pt,
        exec,
        qctx,
        caps,
        subject,
        trait_id,
        trait_args,
        phase,
        &mut search,
        ptc,
        budget,
    )
}

#[allow(clippy::too_many_arguments)]
fn prove_negative_trait_bound_inner<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    subject: TypeRef,
    trait_id: DeclId,
    trait_args: &[TermId],
    phase: QueryPhase,
    search: &mut GoalSearch,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> NegativeBoundOutcome {
    if budget.charge(1).is_err() {
        return NegativeBoundOutcome::BudgetExhausted;
    }

    let inst_subj = subject.core;
    let sub_goal = TraitGoal {
        subject,
        trait_id,
        trait_args: trait_args.iter().copied().collect(),
        phase,
    };

    // Mark stratified negation boundary on any enclosing active goal.
    search.mark_caller_negation();

    // Step 0: Positive satisfaction immediately violates `not (T :- C)`.
    match discharge_trait_goal_inner(pt, exec, qctx, caps, &sub_goal, search, ptc, budget) {
        CapabilityOutcome::Satisfied(_)
        | CapabilityOutcome::Ambiguous { .. }
        | CapabilityOutcome::Cycle => return NegativeBoundOutcome::Violated,
        CapabilityOutcome::Pending(metas) => return NegativeBoundOutcome::Pending(metas),
        CapabilityOutcome::BudgetExhausted => return NegativeBoundOutcome::BudgetExhausted,
        CapabilityOutcome::ElabError(e) => return NegativeBoundOutcome::ElabError(e),
        CapabilityOutcome::Unsatisfied => {}
    }

    // Rule 1: PTC / lexical negative hypothesis.
    match ptc.prove_not_trait_bound(inst_subj, trait_id, trait_args, budget) {
        PtcDecision::Valid => return NegativeBoundOutcome::Proved,
        PtcDecision::BudgetExhausted => return NegativeBoundOutcome::BudgetExhausted,
        PtcDecision::Refuted | PtcDecision::Unknown => {}
    }

    // Rule 2: Explicit negative trait implementation (`impl not C for T where ...`).
    if !search.is_active_or_forbidden(&sub_goal) {
        let head = pt
            .fcu
            .canonicalize_type_head(type_head_key_of_term(&pt.fcu.pool, inst_subj));
        pt.record_dep(Dependee::ImplSet { trait_id, head });
        pt.record_dep(Dependee::BlanketImplSet(trait_id));
        let mut neg_candidates: SmallVec<[DeclId; 8]> = SmallVec::new();
        for d in qctx.local_overlay.candidates(trait_id, head) {
            if pt.fcu.decls.is_negative_impl(d) && !neg_candidates.contains(&d) {
                neg_candidates.push(d);
            }
        }
        for d in pt.fcu.impl_index.lookup_negative_bucket(trait_id, head) {
            if !neg_candidates.contains(&d) {
                neg_candidates.push(d);
            }
        }
        for d in pt.fcu.impl_index.lookup_negative_blankets(trait_id) {
            if !neg_candidates.contains(&d) {
                neg_candidates.push(d);
            }
        }

        for neg_decl in neg_candidates {
            let hdr = match pt.fcu.decls.impls.get(neg_decl.0).copied() {
                Some(h) => h,
                None => match exec {
                    Some(ex) => match pt.ensure_impl_header(neg_decl, ex) {
                        Ok(h) => *h,
                        Err(_) => continue,
                    },
                    None => continue,
                },
            };
            if hdr.trait_decl != trait_id
                || !crate::impl_select::impl_matches_trait(pt, trait_id, hdr.phase)
            {
                continue;
            }
            let params = decode_param_decls(&pt.fcu.pool, hdr.type_params);
            let impl_clauses = decode_impl_clauses(&pt.fcu.pool, hdr.clauses);
            if impl_clauses.trait_args.len() != trait_args.len() {
                continue;
            }
            let matched_subst: Option<SmallVec<[TypeRef; 4]>> = {
                let bump = BumpArena::new();
                let mut arena = InferenceArena::new(&bump);
                let mut metas: SmallVec<[InferTermId; 4]> = SmallVec::with_capacity(params.len());
                for p in &params {
                    let m = arena.fresh_meta(p.sort, false);
                    metas.push(arena.meta_term(m));
                }
                let inst_impl_subj = if metas.is_empty() {
                    arena.frozen(TypeRef::from_closed(hdr.subject))
                } else {
                    arena.instantiate(hdr.subject, RuntimeEnvId::EMPTY, &metas)
                };
                let query_subj_inf = arena.frozen(subject);
                let mut ok = unify_with_ptc(
                    &mut arena,
                    &pt.fcu.pool,
                    pt.tid,
                    inst_impl_subj,
                    query_subj_inf,
                    ptc,
                    UnifyOptions::default(),
                    budget,
                )
                .is_ok();
                if ok {
                    for (&pa, &qa) in impl_clauses.trait_args.iter().zip(trait_args.iter()) {
                        let inst_pa = if metas.is_empty() {
                            arena.frozen(TypeRef::from_closed(pa))
                        } else {
                            arena.instantiate(pa, RuntimeEnvId::EMPTY, &metas)
                        };
                        let q_inf = arena.frozen(TypeRef::new(qa, subject.env));
                        if unify_with_ptc(
                            &mut arena,
                            &pt.fcu.pool,
                            pt.tid,
                            inst_pa,
                            q_inf,
                            ptc,
                            UnifyOptions::default(),
                            budget,
                        )
                        .is_err()
                        {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    let mut frozen: SmallVec<[TypeRef; 4]> = SmallVec::with_capacity(metas.len());
                    let mut all_frozen = true;
                    for &m in &metas {
                        match freeze_type_ref(&arena, &pt.fcu.pool, pt.tid, m) {
                            Ok(tr) => frozen.push(tr),
                            Err(_) => {
                                all_frozen = false;
                                break;
                            }
                        }
                    }
                    all_frozen.then_some(frozen)
                } else {
                    None
                }
            };
            let Some(subst_args) = matched_subst else {
                continue;
            };
            if impl_clauses.requirements.is_empty() {
                return NegativeBoundOutcome::Proved;
            }
            let saved_guard = search.push_temp_forbidden(sub_goal.clone());
            let req_res = discharge_clauses_inner(
                pt,
                exec,
                qctx,
                caps,
                &impl_clauses.requirements,
                &subst_args,
                phase,
                search,
                ptc,
                budget,
            );

            search.pop_temp_forbidden(&sub_goal, saved_guard);
            match req_res {
                Ok(_) => return NegativeBoundOutcome::Proved,
                Err(CapabilityOutcome::Pending(metas)) => {
                    return NegativeBoundOutcome::Pending(metas);
                }
                Err(CapabilityOutcome::BudgetExhausted) => {
                    return NegativeBoundOutcome::BudgetExhausted;
                }
                Err(CapabilityOutcome::ElabError(e)) => {
                    return NegativeBoundOutcome::ElabError(e);
                }
                Err(_) => {}
            }
        }
    }

    // Rule 3: Built-in mutual exclusions (`Linear` vs `Copy`/`Clone`/`Once`/`Drop`, `Copy` vs `Drop`).
    let expanded = caps.expand_super_traits(pt);
    let exact = CapabilityEnv::exact_inputs(pt, &expanded);
    let is_subj_exact = pt.fcu.requires_exact_use(inst_subj, &exact);
    let copy_trait = pt.fcu.protocols.copy_trait;
    let clone_trait = pt.fcu.protocols.clone_trait;
    let once_trait = pt.fcu.protocols.once_trait;
    let drop_trait = pt.fcu.protocols.drop_trait;
    let linear_trait = pt.fcu.protocols.linear_trait;
    let check_positive = |pt: &mut PerThread<'_>,
                          search: &mut GoalSearch,
                          ptc: &mut dyn PtcOracle,
                          budget: &mut Budget,
                          opt_tr: Option<DeclId>|
     -> Result<bool, NegativeBoundOutcome> {
        let Some(tr) = opt_tr else {
            return Ok(false);
        };
        let g = TraitGoal::new(subject, tr, SmallVec::new(), phase);
        match discharge_trait_goal_inner(pt, exec, qctx, caps, &g, search, ptc, budget) {
            CapabilityOutcome::Satisfied(_) => Ok(true),
            CapabilityOutcome::Pending(metas) => Err(NegativeBoundOutcome::Pending(metas)),
            CapabilityOutcome::BudgetExhausted => Err(NegativeBoundOutcome::BudgetExhausted),
            CapabilityOutcome::ElabError(e) => Err(NegativeBoundOutcome::ElabError(e)),
            CapabilityOutcome::Unsatisfied
            | CapabilityOutcome::Ambiguous { .. }
            | CapabilityOutcome::Cycle => Ok(false),
        }
    };
    let mutually_excluded = if is_subj_exact
        && (copy_trait == Some(trait_id)
            || clone_trait == Some(trait_id)
            || once_trait == Some(trait_id)
            || drop_trait == Some(trait_id))
    {
        true
    } else if drop_trait == Some(trait_id) {
        match check_positive(pt, search, ptc, budget, copy_trait) {
            Ok(v) => v,
            Err(early) => return early,
        }
    } else if copy_trait == Some(trait_id) {
        match check_positive(pt, search, ptc, budget, drop_trait) {
            Ok(v) => v,
            Err(early) => return early,
        }
    } else if linear_trait == Some(trait_id) {
        let mut found = false;
        for tr in [copy_trait, clone_trait, drop_trait] {
            match check_positive(pt, search, ptc, budget, tr) {
                Ok(true) => {
                    found = true;
                    break;
                }
                Ok(false) => {}
                Err(early) => return early,
            }
        }
        found
    } else {
        false
    };
    if mutually_excluded {
        return NegativeBoundOutcome::Proved;
    }

    // Rule 4: Closed local orphan pair (`docs/traits/coherence.md:52`).
    // ONLY when `caller_pkg` owns BOTH `trait_id` and concrete `inst_subj` (no symbolic params)
    // is local absence of a positive impl open-world stable.
    let is_symbolic = crate::contains_symbolic_param(&pt.fcu.pool, inst_subj)
        || trait_args
            .iter()
            .any(|&a| crate::contains_symbolic_param(&pt.fcu.pool, a));
    if !is_symbolic
        && let Some(caller_pkg) = qctx.caller_pkg
        && pt
            .fcu
            .decls
            .meta(trait_id)
            .is_some_and(|m| m.pkg == caller_pkg)
        && subject_owned_by_pkg(pt.fcu, inst_subj, caller_pkg)
    {
        return NegativeBoundOutcome::Proved;
    }

    NegativeBoundOutcome::Unproved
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
    ancestors: &[TraitGoal],
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> Result<Vec<CapabilityWitness>, CapabilityOutcome> {
    let mut search = GoalSearch::default();
    for ancestor in ancestors {
        search.seed_forbidden(ancestor.clone());
    }
    discharge_clauses_inner(
        pt,
        exec,
        qctx,
        caps,
        clauses,
        subst_args,
        phase,
        &mut search,
        ptc,
        budget,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn discharge_clauses_inner<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    clauses: &[ClauseItem],
    subst_args: &[TypeRef],
    phase: QueryPhase,
    search: &mut GoalSearch,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> Result<Vec<CapabilityWitness>, CapabilityOutcome> {
    let core_args: SmallVec<[TermId; 4]> = subst_args.iter().map(|tr| tr.core).collect();
    let has_non_empty_env = subst_args
        .iter()
        .any(|tr| tr.env != fcu::RuntimeEnvId::EMPTY);
    let normalize = |pt: &mut PerThread<'_>, term: TermId| -> TermId {
        match exec {
            Some(e) => e.normalize_term(pt, term),
            None => term,
        }
    };
    let instantiate_type_ref = |pt: &mut PerThread<'_>, template: TermId| -> TypeRef {
        if !has_non_empty_env {
            let raw = if core_args.is_empty() {
                template
            } else {
                subst_term(&pt.fcu.pool, pt.tid, template, 0, &core_args)
            };
            return TypeRef::from_closed(normalize(pt, raw));
        }
        let bump = BumpArena::new();
        let mut arena = InferenceArena::new(&bump);
        let frozen_args: SmallVec<[InferTermId; 4]> =
            subst_args.iter().map(|&tr| arena.frozen(tr)).collect();
        let inst = arena.instantiate(template, RuntimeEnvId::EMPTY, &frozen_args);
        let tr = freeze_type_ref(&arena, &pt.fcu.pool, pt.tid, inst).unwrap_or_else(|_| {
            let raw = subst_term(&pt.fcu.pool, pt.tid, template, 0, &core_args);
            TypeRef::from_closed(raw)
        });
        let norm_core = normalize(pt, tr.core);
        TypeRef::new(norm_core, tr.env)
    };

    let mut witnesses = Vec::new();
    for clause in clauses {
        match clause {
            ClauseItem::TraitArg(_) => {}
            ClauseItem::NotTraitBound {
                subject,
                trait_id,
                trait_args,
            } => {
                let inst_subj_tr = instantiate_type_ref(pt, *subject);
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
                match prove_negative_trait_bound_inner(
                    pt,
                    exec,
                    qctx,
                    caps,
                    inst_subj_tr,
                    *trait_id,
                    &inst_args,
                    phase,
                    search,
                    ptc,
                    budget,
                ) {
                    NegativeBoundOutcome::Proved => {
                        witnesses.push(CapabilityWitness::PtcProved);
                    }
                    NegativeBoundOutcome::Pending(metas) => {
                        return Err(CapabilityOutcome::Pending(metas));
                    }
                    NegativeBoundOutcome::BudgetExhausted => {
                        return Err(CapabilityOutcome::BudgetExhausted);
                    }
                    NegativeBoundOutcome::ElabError(e) => {
                        return Err(CapabilityOutcome::ElabError(e));
                    }
                    NegativeBoundOutcome::Violated | NegativeBoundOutcome::Unproved => {
                        return Err(CapabilityOutcome::Unsatisfied);
                    }
                }
            }
            ClauseItem::TraitBound {
                subject,
                trait_id,
                trait_args,
            } => {
                let inst_subj_tr = instantiate_type_ref(pt, *subject);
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
                    subject: inst_subj_tr,
                    trait_id: *trait_id,
                    trait_args: inst_args,
                    phase,
                };
                match discharge_trait_goal_inner(
                    pt, exec, qctx, caps, &sub_goal, search, ptc, budget,
                ) {
                    CapabilityOutcome::Satisfied(w) => witnesses.push(w),
                    other => return Err(other),
                }
            }
            ClauseItem::TypeEq { left, right } => {
                let tl = instantiate_type_ref(pt, *left);
                let tr = instantiate_type_ref(pt, *right);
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
                let tl = instantiate_type_ref(pt, *left);
                let tr = instantiate_type_ref(pt, *right);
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
                let ts = instantiate_type_ref(pt, *sub);
                let tu = instantiate_type_ref(pt, *sup);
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
                    witnesses.push(CapabilityWitness::PtcProved);
                } else {
                    match ptc.prove_comptime_pred(e, *expected, budget) {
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
            ClauseItem::TypePred {
                pred,
                subject,
                expected,
            } => {
                let raw_s = if core_args.is_empty() {
                    *subject
                } else {
                    subst_term(&pt.fcu.pool, pt.tid, *subject, 0, &core_args)
                };
                let s = normalize(pt, raw_s);
                let pred_name = pt.fcu.pool.sym_str(*pred);
                match pt.fcu.eval_builtin_type_predicate(pred_name, s) {
                    Some(actual) => {
                        if actual != *expected {
                            return Err(CapabilityOutcome::Unsatisfied);
                        }
                        witnesses.push(CapabilityWitness::PtcProved);
                    }
                    None => match ptc.prove_type_pred(s, pred_name, *expected, budget) {
                        PtcDecision::Valid => witnesses.push(CapabilityWitness::PtcProved),
                        PtcDecision::BudgetExhausted => {
                            return Err(CapabilityOutcome::BudgetExhausted);
                        }
                        PtcDecision::Refuted => return Err(CapabilityOutcome::Unsatisfied),
                        PtcDecision::Unknown => {
                            // `not is_error(T)` on a canonical non-error payload type parameter
                            // inside `impl Trait for !E T` can remain symbolic for generic `T`.
                            if !(pred_name == "is_error" && !*expected) {
                                return Err(CapabilityOutcome::Unsatisfied);
                            }
                        }
                    },
                }
            }
        }
    }
    Ok(witnesses)
}

/// Returns `true` iff `trait_id` is one of the canonical thread-safety structural marker traits
/// (`std.sync.marker.Send` / `std.sync.marker.Sync`) defined in the `std` package with no methods
/// or super-traits. User-defined traits that happen to share the name `Send` or `Sync` are NEVER
/// treated as structural closure markers.
fn is_structural_closure_marker_trait(pt: &PerThread<'_>, trait_id: DeclId) -> bool {
    let Some(meta) = pt.fcu.decls.meta(trait_id) else {
        return false;
    };
    if meta.kind != DeclKind::Trait {
        return false;
    }
    let Some(pkg_sym) = pt.fcu.packages.package_name(meta.pkg) else {
        return false;
    };
    if pt.fcu.pool.sym_str(pkg_sym) != "std" {
        return false;
    }
    let name = pt.fcu.pool.sym_str(meta.name);
    if !matches!(name, "Send" | "Sync") {
        return false;
    }
    if let Some(hdr) = pt.fcu.decls.traits.get(trait_id.0) {
        if !hdr.members.is_empty() || !hdr.super_capabilities.is_empty() {
            return false;
        }
    }
    true
}

/// Extract the concrete captured binding types of a closure (`TermData::Closure` or a
/// `TermData::ContextualClosure` whose context is a concrete `ClosureContextValue` / `Tuple` /
/// empty unit). Returns `None` for non-closures or open closure context variables (`Rigid`/`Bound`).
fn extract_concrete_closure_captures(
    pool: &semantic_pool::SemanticPool,
    subject: TermId,
) -> Option<SmallVec<[TermId; 4]>> {
    match pool.view(pool.callback_base(subject)) {
        TermData::Closure { environment, .. } => Some(environment),
        TermData::ContextualClosure { context, .. } => match pool.view(context) {
            TermData::ClosureContextValue(elems) | TermData::Tuple(elems) => Some(elems),
            TermData::ValRecord(fields) | TermData::Record(fields) => {
                Some(fields.into_iter().map(|(_, ty)| ty).collect())
            }
            TermData::Primitive(Primitive::Unit | Primitive::Void) | TermData::ValUnit => {
                Some(SmallVec::new())
            }
            _ => None,
        },
        _ => None,
    }
}

fn flatten_tuple_list_terms(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
    out: &mut SmallVec<[TermId; 8]>,
    depth: u32,
) {
    if depth > 16 {
        out.push(term);
        return;
    }
    match pool.view(term) {
        TermData::ValUnit => {}
        TermData::ValListConcat { parts, .. } => {
            for p in parts {
                flatten_tuple_list_terms(pool, p, out, depth + 1);
            }
        }
        TermData::ValNominal { fields, .. } => {
            for f in fields {
                flatten_tuple_list_terms(pool, f, out, depth + 1);
            }
        }
        TermData::ValTuple(xs) | TermData::Tuple(xs) => {
            for x in xs {
                out.push(x);
            }
        }
        _ => out.push(term),
    }
}

#[allow(clippy::too_many_arguments)]
fn discharge_structural_copy_goal<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    goal: &TraitGoal,
    search: &mut GoalSearch,
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> Option<CapabilityOutcome> {
    let subj = goal.subject.core;
    if subj == TermId::CONTINUATION {
        return Some(CapabilityOutcome::Unsatisfied);
    }
    let mut sub_terms: SmallVec<[TermId; 8]> = SmallVec::new();
    match pt.fcu.pool.view(subj) {
        TermData::TraitObject { .. }
        | TermData::Primitive(Primitive::Continuation | Primitive::Object) => {
            return Some(CapabilityOutcome::Unsatisfied);
        }
        TermData::Primitive(_)
        | TermData::Pointer(_)
        | TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. } => {
            return Some(CapabilityOutcome::Satisfied(
                CapabilityWitness::StructuralCopy {
                    sub_witnesses: Arc::default(),
                },
            ));
        }
        TermData::Lift(inner)
        | TermData::Optional(inner)
        | TermData::RefinedCallback { base: inner, .. }
        | TermData::RefinedTrait { base: inner, .. } => {
            sub_terms.push(inner);
        }
        TermData::Tuple(items) => {
            sub_terms.extend(items);
        }
        TermData::Record(fields) => {
            sub_terms.extend(fields.into_iter().map(|(_, ty)| ty));
        }
        TermData::ErrorResult { errors, result } => {
            sub_terms.push(result);
            sub_terms.extend(errors);
        }
        TermData::Closure { environment, .. } => {
            sub_terms.extend(environment);
        }
        TermData::ContextualClosure { context, signature } => {
            if matches!(pt.fcu.pool.view(signature), TermData::TraitObject { .. }) {
                return Some(CapabilityOutcome::Unsatisfied);
            }
            if context == TermId::VAL_EMPTY_CLOSURE_CTX {
                return Some(CapabilityOutcome::Satisfied(
                    CapabilityWitness::StructuralCopy {
                        sub_witnesses: Arc::default(),
                    },
                ));
            }
            match pt.fcu.pool.view(context) {
                TermData::ClosureContextValue(elems) | TermData::Tuple(elems) => {
                    sub_terms.extend(elems);
                }
                TermData::ValRecord(fields) | TermData::Record(fields) => {
                    sub_terms.extend(fields.into_iter().map(|(_, ty)| ty));
                }
                TermData::Primitive(Primitive::Unit | Primitive::Void) | TermData::ValUnit => {
                    return Some(CapabilityOutcome::Satisfied(
                        CapabilityWitness::StructuralCopy {
                            sub_witnesses: Arc::default(),
                        },
                    ));
                }
                _ => return None,
            }
        }
        TermData::NormalForm { head, args, .. } => {
            let meta = pt.fcu.decls.meta(head)?;
            if !pt
                .fcu
                .protocols
                .builtin_implementation_packages
                .contains(&meta.pkg)
            {
                return None;
            }
            match pt.fcu.pool.sym_str(meta.name) {
                "Tuple" => {
                    if args.len() == 1 {
                        flatten_tuple_list_terms(&pt.fcu.pool, args[0], &mut sub_terms, 0);
                    } else {
                        sub_terms.extend(args);
                    }
                }
                "Array" => {
                    if let Some(&elem_ty) = args.first() {
                        sub_terms.push(elem_ty);
                    } else {
                        return Some(CapabilityOutcome::Unsatisfied);
                    }
                }
                _ => return None,
            }
        }
        _ => return None,
    }

    let mut sub_witnesses = Vec::with_capacity(sub_terms.len());
    for sub_ty in sub_terms {
        let sub_goal = TraitGoal {
            subject: TypeRef::new(sub_ty, goal.subject.env),
            trait_id: goal.trait_id,
            trait_args: SmallVec::new(),
            phase: goal.phase,
        };
        match discharge_trait_goal_inner(pt, exec, qctx, caps, &sub_goal, search, ptc, budget) {
            CapabilityOutcome::Satisfied(w) => sub_witnesses.push(w),
            other => return Some(other),
        }
    }

    Some(CapabilityOutcome::Satisfied(
        CapabilityWitness::StructuralCopy {
            sub_witnesses: sub_witnesses.into(),
        },
    ))
}
