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

    /// Prove `not (subject :- interface<args>)` from PTC premises.
    fn prove_not_trait_bound(
        &mut self,
        _subject: TermId,
        _interface: DeclId,
        _args: &[TermId],
        _budget: &mut Budget,
    ) -> PtcDecision {
        PtcDecision::Unknown
    }

    /// Prove a symbolic comptime boolean predicate `expr == expected` from PTC premises.
    fn prove_comptime_pred(
        &mut self,
        _expr: TermId,
        _expected: bool,
        _budget: &mut Budget,
    ) -> PtcDecision {
        PtcDecision::Unknown
    }

    /// Prove `[not] Type.predicates.<pred>(subject)` from PTC premises.
    fn prove_type_pred(
        &mut self,
        _subject: TermId,
        _pred: &str,
        _expected: bool,
        _budget: &mut Budget,
    ) -> PtcDecision {
        PtcDecision::Unknown
    }

    /// Returns `true` iff `decl` is a registered concentrated `.BitVec'builtin` binding.
    fn is_builtin_bitvec_head(&self, _decl: DeclId) -> bool {
        false
    }

    /// Deterministic fingerprint of the active external PTC premise stack so cross-transaction
    /// selection caches invalidate whenever external assumptions change.
    fn premise_stamp(&self) -> u64 {
        0
    }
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

    fn prove_not_trait_bound(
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
        let goal = Formula::Not(Box::new(Formula::has_trait(subject, interface, args_slice)));
        self.stack.entails(self.world, &goal, pb).into()
    }

    fn prove_comptime_pred(
        &mut self,
        expr: TermId,
        expected: bool,
        budget: &mut Budget,
    ) -> PtcDecision {
        if budget.charge(1).is_err() {
            return PtcDecision::BudgetExhausted;
        }
        let pb = Self::to_ptc_budget(budget);
        let rhs = if expected {
            TermId::VAL_TRUE
        } else {
            TermId::VAL_FALSE
        };
        self.stack
            .prove_type_eq(
                self.world,
                TypeRef::from_closed(expr),
                TypeRef::from_closed(rhs),
                pb,
            )
            .into()
    }

    fn prove_type_pred(
        &mut self,
        subject: TermId,
        pred: &str,
        expected: bool,
        budget: &mut Budget,
    ) -> PtcDecision {
        if budget.charge(1).is_err() {
            return PtcDecision::BudgetExhausted;
        }
        let pb = Self::to_ptc_budget(budget);
        let atom = match pred {
            "is_not_sized" => Some(Formula::not_sized(subject)),
            _ => fcu::decl_table::type_kind_query(pred).map(|q| {
                use body_ir::TypeKindQuery as Q;
                use fcu_ptc::TypeKind;
                use semantic_pool::NominalKind;
                let tk = match q {
                    Q::Boolean => TypeKind::Boolean,
                    Q::Char => TypeKind::Char,
                    Q::Symbol => TypeKind::Symbol,
                    Q::Integer => TypeKind::Integer,
                    Q::SignedInteger => TypeKind::SignedInteger,
                    Q::UnsignedInteger => TypeKind::UnsignedInteger,
                    Q::FloatingPoint => TypeKind::FloatingPoint,
                    Q::Record => TypeKind::Record,
                    Q::Module => TypeKind::Module,
                    Q::Tuple => TypeKind::Tuple,
                    Q::Pointer => TypeKind::Pointer,
                    Q::Function => TypeKind::Function,
                    Q::Union => TypeKind::Union,
                    Q::NominalStruct => TypeKind::Nominal(NominalKind::Struct),
                    Q::NominalEnum => TypeKind::Nominal(NominalKind::Enum),
                    Q::NominalNewtype => TypeKind::Nominal(NominalKind::Newtype),
                };
                Formula::has_kind(subject, tk)
            }),
        };
        let Some(atom) = atom else {
            return PtcDecision::Unknown;
        };
        let goal = if expected {
            atom
        } else {
            Formula::Not(Box::new(atom))
        };
        self.stack.entails(self.world, &goal, pb).into()
    }

    fn is_builtin_bitvec_head(&self, decl: DeclId) -> bool {
        self.world.is_builtin_bitvec_head(decl)
    }

    fn premise_stamp(&self) -> u64 {
        use std::hash::Hash;
        let mut h = crate::canonical::FnvHasher64::new();
        let assumptions = self.stack.assumptions();
        assumptions.len().hash(&mut h);
        for fact in assumptions {
            fact.hash(&mut h);
        }
        h.finish_u64()
    }
}
