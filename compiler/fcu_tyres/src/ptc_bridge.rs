//! Direct bridge between `fcu_tyres` and `fcu_ptc::LocalPtcStack` for semantic type-proposition
//! fallback when syntactic equality differs.
//!
//! Enforces `AGENTS.md` §5:
//! - PTC handles ONLY type propositions; `NormalForm` heads NEVER unfold (`Identity<T> != T`).
//! - Shared `TermId` core NEVER implies equality when `RuntimeEnvId` differs!
//! - `Unknown` and `BudgetExhausted` are NEVER converted to "not equal" or "does not implement".

use fcu::{DeclId, ExtraSlice, ThreadId};
use fcu_ptc::{
    Budget as PtcBudget, FcuPtcWorld, Formula, LocalPtcStack, PtcQueryWorld, QueryOutcome,
};
use semantic_pool::{TermId, TypeRef};

use crate::error::Budget;

/// Normalized outcome of a PTC fallback query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PtcDecision {
    /// Proved valid in the current lexical premise scope.
    Valid,
    /// Refuted (provably false / inconsistent) in the current scope.
    Refuted,
    /// Undecided (incomplete information / unsupported fragment).
    Unknown,
    /// Deterministic solver fuel exhausted.
    BudgetExhausted,
}

impl From<QueryOutcome> for PtcDecision {
    #[inline]
    fn from(outcome: QueryOutcome) -> Self {
        match outcome {
            QueryOutcome::Valid => Self::Valid,
            QueryOutcome::Refuted => Self::Refuted,
            QueryOutcome::Unknown => Self::Unknown,
            QueryOutcome::BudgetExhausted => Self::BudgetExhausted,
        }
    }
}

/// Narrow oracle interface consumed by `unify`, `matching`, `impl_select`, `coherence`,
/// `capabilities`, `obligations`, and `associated`.
pub trait PtcOracle {
    /// Prove `left == right` (both `core` AND `env` must agree!).
    fn prove_type_eq(&mut self, left: TypeRef, right: TypeRef, budget: &mut Budget) -> PtcDecision;

    /// Prove `left != right`.
    fn prove_type_neq(&mut self, left: TypeRef, right: TypeRef, budget: &mut Budget)
    -> PtcDecision;

    /// Prove `sub <: sup`.
    fn prove_subtype(&mut self, sub: TypeRef, sup: TypeRef, budget: &mut Budget) -> PtcDecision;

    /// Prove `subject :- interface<args>` from PTC premises / trait implications.
    fn prove_trait_bound(
        &mut self,
        subject: TermId,
        interface: DeclId,
        args: &[TermId],
        budget: &mut Budget,
    ) -> PtcDecision;
}

/// Zero-cost no-op PTC oracle for purely syntactic/structural queries (no lexical premises).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPtcOracle;

impl PtcOracle for NoPtcOracle {
    #[inline]
    fn prove_type_eq(
        &mut self,
        left: TypeRef,
        right: TypeRef,
        _budget: &mut Budget,
    ) -> PtcDecision {
        if left == right {
            PtcDecision::Valid
        } else {
            PtcDecision::Unknown
        }
    }

    #[inline]
    fn prove_type_neq(
        &mut self,
        _left: TypeRef,
        _right: TypeRef,
        _budget: &mut Budget,
    ) -> PtcDecision {
        PtcDecision::Unknown
    }

    #[inline]
    fn prove_subtype(&mut self, sub: TypeRef, sup: TypeRef, _budget: &mut Budget) -> PtcDecision {
        if sub == sup || sub.core == TermId::NEVER {
            PtcDecision::Valid
        } else {
            PtcDecision::Unknown
        }
    }

    #[inline]
    fn prove_trait_bound(
        &mut self,
        _subject: TermId,
        _interface: DeclId,
        _args: &[TermId],
        _budget: &mut Budget,
    ) -> PtcDecision {
        PtcDecision::Unknown
    }
}

/// Direct [`PtcOracle`] adapter backed by `fcu_ptc::LocalPtcStack` and any `PtcQueryWorld`
/// (typically `fcu_ptc::FcuPtcWorld<'fcu>`).
pub struct FcuPtcAdapter<'a, W: PtcQueryWorld + ?Sized> {
    pub stack: &'a LocalPtcStack,
    pub world: &'a mut W,
    pub tid: ThreadId,
}

impl<'a, W: PtcQueryWorld + ?Sized> FcuPtcAdapter<'a, W> {
    #[inline]
    pub fn new(stack: &'a LocalPtcStack, world: &'a mut W, tid: ThreadId) -> Self {
        Self { stack, world, tid }
    }

    #[inline]
    fn to_ptc_budget(budget: &Budget) -> PtcBudget {
        PtcBudget::new(budget.steps, budget.max_depth)
    }
}

impl<'fcu> FcuPtcAdapter<'_, FcuPtcWorld<'fcu>> {
    /// Convenience helper constructing an adapter over an `FcuPtcWorld<'fcu>`.
    #[inline]
    pub fn with_fcu_world<'a>(
        stack: &'a LocalPtcStack,
        world: &'a mut FcuPtcWorld<'fcu>,
        tid: ThreadId,
    ) -> FcuPtcAdapter<'a, FcuPtcWorld<'fcu>> {
        FcuPtcAdapter { stack, world, tid }
    }
}

impl<W: PtcQueryWorld + ?Sized> PtcOracle for FcuPtcAdapter<'_, W> {
    fn prove_type_eq(&mut self, left: TypeRef, right: TypeRef, budget: &mut Budget) -> PtcDecision {
        if budget.charge(1).is_err() {
            return PtcDecision::BudgetExhausted;
        }
        let pb = Self::to_ptc_budget(budget);
        self.stack.prove_type_eq(self.world, left, right, pb).into()
    }

    fn prove_type_neq(
        &mut self,
        left: TypeRef,
        right: TypeRef,
        budget: &mut Budget,
    ) -> PtcDecision {
        if budget.charge(1).is_err() {
            return PtcDecision::BudgetExhausted;
        }
        let pb = Self::to_ptc_budget(budget);
        let goal = Formula::type_neq(left, right);
        self.stack.entails(self.world, &goal, pb).into()
    }

    fn prove_subtype(&mut self, sub: TypeRef, sup: TypeRef, budget: &mut Budget) -> PtcDecision {
        if budget.charge(1).is_err() {
            return PtcDecision::BudgetExhausted;
        }
        let pb = Self::to_ptc_budget(budget);
        self.stack.prove_subtype(self.world, sub, sup, pb).into()
    }

    fn prove_trait_bound(
        &mut self,
        subject: TermId,
        interface: DeclId,
        args: &[TermId],
        budget: &mut Budget,
    ) -> PtcDecision {
        if budget.charge(1).is_err() {
            return PtcDecision::BudgetExhausted;
        }
        let pb = Self::to_ptc_budget(budget);
        let args_slice = if args.is_empty() {
            ExtraSlice::EMPTY
        } else {
            self.world.pool().alloc_term_slice(self.tid, args)
        };
        self.stack
            .prove_trait_bound(self.world, subject, interface, args_slice, pb)
            .into()
    }
}
