//! FCU-native Proposition Type Checker (`fcu_ptc`) operating directly on `semantic_pool::TermId`,
//! `semantic_pool::TypeRef`, and `fcu::Fcu` (replacing legacy `compiler/ptc` with zero `nir`).
//!
//! Algorithmic foundations:
//! - Congruence closure / E-graph equivalence (P. J. Downey, R. Sethi & R. E. Tarjan, JACM 1980)
//!   and cooperating decision-procedure combination (G. Nelson & D. C. Oppen, ACM TOPLAS 1979).
//!
//! Strictly obeys `AGENTS.md` §5:
//! - Handles ONLY type propositions (program state, memory, and resource specs belong to `fcu_verify`).
//! - `NormalForm` heads NEVER unfold (`Identity<u32> != u32`).
//! - `TypeRef { core, env }` equality strictly requires BOTH `core` AND `RuntimeEnvId` equivalence.
//! - Zero special-casing for `Tuple` or `meta.List<Type>`.
//! - Error rows and effect rows are strictly separated.
//! - `LocalPtcStack` provides O(1) `checkpoint()` / `rollback()` with zero global mutation.

pub mod classification;
pub mod congruence;
pub mod context;
pub mod formula;
pub mod integer;
pub mod rows;
pub mod solver;
pub mod subtype;

// ── Top-Level Canonical Re-Exports ───────────────────────────────────────────

pub use classification::{
    ClassificationConstraints, ClassificationStatus, NotSizedEval, eval_not_sized,
};
pub use congruence::{EGraph, EGraphConflict, ENode, ENodeKey, HeadKey, NodeId, RuntimeAtomKey};
pub use context::{
    FcuPtcWorld, LocalPtcStack, PlainPtcWorld, PtcCheckpoint, PtcQueryWorld, type_head_key,
};
pub use formula::{
    Atom, AtomDisplay, Budget, CmpOp, CompatibilityDomain, Formula, FormulaDisplay, MatchDomain,
    MatchPattern, QueryOutcome, RowKind, TypeKind, term_has_bound_or_hole,
};
pub use integer::{IntegerConstraints, IntegerStatus, bigint_to_i128};
pub use rows::{
    EffectRowSummary, ErrorRowSummary, RowConstraints, RowStatus, extract_effect_row,
    extract_error_row, is_closed_non_effect_class, is_closed_non_error_class,
};
pub use semantic_pool::PtcWorld;
pub use solver::{Lit, entails, is_satisfiable};
pub use subtype::{RelationConstraints, RelationStatus};

use semantic_pool::{DeclId, ExtraSlice, TermId, TypeRef};

/// Top-level convenience helper: decide `stack.assumptions ⊨ TypeEq(left, right)`.
#[inline]
pub fn prove_type_eq<W: PtcQueryWorld + ?Sized>(
    stack: &LocalPtcStack,
    world: &mut W,
    left: TypeRef,
    right: TypeRef,
    budget: Budget,
) -> QueryOutcome {
    stack.prove_type_eq(world, left, right, budget)
}

/// Top-level convenience helper: decide `stack.assumptions ⊨ Subtype(sub, sup)`.
#[inline]
pub fn prove_subtype<W: PtcQueryWorld + ?Sized>(
    stack: &LocalPtcStack,
    world: &mut W,
    sub: TypeRef,
    sup: TypeRef,
    budget: Budget,
) -> QueryOutcome {
    stack.prove_subtype(world, sub, sup, budget)
}

/// Top-level convenience helper: decide `stack.assumptions ⊨ HasTrait(subject, interface, args)`.
#[inline]
pub fn prove_trait_bound<W: PtcQueryWorld + ?Sized>(
    stack: &LocalPtcStack,
    world: &mut W,
    subject: TermId,
    interface: DeclId,
    args: ExtraSlice,
    budget: Budget,
) -> QueryOutcome {
    stack.prove_trait_bound(world, subject, interface, args, budget)
}
