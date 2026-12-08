//! Type-proposition coordination. No program state, memory predicates, user
//! equality overloads or conversion relations are admitted here.
//!
//! These theory fragments cover type equality, integer difference logic, Boolean combinations,
//! closed structural constructors and explicitly admitted normal-form
//! congruence. Abstract satisfiability is never itself a source witness.
mod boolean;
mod conflicts;
#[cfg(test)]
mod congruence;

use conflicts::Conflict;

mod effects;
mod error_results;
mod learning;
mod model_applications;
mod model_domain;
mod model_effects;

use model_domain::closed_type;

mod model_search;
mod search;
mod type_candidates;
mod type_inputs;
mod value_indices;

pub use model_applications::TypeApplication;
pub use type_inputs::{TypeInputOutcome, TypeInputSolution};

mod declaration_theory;

pub use declaration_theory::{
    ConstructorContracts, DeclarationTheory, EnumVariantSummary, NominalConstructors,
    PredicateRule, StructFieldSummary,
};

mod theory_state;

use theory_state::Classes;

mod traits;

pub use traits::TraitQuery;

mod classification;

pub use classification::{KindQuery, TypeKind};

mod not_sized;

pub use not_sized::NotSizedQuery;

mod has_field;
mod head_shape;

pub use has_field::HasFieldQuery;
pub use head_shape::HeadShapeQuery;

mod bitvec;
mod compatible;
mod matches;
mod predicate_call;
mod qualifier;
mod slot;
mod subtype;
mod universe;

pub use bitvec::{BvSignedLeQuery, BvUnsignedLeQuery};
pub use compatible::{CompatibilityDomain, CompatibleQuery};
pub use matches::{MatchDomain, MatchPattern, MatchesQuery};
pub use predicate_call::PredicateCallQuery;
pub use qualifier::{QualifiedQuery, TypeQualifier};
pub use slot::{SlotQuery, SlotSelector};
pub use subtype::SubtypeQuery;
pub use universe::{Universe, UniverseQuery};

mod rows;

pub use rows::{RowContainsQuery, RowDisjointQuery, RowKind, RowLabel, RowSubsetQuery};

mod integer;

pub use integer::{IntCongruent, IntLe, IntegerBoundProof, IntegerTerm};

use nir::{DeclarationId, Primitive, Sort, Term};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Equality(pub Term, pub Term);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Atom {
    TypeEqual(Equality),
    IntLe(IntLe),
    IntCongruent(IntCongruent),
    Kind(KindQuery),
    NotSized(NotSizedQuery),
    InUniverse(UniverseQuery),
    Qualified(QualifiedQuery),
    HasSlot(SlotQuery),
    HasHeadShape(HeadShapeQuery),
    HasField(HasFieldQuery),
    Matches(MatchesQuery),
    Compatible(CompatibleQuery),
    Subtype(SubtypeQuery),
    BvUnsignedLe(BvUnsignedLeQuery),
    BvSignedLe(BvSignedLeQuery),
    RowContains(RowContainsQuery),
    RowSubset(RowSubsetQuery),
    RowDisjoint(RowDisjointQuery),
    Trait(TraitQuery),
    PredicateCall(PredicateCallQuery),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Formula {
    True,
    False,
    Equal(Equality),
    IntLe(IntLe),
    IntCongruent(IntCongruent),
    Kind(KindQuery),
    NotSized(NotSizedQuery),
    InUniverse(UniverseQuery),
    Qualified(QualifiedQuery),
    HasSlot(SlotQuery),
    HasHeadShape(HeadShapeQuery),
    HasField(HasFieldQuery),
    Matches(MatchesQuery),
    Compatible(CompatibleQuery),
    Subtype(SubtypeQuery),
    BvUnsignedLe(BvUnsignedLeQuery),
    BvSignedLe(BvSignedLeQuery),
    RowContains(RowContainsQuery),
    RowSubset(RowSubsetQuery),
    RowDisjoint(RowDisjointQuery),
    Trait(TraitQuery),
    PredicateCall(PredicateCallQuery),
    Not(Box<Formula>),
    And(Vec<Formula>),
    Or(Vec<Formula>),
}

impl Formula {
    pub fn from_predicate(predicate: &nir::program::TypePredicate) -> Self {
        use nir::program::TypePredicate as P;
        match predicate {
            P::Trait(requirement) => Self::Trait(requirement.into()),
            P::Kind(ty, kind) => Self::kind(ty.clone(), *kind),
            P::NotSized(ty) => Self::not_sized(ty.clone()),
            P::HasField { subject, field } => Self::HasField(HasFieldQuery {
                ty: subject.clone(),
                field: field.clone(),
            }),
            P::InUniverse(ty, universe) => Self::in_universe(ty.clone(), *universe),
            P::Qualified(ty, qualifier) => Self::qualified(ty.clone(), *qualifier),
            P::HasSlot { subject, slot } => Self::has_slot(subject.clone(), slot.clone()),
            P::Matches {
                domain,
                subject,
                pattern,
            } => Self::matches(*domain, subject.clone(), pattern.clone()),
            P::Compatible {
                domain,
                left,
                right,
            } => Self::compatible(*domain, left.clone(), right.clone()),
            P::Subtype { sub, sup } => Self::subtype(sub.clone(), sup.clone()),
            P::BvUnsignedLe { left, right, width } => {
                Self::bv_unsigned_le(left.clone(), right.clone(), *width)
            }
            P::BvSignedLe { left, right, width } => {
                Self::bv_signed_le(left.clone(), right.clone(), *width)
            }
            P::HasHeadShape { subject, head } => Self::has_head_shape(subject.clone(), *head),
            P::IntCongruent {
                term,
                remainder,
                modulus,
            } => Self::int_congruent(term.clone(), *remainder, *modulus),
            P::RowContains { kind, row, label } => {
                Self::row_contains(*kind, row.clone(), label.clone())
            }
            P::RowSubset { kind, left, right } => {
                Self::row_subset_with_kind(*kind, left.clone(), right.clone())
            }
            P::RowDisjoint { kind, left, right } => {
                Self::row_disjoint_with_kind(*kind, left.clone(), right.clone())
            }
            P::PredicateCall {
                definition,
                arguments,
            } => Self::predicate_call(*definition, arguments.clone(), Vec::new()),
            P::Bool(true) => Self::True,
            P::Bool(false) => Self::False,
            P::Equal(a, b) => Self::equal(a.clone(), b.clone()),
            P::IntLe(left, right) => Self::int_le(left.clone(), right.clone()),
            P::Not(inner) => Self::from_predicate(inner).negate(),
            P::And(items) => Self::And(items.iter().map(Self::from_predicate).collect()),
            P::Or(items) => Self::Or(items.iter().map(Self::from_predicate).collect()),
        }
    }

    pub fn equal(left: Term, right: Term) -> Self {
        Self::Equal(Equality(left, right))
    }

    pub fn int_le(left: IntegerTerm, right: IntegerTerm) -> Self {
        Self::IntLe(IntLe { left, right })
    }

    pub fn int_congruent(term: IntegerTerm, remainder: i128, modulus: i128) -> Self {
        Self::IntCongruent(IntCongruent {
            term,
            remainder,
            modulus,
        })
    }

    pub fn kind(ty: Term, kind: TypeKind) -> Self {
        Self::Kind(KindQuery { ty, kind })
    }

    pub fn not_sized(ty: Term) -> Self {
        Self::NotSized(NotSizedQuery { ty })
    }

    pub fn in_universe(ty: Term, universe: Universe) -> Self {
        Self::InUniverse(UniverseQuery { ty, universe })
    }

    pub fn qualified(ty: Term, qualifier: TypeQualifier) -> Self {
        Self::Qualified(QualifiedQuery { ty, qualifier })
    }

    pub fn has_slot(ty: Term, slot: SlotSelector) -> Self {
        Self::HasSlot(SlotQuery { ty, slot })
    }

    pub fn has_head_shape(ty: Term, head: DeclarationId) -> Self {
        Self::HasHeadShape(HeadShapeQuery { ty, head })
    }

    pub fn matches(domain: MatchDomain, subject: Term, pattern: MatchPattern) -> Self {
        Self::Matches(MatchesQuery {
            domain,
            subject,
            pattern,
        })
    }

    pub fn compatible(domain: CompatibilityDomain, left: Term, right: Term) -> Self {
        Self::Compatible(CompatibleQuery {
            domain,
            left,
            right,
        })
    }

    pub fn subtype(sub: Term, sup: Term) -> Self {
        Self::Subtype(SubtypeQuery { sub, sup })
    }

    pub fn bv_unsigned_le(left: Term, right: Term, width: u32) -> Self {
        Self::BvUnsignedLe(BvUnsignedLeQuery { left, right, width })
    }

    pub fn bv_signed_le(left: Term, right: Term, width: u32) -> Self {
        Self::BvSignedLe(BvSignedLeQuery { left, right, width })
    }

    pub fn predicate_call(
        definition: DeclarationId,
        arguments: Vec<Term>,
        dependencies: Vec<DeclarationId>,
    ) -> Self {
        Self::PredicateCall(PredicateCallQuery {
            definition,
            arguments,
            dependencies,
        })
    }

    pub fn row_contains(kind: RowKind, row: Term, label: RowLabel) -> Self {
        Self::RowContains(RowContainsQuery { kind, row, label })
    }

    pub fn row_subset(left: Term, right: Term) -> Self {
        Self::RowSubset(RowSubsetQuery {
            kind: RowKind::Error,
            left,
            right,
        })
    }

    pub fn row_subset_with_kind(kind: RowKind, left: Term, right: Term) -> Self {
        Self::RowSubset(RowSubsetQuery { kind, left, right })
    }

    pub fn row_disjoint(left: Term, right: Term) -> Self {
        Self::RowDisjoint(RowDisjointQuery {
            kind: RowKind::Error,
            left,
            right,
        })
    }

    pub fn row_disjoint_with_kind(kind: RowKind, left: Term, right: Term) -> Self {
        Self::RowDisjoint(RowDisjointQuery { kind, left, right })
    }

    pub fn negate(self) -> Self {
        Self::Not(Box::new(self))
    }

    pub fn implies(self, consequence: Formula) -> Self {
        Self::Or(vec![self.negate(), consequence])
    }

    /// Return true when this proposition mentions any De Bruijn bound slot or
    /// unresolved hole, so callers never copy frame-relative premises into an
    /// unrelated definition scope.
    pub fn has_bound_or_hole(&self) -> bool {
        let mut pending = vec![self];
        while let Some(formula) = pending.pop() {
            match formula {
                Self::Equal(Equality(left, right)) => {
                    if term_has_bound_or_hole(left) || term_has_bound_or_hole(right) {
                        return true;
                    }
                }
                Self::Kind(KindQuery { ty, .. })
                | Self::NotSized(NotSizedQuery { ty })
                | Self::InUniverse(UniverseQuery { ty, .. })
                | Self::Qualified(QualifiedQuery { ty, .. })
                | Self::HasSlot(SlotQuery { ty, .. })
                | Self::HasHeadShape(HeadShapeQuery { ty, .. }) => {
                    if term_has_bound_or_hole(ty) {
                        return true;
                    }
                }
                Self::HasField(HasFieldQuery { ty, field }) => {
                    if term_has_bound_or_hole(ty) || term_has_bound_or_hole(field) {
                        return true;
                    }
                }
                Self::Matches(MatchesQuery {
                    subject, pattern, ..
                }) => {
                    if term_has_bound_or_hole(subject)
                        || matches::pattern_has_bound_or_hole(pattern)
                    {
                        return true;
                    }
                }
                Self::Compatible(CompatibleQuery { left, right, .. })
                | Self::BvUnsignedLe(BvUnsignedLeQuery { left, right, .. })
                | Self::BvSignedLe(BvSignedLeQuery { left, right, .. }) => {
                    if term_has_bound_or_hole(left) || term_has_bound_or_hole(right) {
                        return true;
                    }
                }
                Self::Subtype(SubtypeQuery { sub, sup }) => {
                    if term_has_bound_or_hole(sub) || term_has_bound_or_hole(sup) {
                        return true;
                    }
                }
                Self::PredicateCall(PredicateCallQuery { arguments, .. }) => {
                    if arguments.iter().any(term_has_bound_or_hole) {
                        return true;
                    }
                }
                Self::RowContains(RowContainsQuery { row, label, .. }) => {
                    if term_has_bound_or_hole(row) {
                        return true;
                    }
                    match label {
                        RowLabel::Error(ty) => {
                            if term_has_bound_or_hole(ty) {
                                return true;
                            }
                        }
                        RowLabel::Effect(op) => {
                            if op.arguments.iter().any(term_has_bound_or_hole) {
                                return true;
                            }
                        }
                    }
                }
                Self::RowSubset(RowSubsetQuery { left, right, .. })
                | Self::RowDisjoint(RowDisjointQuery { left, right, .. }) => {
                    if term_has_bound_or_hole(left) || term_has_bound_or_hole(right) {
                        return true;
                    }
                }
                Self::Trait(TraitQuery {
                    subject, arguments, ..
                }) => {
                    if term_has_bound_or_hole(subject)
                        || arguments.iter().any(term_has_bound_or_hole)
                    {
                        return true;
                    }
                }
                Self::Not(inner) => pending.push(inner),
                Self::And(parts) | Self::Or(parts) => pending.extend(parts),
                Self::True | Self::False | Self::IntLe(_) | Self::IntCongruent(_) => {}
            }
        }
        false
    }
}

fn term_has_bound_or_hole(root: &Term) -> bool {
    let mut pending = vec![root];
    while let Some(term) = pending.pop() {
        if matches!(term, Term::Bound { .. } | Term::Hole { .. }) {
            return true;
        }
        term.visit_children(|child| {
            pending.push(child);
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap_or_else(|never| match never {});
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AssumptionsBudget {
    cost: usize,
    max_depth: usize,
    valid: bool,
}

impl Default for AssumptionsBudget {
    fn default() -> Self {
        Self {
            cost: 0,
            max_depth: 0,
            valid: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    // Branches share immutable snapshots. Each mutation detaches only its own
    // component; no candidate may add authority or premises to another branch.
    scope: Arc<Vec<Vec<Sort>>>,
    assumptions: Arc<Vec<Formula>>,
    assumptions_budget: AssumptionsBudget,
    theory: DeclarationTheory,
    disallow_synthetic_nominals: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub steps: usize,
    /// Bound syntax/proof nesting and active search decisions. Propagated
    /// literals consume steps without introducing another decision level.
    pub max_depth: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            steps: 10_000_000,
            max_depth: 128,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnknownReason {
    BudgetExhausted,
    UnvalidatedModel,
    ArithmeticRange,
    /// A type-query prerequisite in the owning world has not been established.
    /// The explanation is diagnostic data, never a negative proposition.
    UnresolvedPrerequisite(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationError {
    BudgetExhausted,
    IllFormed(String),
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BudgetExhausted => write!(f, "(type-proposition-validation-budget-exhausted)"),
            Self::IllFormed(message) => write!(f, "(ill-formed-type-proposition {message:?})"),
        }
    }
}

impl std::error::Error for ValidationError {}

#[derive(Clone, Debug)]
pub enum Outcome {
    Entailed(Proof),
    NotEntailed(Witness),
    Unknown {
        reason: UnknownReason,
        residual: Formula,
    },
    IllFormed(String),
}

#[derive(Clone, Debug)]
pub struct Proof {
    pub scope: Arc<Vec<Vec<Sort>>>,
    // Proofs own their support. There is no cross-context learned fact cache.
    pub assumptions: Arc<Vec<Formula>>,
    pub goal: Formula,
    pub constructors: ConstructorContracts,
    pub tree: ProofTree,
}

/// Immutable proof DAG payloads. Cloning a root shares its subproofs and terms;
/// sharing never bypasses independent replay under the proof's own premises.
#[derive(Clone, Debug)]
pub enum ProofTree {
    BooleanConflict,
    IntegerBound(IntegerBoundProof),
    /// Unit root clauses followed by a falsified clause, independently replayed.
    ClauseConflict(Arc<[usize]>),
    /// An inconsistent subset of literals present on the current branch.
    TheoryConflict(Arc<[(Atom, bool)]>),
    /// A previously established contradiction under exactly these premises.
    Lemma {
        premises: Arc<[(Atom, bool)]>,
        proof: Arc<ProofTree>,
    },
    Split {
        atom: Arc<Atom>,
        negative: Arc<ProofTree>,
        positive: Arc<ProofTree>,
    },
}

/// A Type input in the surrounding lexical scope, indexed from its innermost
/// frame. This is model evidence, never a declaration identity or a new axiom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TypeBinder {
    pub depth: u32,
    pub index: usize,
}

impl TypeBinder {
    fn term(self) -> Term {
        Term::Bound {
            depth: self.depth,
            index: self.index,
            sort: Sort::Type,
        }
    }

    fn runtime_term(self) -> Term {
        Term::Bound {
            depth: self.depth,
            index: self.index,
            sort: Sort::Runtime,
        }
    }
}

impl fmt::Display for TypeBinder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(type-binder (depth {}) (index {}))",
            self.depth, self.index
        )
    }
}

#[derive(Clone, Debug)]
pub struct Witness {
    pub applications: Vec<TypeApplication>,
    pub scope: Arc<Vec<Vec<Sort>>>,
    pub constructors: ConstructorContracts,
    pub types: BTreeMap<DeclarationId, Term>,
    pub bound_types: BTreeMap<TypeBinder, Term>,
    pub runtimes: BTreeMap<DeclarationId, Term>,
    pub bound_runtimes: BTreeMap<TypeBinder, Term>,
    pub integers: BTreeMap<DeclarationId, i128>,
    pub synthetic_nominals: BTreeMap<DeclarationId, nir::NominalKind>,
    pub assumptions: Arc<Vec<Formula>>,
    pub goal: Formula,
}

#[derive(Clone, Copy)]
pub(crate) struct ModelEnv<'a> {
    pub(crate) types: &'a BTreeMap<DeclarationId, Term>,
    pub(crate) bound_types: &'a BTreeMap<TypeBinder, Term>,
    pub(crate) runtimes: &'a BTreeMap<DeclarationId, Term>,
    pub(crate) bound_runtimes: &'a BTreeMap<TypeBinder, Term>,
    pub(crate) applications: &'a model_applications::Applications,
    pub(crate) integers: &'a BTreeMap<DeclarationId, i128>,
    pub(crate) synthetic_nominals: &'a BTreeMap<DeclarationId, nir::NominalKind>,
    pub(crate) theory: &'a DeclarationTheory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProofError {
    Invalid,
    BudgetExhausted,
    ArithmeticRange,
}

impl Context {
    /// An explicit lexical type-input scope. The default context remains closed.
    /// Each frame lists its binding sorts, outermost first. Proofs retain these
    /// frames and cannot be replayed after changing or removing them.
    pub fn with_scope(scope: Vec<Vec<Sort>>) -> Self {
        Self {
            scope: Arc::new(scope),
            ..Self::default()
        }
    }

    /// Copy admitted global theory into a newly declared lexical scope.
    /// Local assumptions must be supplied explicitly in that scope.
    pub fn theory_in_scope(&self, scope: Vec<Vec<Sort>>) -> Self {
        Self {
            scope: Arc::new(scope),
            assumptions: Arc::default(),
            assumptions_budget: Default::default(),
            theory: self.theory.clone(),
            disallow_synthetic_nominals: self.disallow_synthetic_nominals,
        }
    }

    pub fn scope(&self) -> &[Vec<Sort>] {
        &self.scope
    }

    pub fn admit_tuple_head(&mut self, head: DeclarationId) {
        Arc::make_mut(&mut self.theory.constructors.tuple_heads).insert(head);
    }

    pub fn admit_list_inference_head(&mut self, head: DeclarationId) {
        Arc::make_mut(&mut self.theory.list_inference_heads).insert(head);
    }

    pub fn is_list_inference_head(&self, head: DeclarationId) -> bool {
        self.theory.list_inference_heads.contains(&head)
    }

    /// Recognize the compiler-bound List domain without unfolding its head.
    pub fn is_list_type(&self, ty: &Term) -> bool {
        matches!(ty, Term::NormalForm { head, sort: Sort::Type, arguments }
            if self.is_list_inference_head(*head) && arguments.len() == 1
                && arguments[0].sort() == Sort::Type)
    }

    pub fn is_tuple_head(&self, head: DeclarationId) -> bool {
        self.theory.constructors.tuple_heads.contains(&head)
    }

    pub fn is_tuple_type(&self, ty: &Term) -> bool {
        matches!(ty, Term::NormalForm { head, sort: Sort::Type, arguments }
            if self.is_tuple_head(*head) && arguments.len() == 1 && arguments[0].sort() == Sort::ComptimeValue)
    }

    pub fn is_array_head(&self, head: DeclarationId) -> bool {
        self.theory.constructors.array_heads.contains(&head)
    }

    pub fn is_array_type(&self, ty: &Term) -> bool {
        matches!(
            ty,
            Term::NormalForm {
                head,
                sort: Sort::Type,
                arguments,
            } if self.is_array_head(*head)
                && arguments.len() == 2
                && arguments[0].sort() == Sort::Type
                && arguments[1].sort() != Sort::Type
        )
    }

    pub fn is_storage_head(&self, head: DeclarationId) -> bool {
        self.theory.constructors.storage_heads.contains(&head)
    }

    pub fn is_storage_type(&self, ty: &Term) -> bool {
        matches!(
            ty,
            Term::NormalForm {
                head,
                sort: Sort::Type,
                arguments,
            } if self.is_storage_head(*head)
                && arguments.len() == 1
                && arguments[0].sort() == Sort::Type
        )
    }

    pub fn is_builtin_normal_head(&self, head: DeclarationId) -> bool {
        self.is_tuple_head(head)
            || self.is_list_inference_head(head)
            || self.is_array_head(head)
            || self.is_storage_head(head)
    }

    pub fn is_builtin_normal_type(&self, ty: &Term) -> bool {
        self.is_tuple_type(ty)
            || self.is_list_type(ty)
            || self.is_array_type(ty)
            || self.is_storage_type(ty)
    }

    /// Fast outer-constructor disjointness consistent with PTC's type theory.
    /// Never grants disjointness to opaque normal-form heads, unclosed
    /// computations, or empty error-result wrappers.
    pub fn distinct_outer_types(&self, left: &Term, right: &Term) -> bool {
        self.distinct_outer_types_at(left, right, 0)
    }

    fn distinct_outer_types_at(&self, left: &Term, right: &Term, depth: usize) -> bool {
        if distinct_outer_type_heads(left, right) {
            return true;
        }
        if (self.is_tuple_type(left) && self.evaluate_kind(TypeKind::Tuple, right) == Some(false))
            || (self.is_tuple_type(right)
                && self.evaluate_kind(TypeKind::Tuple, left) == Some(false))
        {
            return true;
        }
        let non_list = |term: &Term| {
            constructor(term).is_some()
                || self.is_tuple_type(term)
                || self.is_array_type(term)
                || self.is_storage_type(term)
                || matches!(term, Term::Primitive(Primitive::Unit) | Term::Record(_))
                || matches!(term, Term::ErrorResult { errors, .. } if !errors.is_empty())
        };
        if (self.is_list_type(left) && non_list(right))
            || (self.is_list_type(right) && non_list(left))
        {
            return true;
        }
        let non_array = |term: &Term| {
            constructor(term).is_some()
                || self.is_tuple_type(term)
                || self.is_list_type(term)
                || self.is_storage_type(term)
                || matches!(term, Term::Primitive(Primitive::Unit) | Term::Record(_))
                || matches!(term, Term::ErrorResult { errors, .. } if !errors.is_empty())
        };
        if (self.is_array_type(left) && non_array(right))
            || (self.is_array_type(right) && non_array(left))
        {
            return true;
        }
        let non_storage = |term: &Term| {
            constructor(term).is_some()
                || self.is_tuple_type(term)
                || self.is_list_type(term)
                || self.is_array_type(term)
                || matches!(term, Term::Primitive(Primitive::Unit) | Term::Record(_))
                || matches!(term, Term::ErrorResult { errors, .. } if !errors.is_empty())
        };
        if (self.is_storage_type(left) && non_storage(right))
            || (self.is_storage_type(right) && non_storage(left))
        {
            return true;
        }
        if (matches!(left, Term::Record(_))
            && (constructor(right).is_some() || matches!(right, Term::Primitive(Primitive::Unit))))
            || (matches!(right, Term::Record(_))
                && (constructor(left).is_some()
                    || matches!(left, Term::Primitive(Primitive::Unit))))
        {
            return true;
        }
        let non_error = |term: &Term| {
            constructor(term).is_some()
                || self.is_builtin_normal_type(term)
                || matches!(term, Term::Primitive(Primitive::Unit) | Term::Record(_))
        };
        if (matches!(left, Term::ErrorResult { errors, .. } if !errors.is_empty())
            && non_error(right))
            || (matches!(right, Term::ErrorResult { errors, .. } if !errors.is_empty())
                && non_error(left))
        {
            return true;
        }
        if depth >= 16 {
            return false;
        }
        match (left, right) {
            (
                Term::Nominal {
                    declaration: d1,
                    arguments: a1,
                },
                Term::Nominal {
                    declaration: d2,
                    arguments: a2,
                },
            ) if d1 == d2 && a1.len() == a2.len() => a1.iter().zip(a2).any(|(l, r)| {
                l.sort() == Sort::Type
                    && r.sort() == Sort::Type
                    && self.distinct_outer_types_at(l, r, depth + 1)
            }),
            (Term::Optional(a), Term::Optional(b)) | (Term::Pointer(a), Term::Pointer(b)) => {
                self.distinct_outer_types_at(a, b, depth + 1)
            }
            (Term::Tuple(a), Term::Tuple(b)) if a.len() == b.len() => a
                .iter()
                .zip(b)
                .any(|(l, r)| self.distinct_outer_types_at(l, r, depth + 1)),
            (
                Term::NormalForm {
                    head: h1,
                    sort: Sort::Type,
                    arguments: a1,
                },
                Term::NormalForm {
                    head: h2,
                    sort: Sort::Type,
                    arguments: a2,
                },
            ) if (self.is_array_head(*h1) || self.is_storage_head(*h1))
                && (self.is_array_head(*h2) || self.is_storage_head(*h2)) =>
            {
                h1 != h2
                    || (a1.len() == a2.len()
                        && a1.iter().zip(a2).any(|(l, r)| {
                            (l.sort() == Sort::Type
                                && r.sort() == Sort::Type
                                && self.distinct_outer_types_at(l, r, depth + 1))
                                || matches!((l, r), (Term::Integer(x), Term::Integer(y)) if x != y)
                        }))
            }
            _ => false,
        }
    }

    /// Validate that `ty` lies in the runtime-representable domain of A11 `NotSized`.
    pub fn check_not_sized_domain(&self, ty: &Term) -> Result<(), &'static str> {
        match not_sized::evaluate_in(ty, &self.theory) {
            not_sized::NotSizedStatus::InvalidRepresentation(message) => Err(message),
            not_sized::NotSizedStatus::Known(_) | not_sized::NotSizedStatus::Unknown => Ok(()),
        }
    }

    fn evaluate_kind(&self, kind: TypeKind, ty: &Term) -> Option<bool> {
        evaluate_kind_with_heads(
            kind,
            ty,
            &self.theory.constructors.nominal_constructors,
            &self.theory.constructors.tuple_heads,
        )
    }

    pub fn assumptions(&self) -> &[Formula] {
        &self.assumptions
    }

    /// Restore declaration theory from checked owned NIR, without importing any
    /// caller assumptions or equations from function bodies. External head
    /// descriptors are compiler-issued contracts, as in required computation.
    pub fn from_package(package: &nir::program::Package) -> Result<Self, &'static str> {
        Self::from_package_metered(package, &mut 100_000).map_err(|error| error.message())
    }

    /// Build declaration theory using the caller's remaining construction work.
    /// The temporary context becomes observable only after all metadata checks.
    pub fn from_package_metered(
        package: &nir::program::Package,
        fuel: &mut usize,
    ) -> Result<Self, nir::normal_forms::ValidationError> {
        DeclarationTheory::from_package_metered(package, fuel).map(DeclarationTheory::into_context)
    }

    /// Replay a refutation against this exact scope and its admitted contracts.
    /// This checks the tree, not merely whether a fresh search proves the goal.
    pub fn verify_proof(&self, proof: &Proof, budget: Budget) -> Result<(), ProofError> {
        self.verify_proof_metered(proof, &mut { budget })
    }

    /// Replay using the caller's remaining work, including rejection and
    /// exhaustion. The proof and context remain immutable on every outcome.
    pub fn verify_proof_metered(
        &self,
        proof: &Proof,
        budget: &mut Budget,
    ) -> Result<(), ProofError> {
        let mut steps = budget.steps;
        let result = (|| {
            let max_depth = budget.max_depth.min(256);
            for formula in self
                .assumptions
                .iter()
                .chain(proof.assumptions.iter())
                .chain(std::iter::once(&proof.goal))
            {
                if !within_limits(formula, max_depth, &mut steps) {
                    return Err(ProofError::BudgetExhausted);
                }
            }
            if (!Arc::ptr_eq(&proof.scope, &self.scope) && *proof.scope != *self.scope)
                || (!Arc::ptr_eq(&proof.assumptions, &self.assumptions)
                    && *proof.assumptions != *self.assumptions)
            {
                return Err(ProofError::Invalid);
            }
            self.theory
                .constructors
                .verify(&proof.constructors, &mut steps)?;
            let mut formulas = (*self.assumptions).clone();
            formulas.push(proof.goal.clone().negate());
            let raw_formula = Formula::And(formulas);
            let formula = if self.theory.predicate_rules.is_empty() {
                raw_formula
            } else {
                predicate_call::unfold_formula(&raw_formula, &self.theory, &self.scope, &mut steps)
                    .map_err(|_| ProofError::BudgetExhausted)?
            };
            let mut atoms = Vec::new();
            let mut terms = Terms::default();
            collect_in_theory(
                &formula,
                &mut atoms,
                &mut terms,
                0,
                max_depth,
                &self.scope,
                &self.theory,
            )
            .map_err(|message| {
                if message == "depth budget" {
                    ProofError::BudgetExhausted
                } else {
                    ProofError::Invalid
                }
            })?;
            let mut search = Search {
                boolean: None,
                theory_state: None,
                learned: learning::Clauses::default(),
                context: self,
                formula: &formula,
                atoms: &atoms,
                terms: &terms,
                steps,
                max_depth,
            };
            let result = search.check_tree(&proof.tree, &mut vec![None; atoms.len()], 0);
            steps = search.steps;
            result
        })();
        budget.steps = steps;
        result
    }

    /// Validate a concrete counterexample against this exact scope, without
    /// rerunning proof search or trusting the producer's Boolean assignment.
    pub fn verify_witness(&self, witness: &Witness, budget: Budget) -> Result<(), ProofError> {
        self.verify_witness_metered(witness, &mut { budget })
    }

    /// Replay consumes the caller's shared search allowance, including failures.
    pub fn verify_witness_metered(
        &self,
        witness: &Witness,
        budget: &mut Budget,
    ) -> Result<(), ProofError> {
        let fuel = &mut budget.steps;
        let limit = budget.max_depth.min(256);
        let mut mentioned_nominals = BTreeSet::new();
        for formula in self
            .assumptions
            .iter()
            .chain(witness.assumptions.iter())
            .chain(std::iter::once(&witness.goal))
        {
            visit_input_terms(Input::Formula(formula), limit, fuel, |term| {
                if let Some(id) = model_domain::nullary_nominal(term) {
                    mentioned_nominals.insert(id);
                }
                Ok(())
            })?;
        }
        if !witness.synthetic_nominals.is_empty() && self.disallow_synthetic_nominals {
            return Err(ProofError::Invalid);
        }
        for &id in witness.synthetic_nominals.keys() {
            *fuel = fuel.checked_sub(1).ok_or(ProofError::BudgetExhausted)?;
            if mentioned_nominals.contains(&id)
                || self
                    .theory
                    .constructors
                    .nominal_constructors
                    .contains_key(&id)
                || self.formed_nullary_nominals().contains_declaration(id)
            {
                return Err(ProofError::Invalid);
            }
        }
        let admit_nominal = |term: &Term| {
            if let Some(id) = model_domain::nullary_nominal(term)
                && !mentioned_nominals.contains(&id)
                && !self.formed_nullary_nominals().contains_declaration(id)
                && !witness.synthetic_nominals.contains_key(&id)
            {
                return Err(ProofError::Invalid);
            }
            Ok(())
        };
        for binder in witness.bound_types.keys() {
            *fuel = fuel.checked_sub(1).ok_or(ProofError::BudgetExhausted)?;
            binder
                .term()
                .check_scope(&self.scope)
                .map_err(|_| ProofError::Invalid)?;
        }
        for binder in witness.bound_runtimes.keys() {
            *fuel = fuel.checked_sub(1).ok_or(ProofError::BudgetExhausted)?;
            binder
                .runtime_term()
                .check_scope(&self.scope)
                .map_err(|_| ProofError::Invalid)?;
        }
        for ty in witness.types.values().chain(witness.bound_types.values()) {
            visit_input_terms(Input::Term(ty), limit, fuel, admit_nominal)?;
            if !closed_type(ty, &self.theory.constructors.nominal_constructors) {
                return Err(ProofError::Invalid);
            }
        }
        for rt in witness
            .runtimes
            .values()
            .chain(witness.bound_runtimes.values())
        {
            visit_input_terms(Input::Term(rt), limit, fuel, |_| Ok(()))?;
            if rt.sort() != Sort::Runtime || !model_applications::fixed_argument(rt) {
                return Err(ProofError::Invalid);
            }
        }
        if *fuel < witness.integers.len() {
            return Err(ProofError::BudgetExhausted);
        }
        *fuel -= witness.integers.len();
        if (!Arc::ptr_eq(&witness.scope, &self.scope) && *witness.scope != *self.scope)
            || (!Arc::ptr_eq(&witness.assumptions, &self.assumptions)
                && *witness.assumptions != *self.assumptions)
        {
            return Err(ProofError::Invalid);
        }
        self.theory
            .constructors
            .verify(&witness.constructors, fuel)?;
        let applications =
            model_applications::index(&witness.applications, self, fuel, limit, admit_nominal)?;
        let mut unfolded_assumptions = Vec::with_capacity(self.assumptions.len());
        for assumption in self.assumptions.iter() {
            unfolded_assumptions.push(
                predicate_call::unfold_formula(assumption, &self.theory, &self.scope, fuel)
                    .map_err(|_| ProofError::BudgetExhausted)?,
            );
        }
        let unfolded_goal =
            predicate_call::unfold_formula(&witness.goal, &self.theory, &self.scope, fuel)
                .map_err(|_| ProofError::BudgetExhausted)?;
        let mut atoms = Vec::new();
        let mut terms = Terms::default();
        for formula in unfolded_assumptions
            .iter()
            .chain(std::iter::once(&unfolded_goal))
        {
            collect_in_theory(
                formula,
                &mut atoms,
                &mut terms,
                0,
                limit,
                &self.scope,
                &self.theory,
            )
            .map_err(|_| ProofError::Invalid)?;
        }
        let env = ModelEnv {
            types: &witness.types,
            bound_types: &witness.bound_types,
            runtimes: &witness.runtimes,
            bound_runtimes: &witness.bound_runtimes,
            applications: &applications,
            integers: &witness.integers,
            synthetic_nominals: &witness.synthetic_nominals,
            theory: &self.theory,
        };
        let evaluation_fuel = std::cell::Cell::new(*fuel);
        let result = (|| {
            if atoms.iter().any(|atom| {
                !matches!(atom, Atom::Trait(_) | Atom::PredicateCall(_))
                    && model_atom(atom, &env, &evaluation_fuel).is_none()
            }) {
                return Err(if evaluation_fuel.get() == 0 {
                    ProofError::BudgetExhausted
                } else {
                    ProofError::Invalid
                });
            }
            let evaluate = |formula| evaluate_model(formula, &env, &evaluation_fuel);
            if unfolded_assumptions
                .iter()
                .all(|fact| evaluate(fact) == Some(true))
                && evaluate(&unfolded_goal) == Some(false)
            {
                Ok(())
            } else {
                Err(if evaluation_fuel.get() == 0 {
                    ProofError::BudgetExhausted
                } else {
                    ProofError::Invalid
                })
            }
        })();
        *fuel = evaluation_fuel.get();
        result
    }

    /// Recover an already-mentioned structural type using equality evidence.
    /// This is an operation-local view, never normal-form reduction. Candidates
    /// under binders are not exported and disjunctions are proved, not guessed.
    pub fn structural_view(
        &self,
        ty: &Term,
        budget: Budget,
    ) -> Result<Option<(Term, Proof)>, UnknownReason> {
        self.structural_view_metered(ty, budget).0
    }

    /// Report traversal and proof work actually consumed, including failure.
    pub fn structural_view_metered(
        &self,
        ty: &Term,
        budget: Budget,
    ) -> (Result<Option<(Term, Proof)>, UnknownReason>, usize) {
        self.structural_view_with_heads_metered(ty, budget, |_| false)
    }

    /// Include caller-designated opaque heads as candidate representations.
    /// Only a proof of the original type equality exports a candidate; this
    /// neither unfolds a head nor asserts its injectivity or structural kind.
    pub fn structural_view_with_heads_metered(
        &self,
        ty: &Term,
        budget: Budget,
        accepts_head: impl Fn(DeclarationId) -> bool,
    ) -> (Result<Option<(Term, Proof)>, UnknownReason>, usize) {
        let mut fuel = budget.steps;
        let result = (|| {
            let depth = budget.max_depth.min(256);
            if !within_input_limits(Input::Term(ty), depth, &mut fuel) {
                return Err(UnknownReason::BudgetExhausted);
            }
            for assumption in self.assumptions.iter() {
                if !within_limits(assumption, depth, &mut fuel) {
                    return Err(UnknownReason::BudgetExhausted);
                }
            }
            let mut pending = vec![Input::Term(ty)];
            pending.extend(self.assumptions.iter().rev().map(Input::Formula));
            let mut candidates = Vec::new();
            let mut seen = std::collections::HashSet::new();
            while let Some(input) = pending.pop() {
                fuel = fuel.checked_sub(1).ok_or(UnknownReason::BudgetExhausted)?;
                match input {
                    Input::Formula(Formula::Equal(Equality(a, b))) => {
                        pending.push(Input::Term(b));
                        pending.push(Input::Term(a));
                    }
                    Input::Formula(Formula::Kind(query)) => pending.push(Input::Term(&query.ty)),
                    Input::Formula(Formula::NotSized(query)) => {
                        pending.push(Input::Term(&query.ty))
                    }
                    Input::Formula(Formula::InUniverse(query)) => {
                        pending.push(Input::Term(&query.ty))
                    }
                    Input::Formula(Formula::Qualified(query)) => {
                        pending.push(Input::Term(&query.ty))
                    }
                    Input::Formula(Formula::HasSlot(query)) => pending.push(Input::Term(&query.ty)),
                    Input::Formula(Formula::HasHeadShape(query)) => {
                        pending.push(Input::Term(&query.ty))
                    }
                    Input::Formula(Formula::HasField(query)) => {
                        pending.push(Input::Term(&query.field));
                        pending.push(Input::Term(&query.ty));
                    }
                    Input::Formula(Formula::Matches(query)) => {
                        let mut terms = Vec::new();
                        query.collect_terms(&mut terms);
                        pending.extend(terms.into_iter().rev().map(Input::Term));
                    }
                    Input::Formula(Formula::Compatible(query)) => {
                        pending.push(Input::Term(&query.right));
                        pending.push(Input::Term(&query.left));
                    }
                    Input::Formula(Formula::Subtype(query)) => {
                        pending.push(Input::Term(&query.sup));
                        pending.push(Input::Term(&query.sub));
                    }
                    Input::Formula(Formula::BvUnsignedLe(query)) => {
                        pending.push(Input::Term(&query.right));
                        pending.push(Input::Term(&query.left));
                    }
                    Input::Formula(Formula::BvSignedLe(query)) => {
                        pending.push(Input::Term(&query.right));
                        pending.push(Input::Term(&query.left));
                    }
                    Input::Formula(Formula::PredicateCall(query)) => {
                        pending.extend(query.arguments.iter().rev().map(Input::Term));
                    }
                    Input::Formula(Formula::RowContains(query)) => {
                        pending.push(Input::Term(&query.row));
                        match &query.label {
                            RowLabel::Error(ty) => pending.push(Input::Term(ty)),
                            RowLabel::Effect(op) => {
                                pending.extend(op.arguments.iter().rev().map(Input::Term))
                            }
                        }
                    }
                    Input::Formula(Formula::RowSubset(query)) => {
                        pending.push(Input::Term(&query.right));
                        pending.push(Input::Term(&query.left));
                    }
                    Input::Formula(Formula::RowDisjoint(query)) => {
                        pending.push(Input::Term(&query.right));
                        pending.push(Input::Term(&query.left));
                    }
                    Input::Formula(Formula::Trait(query)) => {
                        pending.extend(query.inputs().map(Input::Term))
                    }
                    Input::Formula(Formula::Not(inner)) => pending.push(Input::Formula(inner)),
                    Input::Formula(Formula::And(items) | Formula::Or(items)) => {
                        pending.extend(items.iter().rev().map(Input::Formula))
                    }
                    Input::Term(term) => {
                        // A named product is also a usable structural shape when
                        // equality is proven. This does not grant constructor
                        // injectivity or decide field-permutation identity.
                        if (constructor(term).is_some()
                            || matches!(term, Term::Record(_))
                            || matches!(term, Term::NormalForm { head, sort: Sort::Type, .. } if accepts_head(*head)))
                            && term.check_scope(&self.scope).is_ok()
                            && seen.insert(term)
                        {
                            candidates.push(term);
                        }
                        pending.extend(subterms(term).into_iter().rev().map(Input::Term));
                    }
                    _ => {}
                }
            }
            let mut unknown = None;
            let count = candidates.len();
            for (index, candidate) in candidates.into_iter().enumerate() {
                let allowance = fuel / (count - index);
                if allowance == 0 {
                    return Err(UnknownReason::BudgetExhausted);
                }
                let mut proof_budget = Budget {
                    steps: allowance,
                    max_depth: depth,
                };
                let outcome = self.prove_metered(
                    Formula::equal(ty.clone(), candidate.clone()),
                    &mut proof_budget,
                );
                fuel -= allowance - proof_budget.steps;
                match outcome {
                    Outcome::Entailed(proof) => return Ok(Some((candidate.clone(), proof))),
                    Outcome::Unknown { reason, .. } => unknown = Some(reason),
                    Outcome::NotEntailed(_) | Outcome::IllFormed(_) => {}
                }
            }
            match unknown {
                Some(reason) => Err(reason),
                None => Ok(None),
            }
        })();
        (result, budget.steps.saturating_sub(fuel))
    }

    pub fn assume(&mut self, fact: Formula) {
        if self.assumptions_budget.valid {
            if let Some((cost, depth)) = measure_formula_budget(&fact, 256) {
                self.assumptions_budget.cost = self.assumptions_budget.cost.saturating_add(cost);
                self.assumptions_budget.max_depth = self.assumptions_budget.max_depth.max(depth);
            } else {
                self.assumptions_budget.valid = false;
            }
        }
        Arc::make_mut(&mut self.assumptions).push(fact);
    }

    /// The caller supplies the audited head contract, never just a purity flag.
    pub fn admit_congruence(&mut self, head: DeclarationId) {
        Arc::make_mut(&mut self.theory.constructors.congruence_heads).insert(head);
    }

    /// Register a generative nominal declaration whose semantic arguments are
    /// part of its identity. This does not admit any normal-form inverse.
    pub fn admit_nominal_constructor(&mut self, declaration: DeclarationId) {
        Arc::make_mut(&mut self.theory.constructors.nominal_constructors)
            .entry(declaration)
            .or_insert(None);
    }

    pub fn admit_nominal_kind(&mut self, declaration: DeclarationId, kind: nir::NominalKind) {
        let entries = &mut self.theory.constructors.nominal_constructors;
        if let Some(previous) = entries.get(&declaration).copied().flatten() {
            if previous == kind {
                return;
            }
            self.theory.formed_nominals.remove(previous, declaration);
        }
        Arc::make_mut(entries).insert(declaration, Some(kind));
    }

    pub fn is_nominal_constructor(&self, declaration: DeclarationId) -> bool {
        self.theory
            .constructors
            .nominal_constructors
            .contains_key(&declaration)
    }

    /// Branch facts are isolated by copy-on-write ownership. Read-only forks
    /// do not copy formulas or declaration sets. Dropping a fork cannot leave
    /// equalities or learned clauses in its parent.
    pub fn fork(&self) -> Self {
        self.clone()
    }

    /// Global declaration checks retain admitted theory identities but may not
    /// rely on a particular caller's local premises (even a false premise).
    pub fn theory_context(&self) -> Self {
        self.theory.clone().into_context()
    }

    pub fn resolve_struct_field_type(&self, ty: &Term, field: &str) -> Option<Term> {
        has_field::resolve_field_type(&self.theory, ty, field)
    }

    pub fn has_field_known(&self, ty: &Term, field: &str) -> Option<bool> {
        has_field::has_field_known(&self.theory, ty, field)
    }

    pub fn prove(&self, goal: Formula, mut budget: Budget) -> Outcome {
        self.prove_metered(goal, &mut budget)
    }

    /// Check the proposition language and lexical scope without proving the
    /// goal or adding it as an assumption. Deferred requirements need this
    /// check even when no instance exists yet.
    pub fn validate_formula(
        &self,
        goal: &Formula,
        budget: &mut Budget,
    ) -> Result<(), ValidationError> {
        let limit = budget.max_depth.min(128);
        if !within_limits(goal, limit, &mut budget.steps) {
            return Err(ValidationError::BudgetExhausted);
        }
        let mut work = vec![goal];
        while let Some(formula) = work.pop() {
            validate_atom_inputs(formula, &self.scope, &self.theory)
                .map_err(ValidationError::IllFormed)?;
            match formula {
                Formula::Not(inner) => work.push(inner),
                Formula::And(parts) | Formula::Or(parts) => work.extend(parts),
                _ => {}
            }
        }
        Ok(())
    }

    /// Consume the supplied work allowance on every outcome, including failure.
    /// The remaining allowance can be shared with subsequent compiler work.
    pub fn prove_metered(&self, goal: Formula, budget: &mut Budget) -> Outcome {
        if !self.check_input_budget(Input::Formula(&goal), budget) {
            return Outcome::Unknown {
                reason: UnknownReason::BudgetExhausted,
                residual: goal,
            };
        }
        self.prove_checked_input(goal, budget)
    }

    /// Check the borrowed predicate before constructing an owned formula. If
    /// preflight fails there is no owned residual to return or cache.
    pub fn prove_predicate_metered(
        &self,
        goal: &nir::program::TypePredicate,
        budget: &mut Budget,
    ) -> Result<Outcome, InputBudgetExhausted> {
        if !self.check_input_budget(Input::Predicate(goal), budget) {
            return Err(InputBudgetExhausted);
        }
        Ok(self.prove_checked_input(Formula::from_predicate(goal), budget))
    }

    fn check_input_budget(&self, goal: Input<'_>, budget: &mut Budget) -> bool {
        let limit = budget.max_depth.min(256);
        if self.assumptions.is_empty() {
            return within_input_limits(goal, limit, &mut budget.steps);
        }
        if self.assumptions_budget.valid
            && self.assumptions_budget.max_depth < limit
            && budget.steps >= self.assumptions_budget.cost
        {
            budget.steps -= self.assumptions_budget.cost;
            return within_input_limits(goal, limit, &mut budget.steps);
        }
        self.assumptions
            .iter()
            .all(|formula| within_limits(formula, limit, &mut budget.steps))
            && within_input_limits(goal, limit, &mut budget.steps)
    }

    fn prove_checked_input(&self, goal: Formula, budget: &mut Budget) -> Outcome {
        let max_depth = budget.max_depth.min(256);
        let mut atoms = Vec::new();
        let mut terms = Terms::default();
        let mut formulas = Vec::with_capacity(self.assumptions.len() + 1);
        formulas.extend(self.assumptions.iter().cloned());
        formulas.push(goal.clone().negate());
        let raw_residual = Formula::And(formulas);
        let residual = if self.theory.predicate_rules.is_empty() {
            raw_residual
        } else {
            match predicate_call::unfold_formula(
                &raw_residual,
                &self.theory,
                &self.scope,
                &mut budget.steps,
            ) {
                Ok(expanded) => expanded,
                Err(reason) => {
                    return Outcome::Unknown {
                        reason,
                        residual: goal,
                    };
                }
            }
        };
        if let Err(message) = collect_in_theory(
            &residual,
            &mut atoms,
            &mut terms,
            0,
            max_depth,
            &self.scope,
            &self.theory,
        ) {
            return if message == "depth budget" {
                Outcome::Unknown {
                    reason: UnknownReason::BudgetExhausted,
                    residual: goal,
                }
            } else {
                Outcome::IllFormed(message)
            };
        }
        let mut search = Search {
            boolean: None,
            theory_state: None,
            learned: learning::Clauses::default(),
            context: self,
            formula: &residual,
            atoms: &atoms,
            terms: &terms,
            steps: budget.steps,
            max_depth,
        };
        let mut assignment = vec![None; atoms.len()];
        let outcome = match search.solve(&mut assignment, 0) {
            SearchResult::Unsat(conflict) => Outcome::Entailed(Proof {
                scope: Arc::clone(&self.scope),
                assumptions: Arc::clone(&self.assumptions),
                goal,
                constructors: self.theory.constructors.clone(),
                tree: conflict.tree,
            }),
            SearchResult::Model(model) => Outcome::NotEntailed(Witness {
                applications: model.applications,
                scope: Arc::clone(&self.scope),
                constructors: self.theory.constructors.clone(),
                types: model.types,
                bound_types: model.bound_types,
                runtimes: model.runtimes,
                bound_runtimes: model.bound_runtimes,
                integers: model.integers,
                synthetic_nominals: model.synthetic_nominals,
                assumptions: Arc::clone(&self.assumptions),
                goal,
            }),
            SearchResult::Unknown(reason) => Outcome::Unknown {
                reason,
                residual: goal,
            },
        };
        budget.steps = search.steps;
        outcome
    }
}

/// Input exceeded the work or nesting allowance before an owned goal existed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputBudgetExhausted;

// Bound input traversal before recursive validation, interning and proof search.
enum Input<'a> {
    Formula(&'a Formula),
    Predicate(&'a nir::program::TypePredicate),
    Term(&'a Term),
}

pub fn within_limits(formula: &Formula, limit: usize, fuel: &mut usize) -> bool {
    within_input_limits(Input::Formula(formula), limit, fuel)
}

fn measure_formula_budget(formula: &Formula, limit: usize) -> Option<(usize, usize)> {
    const MAX_PRECOMPUTE_FUEL: usize = 65_536;
    let mut fuel = MAX_PRECOMPUTE_FUEL;
    let mut max_depth = 0usize;
    visit_input_terms_inner(
        Input::Formula(formula),
        limit,
        &mut fuel,
        Some(&mut max_depth),
        |_| Ok(()),
    )
    .ok()?;
    Some((MAX_PRECOMPUTE_FUEL - fuel, max_depth))
}

fn within_input_limits(input: Input<'_>, limit: usize, fuel: &mut usize) -> bool {
    visit_input_terms_inner(input, limit, fuel, None, |_| Ok(())).is_ok()
}

fn visit_input_terms(
    input: Input<'_>,
    limit: usize,
    fuel: &mut usize,
    visit: impl FnMut(&Term) -> Result<(), ProofError>,
) -> Result<(), ProofError> {
    visit_input_terms_inner(input, limit, fuel, None, visit)
}

fn visit_input_terms_inner(
    input: Input<'_>,
    limit: usize,
    fuel: &mut usize,
    mut max_depth_out: Option<&mut usize>,
    mut visit: impl FnMut(&Term) -> Result<(), ProofError>,
) -> Result<(), ProofError> {
    use nir::program::TypePredicate as P;
    let mut pending = vec![(input, 0usize)];
    while let Some((input, depth)) = pending.pop() {
        if depth >= limit || *fuel == 0 {
            return Err(ProofError::BudgetExhausted);
        }
        if let Some(max_d) = max_depth_out.as_deref_mut()
            && depth > *max_d
        {
            *max_d = depth;
        }
        *fuel -= 1;
        // Pending roots already require at least one step each. Check width
        // before pushing children so a tiny budget cannot allocate a huge work
        // list merely to discover exhaustion on the next iteration.
        let room = fuel.saturating_sub(pending.len());
        match input {
            Input::Formula(Formula::Equal(Equality(a, b))) | Input::Predicate(P::Equal(a, b)) => {
                pending.push((Input::Term(a), depth + 1));
                pending.push((Input::Term(b), depth + 1));
            }
            Input::Formula(Formula::Kind(query)) => {
                pending.push((Input::Term(&query.ty), depth + 1))
            }
            Input::Formula(Formula::NotSized(query)) => {
                pending.push((Input::Term(&query.ty), depth + 1))
            }
            Input::Formula(Formula::InUniverse(query)) => {
                pending.push((Input::Term(&query.ty), depth + 1))
            }
            Input::Formula(Formula::Qualified(query)) => {
                pending.push((Input::Term(&query.ty), depth + 1))
            }
            Input::Formula(Formula::HasSlot(query)) => {
                pending.push((Input::Term(&query.ty), depth + 1))
            }
            Input::Formula(Formula::HasHeadShape(query)) => {
                pending.push((Input::Term(&query.ty), depth + 1))
            }
            Input::Formula(Formula::HasField(query)) => {
                pending.push((Input::Term(&query.ty), depth + 1));
                pending.push((Input::Term(&query.field), depth + 1));
            }
            Input::Formula(Formula::Matches(query)) => {
                let mut terms = Vec::new();
                query.collect_terms(&mut terms);
                if terms.len() > room {
                    return Err(ProofError::BudgetExhausted);
                }
                pending.extend(terms.into_iter().map(|t| (Input::Term(t), depth + 1)));
            }
            Input::Formula(Formula::Compatible(query)) => {
                pending.push((Input::Term(&query.left), depth + 1));
                pending.push((Input::Term(&query.right), depth + 1));
            }
            Input::Formula(Formula::Subtype(query)) => {
                pending.push((Input::Term(&query.sub), depth + 1));
                pending.push((Input::Term(&query.sup), depth + 1));
            }
            Input::Formula(Formula::BvUnsignedLe(query)) => {
                pending.push((Input::Term(&query.left), depth + 1));
                pending.push((Input::Term(&query.right), depth + 1));
            }
            Input::Formula(Formula::BvSignedLe(query)) => {
                pending.push((Input::Term(&query.left), depth + 1));
                pending.push((Input::Term(&query.right), depth + 1));
            }
            Input::Formula(Formula::PredicateCall(query)) => {
                if query.arguments.len() > room {
                    return Err(ProofError::BudgetExhausted);
                }
                pending.extend(
                    query
                        .arguments
                        .iter()
                        .map(|arg| (Input::Term(arg), depth + 1)),
                );
            }
            Input::Formula(Formula::RowContains(query)) => {
                pending.push((Input::Term(&query.row), depth + 1));
                match &query.label {
                    RowLabel::Error(ty) => pending.push((Input::Term(ty), depth + 1)),
                    RowLabel::Effect(op) => {
                        if op.arguments.len() > room {
                            return Err(ProofError::BudgetExhausted);
                        }
                        pending
                            .extend(op.arguments.iter().map(|arg| (Input::Term(arg), depth + 1)));
                    }
                }
            }
            Input::Formula(Formula::RowSubset(query)) => {
                pending.push((Input::Term(&query.left), depth + 1));
                pending.push((Input::Term(&query.right), depth + 1));
            }
            Input::Formula(Formula::RowDisjoint(query)) => {
                pending.push((Input::Term(&query.left), depth + 1));
                pending.push((Input::Term(&query.right), depth + 1));
            }
            Input::Predicate(
                P::Kind(ty, _)
                | P::NotSized(ty)
                | P::InUniverse(ty, _)
                | P::Qualified(ty, _)
                | P::HasSlot { subject: ty, .. },
            ) => pending.push((Input::Term(ty), depth + 1)),
            Input::Predicate(P::HasField { subject, field }) => {
                pending.push((Input::Term(subject), depth + 1));
                pending.push((Input::Term(field), depth + 1));
            }
            Input::Predicate(P::Matches {
                subject, pattern, ..
            }) => {
                let mut terms = vec![subject];
                matches::collect_pattern_terms(pattern, &mut terms);
                if terms.len() > room {
                    return Err(ProofError::BudgetExhausted);
                }
                pending.extend(terms.into_iter().map(|t| (Input::Term(t), depth + 1)));
            }
            Input::Predicate(
                P::Compatible { left, right, .. }
                | P::BvUnsignedLe { left, right, .. }
                | P::BvSignedLe { left, right, .. }
                | P::RowSubset { left, right, .. }
                | P::RowDisjoint { left, right, .. },
            ) => {
                pending.push((Input::Term(left), depth + 1));
                pending.push((Input::Term(right), depth + 1));
            }
            Input::Predicate(P::HasHeadShape { subject, .. }) => {
                pending.push((Input::Term(subject), depth + 1));
            }
            Input::Predicate(P::IntCongruent { .. }) => {}
            Input::Predicate(P::RowContains { row, label, .. }) => {
                pending.push((Input::Term(row), depth + 1));
                match label {
                    RowLabel::Error(ty) => pending.push((Input::Term(ty), depth + 1)),
                    RowLabel::Effect(op) => {
                        if op.arguments.len() > room {
                            return Err(ProofError::BudgetExhausted);
                        }
                        pending.extend(op.arguments.iter().map(|t| (Input::Term(t), depth + 1)));
                    }
                }
            }
            Input::Predicate(P::Subtype { sub, sup }) => {
                pending.push((Input::Term(sub), depth + 1));
                pending.push((Input::Term(sup), depth + 1));
            }
            Input::Predicate(P::PredicateCall { arguments, .. }) => {
                if arguments.len() > room {
                    return Err(ProofError::BudgetExhausted);
                }
                pending.extend(arguments.iter().map(|arg| (Input::Term(arg), depth + 1)));
            }
            Input::Formula(Formula::Trait(query)) => {
                if query.arguments.len().saturating_add(1) > room {
                    return Err(ProofError::BudgetExhausted);
                }
                pending.extend(query.inputs().map(|term| (Input::Term(term), depth + 1)));
            }
            Input::Formula(Formula::Not(inner)) => pending.push((Input::Formula(inner), depth + 1)),
            Input::Formula(Formula::And(items) | Formula::Or(items)) => {
                if items.len() > room {
                    return Err(ProofError::BudgetExhausted);
                }
                for item in items {
                    pending.push((Input::Formula(item), depth + 1));
                }
            }
            Input::Predicate(P::Trait(requirement)) => {
                if requirement.interface_arguments.len().saturating_add(1) > room {
                    return Err(ProofError::BudgetExhausted);
                }
                pending.push((Input::Term(&requirement.subject), depth + 1));
                pending.extend(
                    requirement
                        .interface_arguments
                        .iter()
                        .map(|arg| (Input::Term(arg), depth + 1)),
                );
            }
            Input::Predicate(P::Not(inner)) => pending.push((Input::Predicate(inner), depth + 1)),
            Input::Predicate(P::And(items) | P::Or(items)) => {
                if items.len() > room {
                    return Err(ProofError::BudgetExhausted);
                }
                pending.extend(items.iter().map(|item| (Input::Predicate(item), depth + 1)));
            }
            Input::Term(term) => {
                if nir::copy_budget::charge_term_payload(term, fuel).is_err() {
                    return Err(ProofError::BudgetExhausted);
                }
                visit(term)?;
                if term
                    .visit_children(|child| {
                        if pending.len() >= *fuel {
                            return Err(());
                        }
                        pending.push((Input::Term(child), depth + 1));
                        Ok(())
                    })
                    .is_err()
                {
                    return Err(ProofError::BudgetExhausted);
                }
            }
            Input::Predicate(P::Bool(_) | P::IntLe(..))
            | Input::Formula(
                Formula::True | Formula::False | Formula::IntLe(_) | Formula::IntCongruent(_),
            ) => {}
        }
    }
    Ok(())
}

#[derive(Default)]
struct Terms {
    nodes: Vec<Term>,
    ids: HashMap<Term, usize>,
    children: Vec<Vec<usize>>,
    parents: Vec<Vec<usize>>,
    error_results: Vec<usize>,
    computations: Vec<usize>,
    field_types: Vec<usize>,
    tuple_appends: Vec<usize>,
    normal_forms: Vec<usize>,
}

impl Terms {
    fn insert(&mut self, term: &Term) -> usize {
        if let Some(id) = self.ids.get(term) {
            return *id;
        }
        // Empty closure qualification is an alias for the callable itself.
        // Keep the original lookup key, but give it the same theory node.
        if let Term::Closure {
            environment,
            signature,
        } = term
            && environment.is_empty()
        {
            let id = self.insert(signature);
            self.ids.insert(term.clone(), id);
            return id;
        }
        let children: Vec<usize> = subterms(term)
            .into_iter()
            .map(|child| self.insert(child))
            .collect();
        let id = self.nodes.len();
        match term {
            Term::ErrorResult { .. } => self.error_results.push(id),
            Term::Computation { .. } => self.computations.push(id),
            Term::FieldType { .. } => self.field_types.push(id),
            Term::TupleAppend { .. } => self.tuple_appends.push(id),
            Term::NormalForm {
                sort: Sort::Type, ..
            } => self.normal_forms.push(id),
            _ => {}
        }
        self.nodes.push(term.clone());
        self.parents.push(Vec::new());
        for &child in &children {
            self.parents[child].push(id);
        }
        self.children.push(children);
        self.ids.insert(term.clone(), id);
        id
    }
}

fn subterms(term: &Term) -> Vec<&Term> {
    match term {
        Term::MethodValue(method) => method.terms().collect(),
        Term::FunctionValue { arguments, .. } => arguments.iter().collect(),
        Term::ClosureValue { ty, captures, .. } => std::iter::once(ty.as_ref())
            .chain(captures.iter())
            .collect(),
        // Rows do not introduce binders: labels and residuals inhabit the
        // surrounding scope. Callable-local binders remain opaque below.
        Term::ErrorResult { errors, result } => errors
            .iter()
            .chain(std::iter::once(result.as_ref()))
            .collect(),
        Term::DeferredErrorResult { errors, result } => {
            vec![errors.as_ref(), result.as_ref()]
        }
        Term::FieldType { subject, field } => {
            vec![subject.as_ref(), field.as_ref()]
        }
        Term::VariantFieldType {
            subject,
            variant,
            field,
        } => {
            vec![subject.as_ref(), variant.as_ref(), field.as_ref()]
        }
        Term::TupleAppend { tuple, element } => {
            vec![tuple.as_ref(), element.as_ref()]
        }
        Term::Computation { effects, result } => effects
            .iter()
            .flat_map(|operation| operation.arguments.iter())
            .chain(std::iter::once(result.as_ref()))
            .collect(),
        Term::AssociatedType {
            arguments, subject, ..
        } => arguments
            .iter()
            .chain(std::iter::once(subject.as_ref()))
            .collect(),
        Term::AssociatedValue(proj) => proj
            .arguments
            .iter()
            .chain(std::iter::once(&proj.subject))
            .collect(),
        Term::CodeExpr(code) => code
            .context
            .iter()
            .map(|(_, ty)| ty)
            .chain(std::iter::once(&code.result))
            .collect(),
        Term::CodePattern(code) => std::iter::once(&code.subject)
            .chain(code.context.iter().map(|(_, ty)| ty))
            .collect(),
        Term::AssociatedTypeCall(call) => call
            .arguments
            .iter()
            .chain(call.call_arguments.iter())
            .chain(std::iter::once(&call.subject))
            .collect(),
        Term::ComptimeCall(call) => call
            .type_arguments
            .iter()
            .chain(call.arguments.iter())
            .chain(std::iter::once(&call.ty))
            .collect(),
        Term::OptionalValue { ty, value } => std::iter::once(ty.as_ref())
            .chain(value.as_deref())
            .collect(),
        Term::ErrorValue { ty, label, value } => std::iter::once(ty.as_ref())
            .chain(label.as_deref())
            .chain(std::iter::once(value.as_ref()))
            .collect(),
        Term::ListConcat { ty, parts: fields } | Term::NominalValue { ty, fields, .. } => {
            std::iter::once(ty.as_ref()).chain(fields.iter()).collect()
        }
        Term::Record(fields) | Term::RecordValue(fields) => {
            fields.iter().map(|(_, ty)| ty).collect()
        }
        Term::Tuple(items)
        | Term::ClosureContextValue(items)
        | Term::TupleValue(items)
        | Term::Nominal {
            arguments: items, ..
        }
        | Term::TraitObject {
            arguments: items, ..
        }
        | Term::NormalForm {
            arguments: items, ..
        } => items.iter().collect(),
        Term::Optional(inner)
        | Term::Pointer(inner)
        | Term::Lift(inner)
        | Term::ComptimeFunction(inner)
        | Term::NormalFormFunction(inner, _)
        | Term::UnsafeFunction(inner)
        | Term::PureFunction(inner) => {
            vec![inner]
        }
        Term::Function { parameters, result } if !has_bound(term) => parameters
            .iter()
            .map(|p| &p.ty)
            .chain(std::iter::once(result.as_ref()))
            .collect(),
        Term::ContextualClosure { context, signature } if !has_bound(term) => {
            vec![context, signature]
        }
        // Captured domains use the surrounding scope. The signature remains
        // its own term, so Function still guards its locally bound telescope.
        Term::Closure {
            environment,
            signature,
        } => environment
            .iter()
            .chain(std::iter::once(signature.as_ref()))
            .collect(),
        _ => vec![],
    }
}

fn has_bound(term: &Term) -> bool {
    match term {
        Term::MethodValue(method) => method.terms().any(has_bound),
        Term::FunctionValue { arguments, .. } | Term::ClosureSnapshot { arguments, .. } => {
            arguments.iter().any(has_bound)
        }
        Term::ClosureValue { ty, captures, .. } => has_bound(ty) || captures.iter().any(has_bound),
        Term::ErrorResult { errors, result } => errors.iter().any(has_bound) || has_bound(result),
        Term::DeferredErrorResult { errors, result } => has_bound(errors) || has_bound(result),
        Term::FieldType { subject, field } => has_bound(subject) || has_bound(field),
        Term::VariantFieldType {
            subject,
            variant,
            field,
        } => has_bound(subject) || has_bound(variant) || has_bound(field),
        Term::TupleAppend { tuple, element } => has_bound(tuple) || has_bound(element),
        Term::Computation { effects, result } => {
            has_bound(result)
                || effects
                    .iter()
                    .any(|operation| operation.arguments.iter().any(has_bound))
        }
        Term::AssociatedType {
            arguments, subject, ..
        } => arguments.iter().any(has_bound) || has_bound(subject),
        Term::AssociatedValue(proj) => {
            proj.arguments.iter().any(has_bound) || has_bound(&proj.subject)
        }
        Term::CodeExpr(code) => {
            code.context.iter().any(|(_, ty)| has_bound(ty)) || has_bound(&code.result)
        }
        Term::CodePattern(code) => {
            has_bound(&code.subject) || code.context.iter().any(|(_, ty)| has_bound(ty))
        }
        Term::AssociatedTypeCall(call) => {
            call.arguments.iter().any(has_bound)
                || call.call_arguments.iter().any(has_bound)
                || has_bound(&call.subject)
        }
        Term::ComptimeCall(call) => {
            call.type_arguments.iter().any(has_bound)
                || call.arguments.iter().any(has_bound)
                || has_bound(&call.ty)
        }
        Term::OptionalValue { ty, value } => {
            has_bound(ty) || value.as_ref().is_some_and(|value| has_bound(value))
        }
        Term::ErrorValue { ty, label, value } => {
            has_bound(ty)
                || label.as_ref().is_some_and(|label| has_bound(label))
                || has_bound(value)
        }
        Term::ListConcat { ty, parts: fields } | Term::NominalValue { ty, fields, .. } => {
            has_bound(ty) || fields.iter().any(has_bound)
        }
        Term::Record(fields) | Term::RecordValue(fields) => {
            fields.iter().any(|(_, ty)| has_bound(ty))
        }
        Term::Bound { .. } | Term::Hole { .. } => true,
        Term::Function { parameters, result } => {
            parameters.iter().any(|p| has_bound(&p.ty)) || has_bound(result)
        }
        Term::ContextualClosure { context, signature } => {
            has_bound(context) || has_bound(signature)
        }
        Term::Closure {
            environment,
            signature,
        } => environment.iter().any(has_bound) || has_bound(signature),
        Term::Tuple(items)
        | Term::ClosureContextValue(items)
        | Term::TupleValue(items)
        | Term::Nominal {
            arguments: items, ..
        }
        | Term::TraitObject {
            arguments: items, ..
        }
        | Term::NormalForm {
            arguments: items, ..
        } => items.iter().any(has_bound),
        Term::Optional(inner)
        | Term::Pointer(inner)
        | Term::Lift(inner)
        | Term::ComptimeFunction(inner)
        | Term::NormalFormFunction(inner, _)
        | Term::UnsafeFunction(inner)
        | Term::PureFunction(inner) => has_bound(inner),
        _ => false,
    }
}

fn is_scoped_effect_row_term(term: &Term) -> bool {
    matches!(term, Term::EffectRowType)
        || matches!(term, Term::Computation { effects, .. } if !effects.is_empty())
}

fn is_error_row_term(term: &Term) -> bool {
    matches!(term, Term::ErrorRowType | Term::DeferredErrorResult { .. })
        || matches!(term, Term::ErrorResult { errors, .. } if !errors.is_empty())
}

// Shared admission rules for validation-only checks and proof collection.
fn validate_atom_inputs(
    formula: &Formula,
    scope: &[Vec<Sort>],
    theory: &DeclarationTheory,
) -> Result<(), String> {
    match formula {
        Formula::Equal(atom) => {
            for term in [&atom.0, &atom.1] {
                if term.sort() != Sort::Type {
                    return Err("type equality requires two Type terms".into());
                }
                term.check_scope(scope)
                    .map_err(|e| format!("invalid type term: {e:?}"))?;
            }
        }
        Formula::Kind(query) => {
            if query.ty.sort() != Sort::Type {
                return Err("type classification requires a Type term".into());
            }
            query
                .ty
                .check_scope(scope)
                .map_err(|e| format!("invalid classified type: {e:?}"))?;
        }
        Formula::NotSized(query) => {
            if query.ty.sort() != Sort::Type {
                return Err("Type.predicates.is_not_sized requires a Type term".into());
            }
            query
                .ty
                .check_scope(scope)
                .map_err(|e| format!("invalid is_not_sized type: {e:?}"))?;
            if let not_sized::NotSizedStatus::InvalidRepresentation(message) =
                not_sized::evaluate_in(&query.ty, theory)
            {
                return Err(message.into());
            }
        }
        Formula::Trait(query) => {
            query.validate_inputs(scope)?;
        }
        Formula::HasHeadShape(query) => {
            if query.ty.sort() != Sort::Type {
                return Err("HasHeadShape requires a Type term".into());
            }
            query
                .ty
                .check_scope(scope)
                .map_err(|e| format!("invalid HasHeadShape type: {e:?}"))?;
        }
        Formula::InUniverse(query) => {
            query.validate(scope)?;
        }
        Formula::Qualified(query) => {
            query.validate(scope)?;
        }
        Formula::HasSlot(query) => {
            query.validate(scope)?;
        }
        Formula::Matches(query) => {
            query.validate(scope)?;
        }
        Formula::Compatible(query) => {
            query.validate(scope)?;
        }
        Formula::Subtype(query) => {
            query.validate(scope)?;
        }
        Formula::BvUnsignedLe(query) => {
            query.validate(scope)?;
        }
        Formula::BvSignedLe(query) => {
            query.validate(scope)?;
        }
        Formula::PredicateCall(query) => {
            query.validate(scope, theory)?;
        }
        Formula::HasField(query) => {
            if query.ty.sort() != Sort::Type {
                return Err("HasField requires a Type subject".into());
            }
            if query.field.sort() != Sort::ComptimeValue {
                return Err("HasField requires a Symbol field name".into());
            }
            query
                .ty
                .check_scope(scope)
                .map_err(|e| format!("invalid HasField subject: {e:?}"))?;
            query
                .field
                .check_scope(scope)
                .map_err(|e| format!("invalid HasField field: {e:?}"))?;
        }
        Formula::IntCongruent(query) => {
            query.validate()?;
        }
        Formula::RowContains(query) => {
            if query.row.sort() != Sort::Type {
                return Err("RowContains requires a Type row term".into());
            }
            query
                .row
                .check_scope(scope)
                .map_err(|e| format!("invalid RowContains row type: {e:?}"))?;
            match (query.kind, &query.label) {
                (RowKind::Error, RowLabel::Error(ty)) => {
                    if is_scoped_effect_row_term(&query.row) {
                        return Err("error RowContains cannot inspect a scoped effect row".into());
                    }
                    if ty.sort() != Sort::Type {
                        return Err("error RowContains requires a Type error label".into());
                    }
                    ty.check_scope(scope)
                        .map_err(|e| format!("invalid RowContains error label: {e:?}"))?;
                }
                (RowKind::Effect, RowLabel::Effect(op)) => {
                    if is_error_row_term(&query.row) {
                        return Err(
                            "effect RowContains cannot inspect an unordered error row".into()
                        );
                    }
                    for arg in &op.arguments {
                        arg.check_scope(scope).map_err(|e| {
                            format!("invalid RowContains operation argument: {e:?}")
                        })?;
                    }
                }
                _ => {
                    return Err("RowContains row kind does not match label kind".into());
                }
            }
        }
        Formula::RowSubset(query) => {
            for term in [&query.left, &query.right] {
                if term.sort() != Sort::Type {
                    return Err("RowSubset requires Type row terms".into());
                }
                match query.kind {
                    RowKind::Error if is_scoped_effect_row_term(term) => {
                        return Err(
                            "RowSubset applies only to unordered error rows, not scoped effect rows"
                                .into(),
                        );
                    }
                    RowKind::Effect if is_error_row_term(term) => {
                        return Err(
                            "effect RowSubset applies only to effect rows, not error rows".into(),
                        );
                    }
                    _ => {}
                }
                term.check_scope(scope)
                    .map_err(|e| format!("invalid RowSubset row type: {e:?}"))?;
            }
        }
        Formula::RowDisjoint(query) => {
            for term in [&query.left, &query.right] {
                if term.sort() != Sort::Type {
                    return Err("RowDisjoint requires Type row terms".into());
                }
                match query.kind {
                    RowKind::Error if is_scoped_effect_row_term(term) => {
                        return Err(
                            "RowDisjoint applies only to unordered error rows, not scoped effect rows"
                                .into(),
                        );
                    }
                    RowKind::Effect if is_error_row_term(term) => {
                        return Err(
                            "effect RowDisjoint applies only to effect rows, not error rows".into(),
                        );
                    }
                    _ => {}
                }
                term.check_scope(scope)
                    .map_err(|e| format!("invalid RowDisjoint row type: {e:?}"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
fn collect(
    formula: &Formula,
    atoms: &mut Vec<Atom>,
    terms: &mut Terms,
    depth: usize,
    limit: usize,
    scope: &[Vec<Sort>],
) -> Result<(), String> {
    collect_in_theory(
        formula,
        atoms,
        terms,
        depth,
        limit,
        scope,
        &DeclarationTheory::default(),
    )
}

fn collect_in_theory(
    formula: &Formula,
    atoms: &mut Vec<Atom>,
    terms: &mut Terms,
    depth: usize,
    limit: usize,
    scope: &[Vec<Sort>],
    theory: &DeclarationTheory,
) -> Result<(), String> {
    if depth >= limit {
        return Err("depth budget".into());
    }
    validate_atom_inputs(formula, scope, theory)?;
    match formula {
        Formula::Equal(atom) => {
            for term in [&atom.0, &atom.1] {
                terms.insert(term);
            }
            let atom = Atom::TypeEqual(atom.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::Kind(query) => {
            terms.insert(&query.ty);
            let atom = Atom::Kind(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::NotSized(query) => {
            terms.insert(&query.ty);
            let atom = Atom::NotSized(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::Trait(query) => {
            for term in query.inputs() {
                terms.insert(term);
            }
            let atom = Atom::Trait(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::IntLe(atom) => {
            let atom = Atom::IntLe(atom.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::IntCongruent(atom) => {
            let atom = Atom::IntCongruent(atom.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::HasHeadShape(query) => {
            terms.insert(&query.ty);
            let atom = Atom::HasHeadShape(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::InUniverse(query) => {
            terms.insert(&query.ty);
            let atom = Atom::InUniverse(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::Qualified(query) => {
            terms.insert(&query.ty);
            let atom = Atom::Qualified(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::HasSlot(query) => {
            terms.insert(&query.ty);
            let atom = Atom::HasSlot(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::Matches(query) => {
            let mut mentioned = Vec::new();
            query.collect_terms(&mut mentioned);
            for term in mentioned {
                terms.insert(term);
            }
            let atom = Atom::Matches(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::Compatible(query) => {
            terms.insert(&query.left);
            terms.insert(&query.right);
            let atom = Atom::Compatible(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::Subtype(query) => {
            terms.insert(&query.sub);
            terms.insert(&query.sup);
            let atom = Atom::Subtype(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::BvUnsignedLe(query) => {
            terms.insert(&query.left);
            terms.insert(&query.right);
            let atom = Atom::BvUnsignedLe(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::BvSignedLe(query) => {
            terms.insert(&query.left);
            terms.insert(&query.right);
            let atom = Atom::BvSignedLe(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::PredicateCall(query) => {
            for arg in &query.arguments {
                terms.insert(arg);
            }
            let atom = Atom::PredicateCall(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::HasField(query) => {
            terms.insert(&query.ty);
            terms.insert(&query.field);
            let atom = Atom::HasField(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::RowContains(query) => {
            terms.insert(&query.row);
            match &query.label {
                RowLabel::Error(ty) => {
                    terms.insert(ty);
                }
                RowLabel::Effect(op) => {
                    for arg in &op.arguments {
                        terms.insert(arg);
                    }
                }
            }
            let atom = Atom::RowContains(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::RowSubset(query) => {
            terms.insert(&query.left);
            terms.insert(&query.right);
            let atom = Atom::RowSubset(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::RowDisjoint(query) => {
            terms.insert(&query.left);
            terms.insert(&query.right);
            let atom = Atom::RowDisjoint(query.clone());
            if !atoms.contains(&atom) {
                atoms.push(atom);
            }
        }
        Formula::Not(inner) => {
            collect_in_theory(inner, atoms, terms, depth + 1, limit, scope, theory)?
        }
        Formula::And(items) | Formula::Or(items) => {
            for item in items {
                collect_in_theory(item, atoms, terms, depth + 1, limit, scope, theory)?;
            }
        }
        _ => {}
    }
    if depth == 0 {
        // Pre-populate concrete resolved field types when FieldType projections
        // coexist with records/structs and symbols in the term pool.
        let snapshot: Vec<Term> = terms.nodes.clone();
        let mut to_insert = Vec::new();
        for node in &snapshot {
            if let Term::FieldType { subject, field } = node
                && let Term::Symbol(name) = field.as_ref()
                && let Some(resolved) =
                    has_field::resolve_field_type(theory, subject, name.as_ref())
            {
                to_insert.push(resolved);
            } else if let Term::FieldType { .. } = node {
                for cand in &snapshot {
                    if matches!(cand, Term::Record(_) | Term::Nominal { .. }) {
                        for sym in &snapshot {
                            if let Term::Symbol(name) = sym
                                && let Some(resolved) =
                                    has_field::resolve_field_type(theory, cand, name.as_ref())
                            {
                                to_insert.push(resolved);
                            }
                        }
                    }
                }
            } else if let Term::TupleAppend { tuple, element } = node {
                let mut cur_tuple = tuple.as_ref().clone();
                let mut elements = vec![element.as_ref().clone()];
                let mut steps = 0usize;
                while let Term::TupleAppend {
                    tuple: inner,
                    element: inner_elem,
                } = &cur_tuple
                    && steps < 64
                {
                    steps += 1;
                    elements.push(inner_elem.as_ref().clone());
                    cur_tuple = inner.as_ref().clone();
                }
                elements.reverse();
                match cur_tuple {
                    Term::Primitive(Primitive::Void) | Term::Unit => {
                        to_insert.push(Term::Tuple(elements));
                    }
                    Term::Tuple(mut items) => {
                        items.extend(elements);
                        to_insert.push(Term::Tuple(items));
                    }
                    _ => {}
                }
            }
        }
        for term in to_insert {
            terms.insert(&term);
        }
    }
    Ok(())
}

fn evaluate(formula: &Formula, atom_value: &impl Fn(&Atom) -> Option<bool>) -> Option<bool> {
    match formula {
        Formula::True => Some(true),
        Formula::False => Some(false),
        Formula::Equal(atom) => atom_value(&Atom::TypeEqual(atom.clone())),
        Formula::Kind(query) => atom_value(&Atom::Kind(query.clone())),
        Formula::NotSized(query) => atom_value(&Atom::NotSized(query.clone())),
        Formula::InUniverse(query) => atom_value(&Atom::InUniverse(query.clone())),
        Formula::Qualified(query) => atom_value(&Atom::Qualified(query.clone())),
        Formula::HasSlot(query) => atom_value(&Atom::HasSlot(query.clone())),
        Formula::HasHeadShape(query) => atom_value(&Atom::HasHeadShape(query.clone())),
        Formula::HasField(query) => atom_value(&Atom::HasField(query.clone())),
        Formula::Matches(query) => atom_value(&Atom::Matches(query.clone())),
        Formula::Compatible(query) => atom_value(&Atom::Compatible(query.clone())),
        Formula::Subtype(query) => atom_value(&Atom::Subtype(query.clone())),
        Formula::BvUnsignedLe(query) => atom_value(&Atom::BvUnsignedLe(query.clone())),
        Formula::BvSignedLe(query) => atom_value(&Atom::BvSignedLe(query.clone())),
        Formula::RowContains(query) => atom_value(&Atom::RowContains(query.clone())),
        Formula::RowSubset(query) => atom_value(&Atom::RowSubset(query.clone())),
        Formula::RowDisjoint(query) => atom_value(&Atom::RowDisjoint(query.clone())),
        Formula::Trait(query) => atom_value(&Atom::Trait(query.clone())),
        Formula::PredicateCall(query) => atom_value(&Atom::PredicateCall(query.clone())),
        Formula::IntLe(atom) => atom_value(&Atom::IntLe(atom.clone())),
        Formula::IntCongruent(atom) => atom_value(&Atom::IntCongruent(atom.clone())),
        Formula::Not(inner) => evaluate(inner, atom_value).map(|b| !b),
        Formula::And(items) => {
            let mut all = true;
            for item in items {
                match evaluate(item, atom_value) {
                    Some(false) => return Some(false),
                    None => all = false,
                    _ => {}
                }
            }
            all.then_some(true)
        }
        Formula::Or(items) => {
            let mut all = true;
            for item in items {
                match evaluate(item, atom_value) {
                    Some(true) => return Some(true),
                    None => all = false,
                    _ => {}
                }
            }
            all.then_some(false)
        }
    }
}

fn evaluate_metered(
    formula: &Formula,
    atom_value: &impl Fn(&Atom) -> Option<bool>,
    fuel: &mut usize,
) -> Option<Option<bool>> {
    *fuel = fuel.checked_sub(1)?;
    match formula {
        Formula::True => Some(Some(true)),
        Formula::False => Some(Some(false)),
        Formula::Equal(atom) => Some(atom_value(&Atom::TypeEqual(atom.clone()))),
        Formula::Kind(query) => Some(atom_value(&Atom::Kind(query.clone()))),
        Formula::NotSized(query) => Some(atom_value(&Atom::NotSized(query.clone()))),
        Formula::InUniverse(query) => Some(atom_value(&Atom::InUniverse(query.clone()))),
        Formula::Qualified(query) => Some(atom_value(&Atom::Qualified(query.clone()))),
        Formula::HasSlot(query) => Some(atom_value(&Atom::HasSlot(query.clone()))),
        Formula::HasHeadShape(query) => Some(atom_value(&Atom::HasHeadShape(query.clone()))),
        Formula::HasField(query) => Some(atom_value(&Atom::HasField(query.clone()))),
        Formula::Matches(query) => Some(atom_value(&Atom::Matches(query.clone()))),
        Formula::Compatible(query) => Some(atom_value(&Atom::Compatible(query.clone()))),
        Formula::Subtype(query) => Some(atom_value(&Atom::Subtype(query.clone()))),
        Formula::BvUnsignedLe(query) => Some(atom_value(&Atom::BvUnsignedLe(query.clone()))),
        Formula::BvSignedLe(query) => Some(atom_value(&Atom::BvSignedLe(query.clone()))),
        Formula::RowContains(query) => Some(atom_value(&Atom::RowContains(query.clone()))),
        Formula::RowSubset(query) => Some(atom_value(&Atom::RowSubset(query.clone()))),
        Formula::RowDisjoint(query) => Some(atom_value(&Atom::RowDisjoint(query.clone()))),
        Formula::Trait(query) => Some(atom_value(&Atom::Trait(query.clone()))),
        Formula::PredicateCall(query) => Some(atom_value(&Atom::PredicateCall(query.clone()))),
        Formula::IntLe(atom) => Some(atom_value(&Atom::IntLe(atom.clone()))),
        Formula::IntCongruent(atom) => Some(atom_value(&Atom::IntCongruent(atom.clone()))),
        Formula::Not(inner) => Some(evaluate_metered(inner, atom_value, fuel)?.map(|b| !b)),
        Formula::And(items) => {
            let mut all = true;
            for item in items {
                match evaluate_metered(item, atom_value, fuel)? {
                    Some(false) => return Some(Some(false)),
                    None => all = false,
                    _ => {}
                }
            }
            Some(all.then_some(true))
        }
        Formula::Or(items) => {
            let mut all = true;
            for item in items {
                match evaluate_metered(item, atom_value, fuel)? {
                    Some(true) => return Some(Some(true)),
                    None => all = false,
                    _ => {}
                }
            }
            Some(all.then_some(false))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Head {
    Primitive(Primitive),
    Optional,
    Pointer,
    Lift,
    ComptimeFunction,
    NormalFormFunction(Option<usize>),
    UnsafeFunction,
    PureFunction,
    Tuple(usize),
    NormalTuple(DeclarationId, usize),
    BuiltinArray(DeclarationId),
    BuiltinStorage(DeclarationId),
    Function(Vec<Sort>),
    Closure(usize),
    Nominal(DeclarationId, usize),
    TraitObject(DeclarationId, usize),
    ClosureContextType,
    EffectRowType,
    ErrorRowType,
    ReachabilityType,
    AnyType,
}

fn constructor(term: &Term) -> Option<Head> {
    match term {
        Term::Primitive(p) if *p != Primitive::Unit => Some(Head::Primitive(*p)),
        Term::Optional(_) => Some(Head::Optional),
        Term::Pointer(_) => Some(Head::Pointer),
        Term::Lift(_) => Some(Head::Lift),
        Term::ComptimeFunction(_) => Some(Head::ComptimeFunction),
        Term::NormalFormFunction(_, collector) => Some(Head::NormalFormFunction(*collector)),
        Term::UnsafeFunction(_) => Some(Head::UnsafeFunction),
        Term::PureFunction(_) => Some(Head::PureFunction),
        Term::Tuple(items) => Some(Head::Tuple(items.len())),
        Term::Function { parameters, .. } if !has_bound(term) => {
            Some(Head::Function(parameters.iter().map(|p| p.sort).collect()))
        }
        Term::Closure { environment, .. } => Some(Head::Closure(environment.len())),
        Term::Nominal {
            declaration,
            arguments,
        } => Some(Head::Nominal(*declaration, arguments.len())),
        Term::TraitObject {
            interface,
            arguments,
        } => Some(Head::TraitObject(*interface, arguments.len())),
        Term::ClosureContextType => Some(Head::ClosureContextType),
        Term::EffectRowType => Some(Head::EffectRowType),
        Term::ErrorRowType => Some(Head::ErrorRowType),
        Term::ReachabilityType => Some(Head::ReachabilityType),
        Term::AnyType => Some(Head::AnyType),
        _ => None,
    }
}

fn tuple_normal_elements<'a>(
    context: &Context,
    term: &'a Term,
) -> Option<(DeclarationId, &'a Term, &'a [Term])> {
    let Term::NormalForm {
        head,
        sort: Sort::Type,
        arguments,
    } = term
    else {
        return None;
    };
    if !context.is_tuple_head(*head) {
        return None;
    }
    let elements = nir::normal_forms::type_list_fields_with_layouts(arguments, &|id| {
        context.theory.list_inference_heads.contains(&id)
    })?;
    let [Term::NominalValue { ty: domain, .. }] = arguments.as_slice() else {
        return None;
    };
    Some((*head, domain.as_ref(), elements))
}

fn constructor_in_context(context: &Context, term: &Term) -> Option<Head> {
    constructor(term).or_else(|| {
        if let Some((head, _, elements)) = tuple_normal_elements(context, term) {
            Some(Head::NormalTuple(head, elements.len()))
        } else if context.is_array_type(term)
            && let Term::NormalForm { head, .. } = term
        {
            Some(Head::BuiltinArray(*head))
        } else if context.is_storage_type(term)
            && let Term::NormalForm { head, .. } = term
        {
            Some(Head::BuiltinStorage(*head))
        } else {
            None
        }
    })
}

/// Constant-work disjointness for admitted outer type constructors. Reuse the
/// theory's constructor identities, without inspecting inputs or assuming
/// injectivity. Unit aliases, projections, opaque computations and callable
/// binders deliberately stay on the ordinary proof path.
pub fn distinct_outer_type_heads(left: &Term, right: &Term) -> bool {
    let head = |term: &Term| match term {
        Term::Primitive(_)
        | Term::Optional(_)
        | Term::Pointer(_)
        | Term::Lift(_)
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..)
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_)
        | Term::Tuple(_)
        | Term::Nominal { .. }
        | Term::TraitObject { .. }
        | Term::ClosureContextType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType
        | Term::AnyType => constructor(term),
        _ => None,
    };
    matches!((head(left), head(right)), (Some(left), Some(right)) if left != right)
}

#[cfg(test)]
mod outer_type_head_tests {
    use super::*;

    #[test]
    fn cheap_separation_agrees_with_full_constructor_proofs() {
        let boolean = Term::Primitive(Primitive::Bool);
        let character = Term::Primitive(Primitive::Char);
        for (left, right) in [
            (boolean.clone(), character.clone()),
            (
                Term::Pointer(Box::new(boolean.clone())),
                Term::Optional(Box::new(boolean.clone())),
            ),
            (
                Term::Tuple(vec![boolean.clone()]),
                Term::Tuple(vec![boolean.clone(), character]),
            ),
        ] {
            assert!(distinct_outer_type_heads(&left, &right));
            let outcome =
                Context::default().prove(Formula::equal(left, right).negate(), Budget::default());
            assert!(matches!(outcome, Outcome::Entailed(_)), "{outcome}");
        }
    }

    #[test]
    fn shared_heads_and_unit_aliases_still_need_the_full_query() {
        let boolean = Term::Primitive(Primitive::Bool);
        assert!(!distinct_outer_type_heads(
            &Term::Primitive(Primitive::Unit),
            &Term::Tuple(vec![])
        ));
        assert!(!distinct_outer_type_heads(
            &Term::Pointer(Box::new(boolean)),
            &Term::Pointer(Box::new(Term::Primitive(Primitive::Char)))
        ));
    }

    #[test]
    fn distinct_outer_types_respects_unit_alias_error_results_and_opaque_heads() {
        let tuple_head = DeclarationId {
            package: 1,
            local: 1,
        };
        let list_head = DeclarationId {
            package: 1,
            local: 2,
        };
        let opaque_head = DeclarationId {
            package: 2,
            local: 1,
        };
        let other_opaque = DeclarationId {
            package: 2,
            local: 2,
        };
        let mut context = Context::default();
        context.admit_tuple_head(tuple_head);
        context.admit_list_inference_head(list_head);

        let empty_tuple = Term::NormalForm {
            head: tuple_head,
            sort: Sort::Type,
            arguments: vec![Term::TupleValue(vec![])],
        };
        let list_bool = Term::NormalForm {
            head: list_head,
            sort: Sort::Type,
            arguments: vec![Term::Primitive(Primitive::Bool)],
        };
        let opaque = Term::NormalForm {
            head: opaque_head,
            sort: Sort::Type,
            arguments: vec![Term::Primitive(Primitive::Bool)],
        };
        let opaque2 = Term::NormalForm {
            head: other_opaque,
            sort: Sort::Type,
            arguments: vec![Term::Primitive(Primitive::Bool)],
        };
        let empty_error = Term::ErrorResult {
            errors: vec![],
            result: Box::new(Term::Primitive(Primitive::Bool)),
        };
        let non_empty_error = Term::ErrorResult {
            errors: vec![Term::Primitive(Primitive::Char)],
            result: Box::new(list_bool.clone()),
        };

        assert!(!context.distinct_outer_types(&Term::Primitive(Primitive::Unit), &empty_tuple));
        assert!(!context.distinct_outer_types(&empty_error, &Term::Primitive(Primitive::Bool)));
        assert!(context.distinct_outer_types(&Term::Primitive(Primitive::Unit), &list_bool));
        assert!(context.distinct_outer_types(&non_empty_error, &list_bool));

        for other in [
            Term::Primitive(Primitive::Bool),
            Term::Primitive(Primitive::Unit),
            empty_tuple,
            list_bool,
            Term::Record(vec![]),
            non_empty_error,
            opaque2,
        ] {
            assert!(!context.distinct_outer_types(&opaque, &other));
            assert!(!context.distinct_outer_types(&other, &opaque));
        }
    }
}

impl Context {
    /// Forward congruence premises for an admitted pair of heads. Consumers
    /// must prove every returned pair equal; this does not grant injectivity or
    /// unfold opaque heads. Function binders still require scope-aware handling.
    pub fn congruence_arguments<'a>(
        &self,
        left: &'a Term,
        right: &'a Term,
    ) -> Option<Vec<(&'a Term, &'a Term)>> {
        if !same_congruent_head(left, right, self) {
            return None;
        }
        let a = subterms(left);
        let b = subterms(right);
        (a.len() == b.len()).then(|| a.into_iter().zip(b).collect())
    }
}

fn same_congruent_head(a: &Term, b: &Term, context: &Context) -> bool {
    // Forward identity congruence preserves declaration and parameter groups.
    // No callable-body equality, inverse equation or dispatch follows from it.
    if let (
        Term::FunctionValue {
            declaration: a,
            arguments: aa,
        },
        Term::FunctionValue {
            declaration: b,
            arguments: ba,
        },
    ) = (a, b)
    {
        return a == b && aa.len() == ba.len();
    }
    if let (
        Term::ClosureValue {
            body: a_body,
            captures: a_captures,
            ..
        },
        Term::ClosureValue {
            body: b_body,
            captures: b_captures,
            ..
        },
    ) = (a, b)
    {
        return a_body == b_body && a_captures.len() == b_captures.len();
    }
    if let (Term::MethodValue(a), Term::MethodValue(b)) = (a, b) {
        return a.interface.declaration == b.interface.declaration
            && a.member == b.member
            && a.interface.arguments.len() == b.interface.arguments.len()
            && a.method_arguments.len() == b.method_arguments.len();
    }
    if let (Term::OptionalValue { value: a, .. }, Term::OptionalValue { value: b, .. }) = (a, b) {
        return a.is_some() == b.is_some();
    }
    if let (Term::ErrorValue { label: a, .. }, Term::ErrorValue { label: b, .. }) = (a, b) {
        return a.is_some() == b.is_some();
    }
    if let (Term::Computation { effects: left, .. }, Term::Computation { effects: right, .. }) =
        (a, b)
    {
        // Only lift equality through an identical occurrence layout. This does
        // not assert injectivity, disjointness or unproved row commutations.
        return left.len() == right.len()
            && left.iter().zip(right).all(|(a, b)| {
                a.declaration == b.declaration && a.arguments.len() == b.arguments.len()
            });
    }
    if let (
        Term::AssociatedType {
            origin: a,
            arguments: aa,
            ..
        },
        Term::AssociatedType {
            origin: b,
            arguments: ba,
            ..
        },
    ) = (a, b)
    {
        // A projection is a query with fixed origin, not an injective constructor.
        return a == b && aa.len() == ba.len();
    }
    if let (Term::AssociatedValue(a), Term::AssociatedValue(b)) = (a, b) {
        return a.origin == b.origin && a.arguments.len() == b.arguments.len();
    }
    if let (Term::CodeExpr(a), Term::CodeExpr(b)) = (a, b) {
        return a.context.len() == b.context.len()
            && a.context
                .iter()
                .zip(&b.context)
                .all(|((an, _), (bn, _))| an == bn);
    }
    if let (Term::CodePattern(a), Term::CodePattern(b)) = (a, b) {
        return a.context.len() == b.context.len()
            && a.context
                .iter()
                .zip(&b.context)
                .all(|((an, _), (bn, _))| an == bn);
    }
    if let (Term::AssociatedTypeCall(a), Term::AssociatedTypeCall(b)) = (a, b) {
        return a.origin == b.origin
            && a.arguments.len() == b.arguments.len()
            && a.call_arguments.len() == b.call_arguments.len();
    }
    if let (Term::ComptimeCall(a), Term::ComptimeCall(b)) = (a, b) {
        return a.declaration == b.declaration
            && a.type_arguments.len() == b.type_arguments.len()
            && a.arguments.len() == b.arguments.len();
    }
    if let (Term::DeferredErrorResult { .. }, Term::DeferredErrorResult { .. })
    | (Term::FieldType { .. }, Term::FieldType { .. })
    | (Term::VariantFieldType { .. }, Term::VariantFieldType { .. })
    | (Term::TupleAppend { .. }, Term::TupleAppend { .. }) = (a, b)
    {
        return true;
    }
    // Type identity changes inside immutable tuple inputs lift forward through
    // the tuple. This does not admit a standalone value proposition, or make
    // an enclosing opaque normal-form application injective.
    if let (
        Term::NominalValue {
            variant: a,
            fields: af,
            ..
        },
        Term::NominalValue {
            variant: b,
            fields: bf,
            ..
        },
    ) = (a, b)
    {
        return a == b && af.len() == bf.len();
    }
    // Equal field types lift through the same named product layout. This is
    // forward congruence only: no permutation or inverse field equation is
    // introduced, and value records remain distinct from record Types.
    if let (Term::Record(a), Term::Record(b)) | (Term::RecordValue(a), Term::RecordValue(b)) =
        (a, b)
    {
        return a.len() == b.len() && a.iter().zip(b).all(|((a, _), (b, _))| a == b);
    }
    if let (Term::ListConcat { parts: a, .. }, Term::ListConcat { parts: b, .. })
    | (Term::TupleValue(a), Term::TupleValue(b)) = (a, b)
    {
        return a.len() == b.len();
    }
    if let (Some(a), Some(b)) = (constructor(a), constructor(b)) {
        return a == b;
    }
    matches!((a, b), (Term::NormalForm { head: a, sort: sa, arguments: aa }, Term::NormalForm { head: b, sort: sb, arguments: ab }) if a == b && sa == sb && aa.len() == ab.len() && context.theory.constructors.congruence_heads.contains(a))
}

fn congruence_tag(term: &Term, context: &Context) -> Option<u8> {
    match term {
        Term::FunctionValue { .. } => Some(1),
        Term::ClosureValue { .. } => Some(2),
        Term::MethodValue(_) => Some(3),
        Term::OptionalValue { .. } => Some(4),
        Term::ErrorValue { .. } => Some(5),
        Term::Computation { .. } => Some(6),
        Term::AssociatedType { .. } => Some(7),
        Term::AssociatedValue(_) => Some(8),
        Term::CodeExpr(_) => Some(9),
        Term::CodePattern(_) => Some(10),
        Term::AssociatedTypeCall(_) => Some(11),
        Term::ComptimeCall(_) => Some(12),
        Term::DeferredErrorResult { .. } => Some(13),
        Term::FieldType { .. } => Some(14),
        Term::VariantFieldType { .. } => Some(15),
        Term::TupleAppend { .. } => Some(16),
        Term::NominalValue { .. } => Some(17),
        Term::Record(_) => Some(18),
        Term::RecordValue(_) => Some(19),
        Term::ListConcat { .. } => Some(20),
        Term::TupleValue(_) => Some(21),
        Term::Optional(_) => Some(22),
        Term::Pointer(_) => Some(23),
        Term::Lift(_) => Some(24),
        Term::ComptimeFunction(_) => Some(25),
        Term::NormalFormFunction(..) => Some(26),
        Term::UnsafeFunction(_) => Some(27),
        Term::PureFunction(_) => Some(28),
        Term::Tuple(_) => Some(29),
        Term::Function { .. } if !has_bound(term) => Some(30),
        Term::Closure { .. } => Some(31),
        Term::Nominal { .. } => Some(32),
        Term::TraitObject { .. } => Some(33),
        Term::NormalForm { head, .. }
            if context.theory.constructors.congruence_heads.contains(head) =>
        {
            Some(34)
        }
        _ => None,
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum ChildRoots {
    Inline(u8, [usize; 4]),
    Heap(Vec<usize>),
}

impl ChildRoots {
    #[inline]
    fn from_children(children: &[usize], classes: &Classes) -> Self {
        let len = children.len();
        if len <= 4 {
            let mut arr = [0usize; 4];
            for (slot, &child) in arr.iter_mut().zip(children) {
                *slot = classes.root(child);
            }
            Self::Inline(len as u8, arr)
        } else {
            Self::Heap(children.iter().map(|&c| classes.root(c)).collect())
        }
    }
}

struct Search<'a> {
    boolean: Option<boolean::Circuit>,
    theory_state: Option<theory_state::State>,
    learned: learning::Clauses,
    context: &'a Context,
    formula: &'a Formula,
    atoms: &'a [Atom],
    terms: &'a Terms,
    steps: usize,
    max_depth: usize,
}

struct Model {
    applications: Vec<TypeApplication>,
    types: BTreeMap<DeclarationId, Term>,
    bound_types: BTreeMap<TypeBinder, Term>,
    runtimes: BTreeMap<DeclarationId, Term>,
    bound_runtimes: BTreeMap<TypeBinder, Term>,
    integers: BTreeMap<DeclarationId, i128>,
    synthetic_nominals: BTreeMap<DeclarationId, nir::NominalKind>,
}

#[derive(Clone)]
pub(crate) struct TypeSummary {
    pub(crate) kinds: Vec<(usize, TypeKind, bool)>,
    pub(crate) not_sized: Vec<(usize, bool)>,
    pub(crate) universes: Vec<(usize, Universe, bool)>,
    pub(crate) qualifiers: Vec<(usize, TypeQualifier, bool)>,
}

struct TheoryModel {
    classes: Classes,
    kinds: Vec<(usize, TypeKind, bool)>,
    not_sized: Vec<(usize, bool)>,
    universes: Vec<(usize, Universe, bool)>,
    qualifiers: Vec<(usize, TypeQualifier, bool)>,
    integers: BTreeMap<DeclarationId, i128>,
}

enum SearchResult {
    Unsat(Conflict),
    Model(Model),
    Unknown(UnknownReason),
}

impl Search<'_> {
    fn check_tree(
        &mut self,
        tree: &ProofTree,
        assignment: &mut [Option<bool>],
        depth: usize,
    ) -> Result<(), ProofError> {
        if depth >= self.max_depth || self.tick().is_err() {
            return Err(ProofError::BudgetExhausted);
        }
        match tree {
            ProofTree::BooleanConflict => {
                if evaluate(self.formula, &|atom| {
                    self.atoms
                        .iter()
                        .position(|a| a == atom)
                        .and_then(|index| assignment.get(index).copied().flatten())
                }) == Some(false)
                {
                    Ok(())
                } else {
                    Err(ProofError::Invalid)
                }
            }
            ProofTree::IntegerBound(proof) => proof.verify(self.atoms, assignment, &mut self.steps),
            ProofTree::ClauseConflict(trace) => {
                let circuit = boolean::Circuit::compile(self.formula, self.atoms, &mut self.steps)
                    .map_err(|()| ProofError::BudgetExhausted)?;
                let cnf = boolean::cnf::Cnf::compile(&circuit, self.atoms.len(), &mut self.steps)
                    .map_err(|()| ProofError::BudgetExhausted)?;
                cnf.replay(trace, assignment, &mut self.steps)
            }
            ProofTree::TheoryConflict(literals)
            | ProofTree::Lemma {
                premises: literals, ..
            } => {
                let mut support = vec![None; assignment.len()];
                for (atom, value) in literals.iter() {
                    self.tick().map_err(|()| ProofError::BudgetExhausted)?;
                    let mut found = None;
                    for (index, candidate) in self.atoms.iter().enumerate() {
                        self.steps = self
                            .steps
                            .checked_sub(1)
                            .ok_or(ProofError::BudgetExhausted)?;
                        if candidate == atom {
                            found = Some(index);
                            break;
                        }
                    }
                    let index = found.ok_or(ProofError::Invalid)?;
                    if assignment[index] != Some(*value) || support[index].is_some() {
                        return Err(ProofError::Invalid);
                    }
                    support[index] = Some(*value);
                }
                if let ProofTree::Lemma { proof, .. } = tree {
                    return self.check_tree(proof, &mut support, depth + 1);
                }
                match self.theory(&support) {
                    Ok(None) => Ok(()),
                    Ok(Some(_)) => Err(ProofError::Invalid),
                    Err(UnknownReason::ArithmeticRange) => Err(ProofError::ArithmeticRange),
                    Err(_) => Err(ProofError::BudgetExhausted),
                }
            }
            ProofTree::Split {
                atom,
                negative,
                positive,
            } => {
                let index = self
                    .atoms
                    .iter()
                    .position(|a| a == atom.as_ref())
                    .ok_or(ProofError::Invalid)?;
                if assignment[index].is_some() {
                    return Err(ProofError::Invalid);
                }
                assignment[index] = Some(false);
                let result = self.check_tree(negative, assignment, depth + 1);
                assignment[index] = Some(true);
                let result = result.and_then(|()| self.check_tree(positive, assignment, depth + 1));
                assignment[index] = None;
                result
            }
        }
    }

    fn tick(&mut self) -> Result<(), ()> {
        if self.steps == 0 {
            Err(())
        } else {
            self.steps -= 1;
            Ok(())
        }
    }

    fn boolean_reason(
        &mut self,
        index: usize,
        antecedents: &BTreeSet<usize>,
        assignment: &[Option<bool>],
    ) -> Conflict {
        // Propagation already established the guard under the earlier prefix.
        // Only materialize its support here; never rerun the Boolean circuit.
        // If optional support allocation exceeds fuel, retain all premises.
        let work = antecedents.len().saturating_add(1);
        if self.steps < work {
            return Conflict::boolean(assignment);
        }
        self.steps -= work;
        let mut support = antecedents.clone();
        support.insert(index);
        Conflict {
            tree: ProofTree::BooleanConflict,
            support,
        }
    }

    fn theory(
        &mut self,
        assignment: &[Option<bool>],
    ) -> Result<Option<TheoryModel>, UnknownReason> {
        self.steps = self
            .steps
            .checked_sub(self.terms.nodes.len().saturating_mul(3))
            .ok_or(UnknownReason::BudgetExhausted)?;
        let mut classes = Classes::new(self.terms.nodes.len());
        let Some(summary) = self.type_theory_with_classes(assignment, &mut classes, None)? else {
            return Ok(None);
        };
        let integers = integer::solve_with_congruences(self.atoms, assignment, &mut self.steps)?;
        Ok(integers.map(|integers| TheoryModel {
            classes,
            kinds: summary.kinds,
            not_sized: summary.not_sized,
            universes: summary.universes,
            qualifiers: summary.qualifiers,
            integers,
        }))
    }

    /// Check two nodes known to belong to the same equivalence class for
    /// contradictions and apply constructor injectivity merges.
    /// Returns `Ok(None)` on contradiction, or `Ok(Some(merged_roots))` on success.
    fn check_same_class_pair(
        &mut self,
        a: usize,
        b: usize,
        assignment: &[Option<bool>],
        classes: &mut Classes,
        merged_roots: &mut Vec<usize>,
    ) -> Result<bool, UnknownReason> {
        self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
        let ta = &self.terms.nodes[a];
        let tb = &self.terms.nodes[b];
        if self.context.distinct_outer_types(ta, tb) {
            return Ok(false);
        }
        if ta.sort() == Sort::Runtime
            && tb.sort() == Sort::Runtime
            && value_indices::distinct(ta, tb, &mut self.steps)?
        {
            return Ok(false);
        }
        if self.error_result_distinct(a, b, classes, assignment)? {
            return Ok(false);
        }
        if self.computation_distinct(a, b, classes, assignment)? {
            return Ok(false);
        }
        if let (Some(ha), Some(hb)) = (
            constructor_in_context(self.context, ta),
            constructor_in_context(self.context, tb),
        ) {
            if ha != hb {
                return Ok(false);
            }
            if let (Some((_, domain_a, elements_a)), Some((_, domain_b, elements_b))) = (
                tuple_normal_elements(self.context, ta),
                tuple_normal_elements(self.context, tb),
            ) {
                if let (Some(&da), Some(&db)) =
                    (self.terms.ids.get(domain_a), self.terms.ids.get(domain_b))
                    && classes.merge(da, db)
                {
                    merged_roots.push(classes.root(da));
                }
                for (ea, eb) in elements_a.iter().zip(elements_b) {
                    if let (Some(&ca), Some(&cb)) = (self.terms.ids.get(ea), self.terms.ids.get(eb))
                        && classes.merge(ca, cb)
                    {
                        merged_roots.push(classes.root(ca));
                    }
                }
            } else if !matches!(ha, Head::Nominal(..))
                || matches!(ha, Head::Nominal(head, _) if self.context.is_nominal_constructor(head))
            {
                // Retained immutable indices are part of a nominal
                // type's identity, not program-state predicates.
                if let (
                    Term::Nominal {
                        arguments: left, ..
                    }
                    | Term::NormalForm {
                        arguments: left, ..
                    },
                    Term::Nominal {
                        arguments: right, ..
                    }
                    | Term::NormalForm {
                        arguments: right, ..
                    },
                ) = (ta, tb)
                {
                    for (left, right) in left.iter().zip(right) {
                        if value_indices::distinct(left, right, &mut self.steps)? {
                            return Ok(false);
                        }
                    }
                }
                for (&ca, &cb) in self.terms.children[a].iter().zip(&self.terms.children[b]) {
                    if classes.merge(ca, cb) {
                        merged_roots.push(classes.root(ca));
                    }
                }
            }
        }
        Ok(true)
    }

    fn type_theory_with_classes(
        &mut self,
        assignment: &[Option<bool>],
        classes: &mut Classes,
        incremental_pending: Option<&BTreeSet<usize>>,
    ) -> Result<Option<TypeSummary>, UnknownReason> {
        let tuple_normals: Vec<usize> = self
            .terms
            .normal_forms
            .iter()
            .copied()
            .filter(|&id| tuple_normal_elements(self.context, &self.terms.nodes[id]).is_some())
            .collect();
        let mut any_merged = false;

        if let Some(pending) = incremental_pending {
            // Incremental warm closure on an already-saturated `classes`:
            // only inspect newly merged classes and their affected parents.
            let mut dirty_roots = BTreeSet::new();
            let mut all_merged_roots = BTreeSet::new();
            let mut has_new_diseq = false;
            for &index in pending {
                if let Atom::TypeEqual(atom) = &self.atoms[index] {
                    if assignment[index] == Some(true) {
                        let a = self.terms.ids[&atom.0];
                        let b = self.terms.ids[&atom.1];
                        if classes.merge(a, b) {
                            let r = classes.root(a);
                            dirty_roots.insert(r);
                            all_merged_roots.insert(r);
                            any_merged = true;
                        }
                    } else if assignment[index] == Some(false) {
                        has_new_diseq = true;
                    }
                }
            }
            if has_new_diseq
                && (!self.terms.error_results.is_empty() || !self.terms.computations.is_empty())
            {
                for &id in &self.terms.error_results {
                    dirty_roots.insert(classes.root(id));
                }
                for &id in &self.terms.computations {
                    dirty_roots.insert(classes.root(id));
                }
            }
            let mut first_iter = true;
            let mut sig_entries: Vec<(u8, ChildRoots, usize)> = Vec::new();
            let mut new_merges = Vec::new();
            let mut dirty_parents = BTreeSet::new();
            while !dirty_roots.is_empty() || (first_iter && !self.terms.computations.is_empty()) {
                first_iter = false;
                new_merges.clear();
                dirty_parents.clear();
                for &root in &dirty_roots {
                    let members = classes.ordered_members(root, &mut self.steps)?;
                    for &m in &members {
                        for &p in &self.terms.parents[m] {
                            dirty_parents.insert(p);
                        }
                    }
                    for i in 0..members.len() {
                        let b = members[i];
                        for &a in &members[(i + 1)..] {
                            if !self.check_same_class_pair(
                                a,
                                b,
                                assignment,
                                classes,
                                &mut new_merges,
                            )? {
                                return Ok(None);
                            }
                        }
                    }
                }
                if !dirty_roots.is_empty() && tuple_normals.len() >= 2 {
                    for i in 0..tuple_normals.len() {
                        let b = tuple_normals[i];
                        for &a in &tuple_normals[(i + 1)..] {
                            if classes.root(a) == classes.root(b) {
                                continue;
                            }
                            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                            let (ta, tb) = (&self.terms.nodes[a], &self.terms.nodes[b]);
                            if let (
                                Some((ha, domain_a, elements_a)),
                                Some((hb, domain_b, elements_b)),
                            ) = (
                                tuple_normal_elements(self.context, ta),
                                tuple_normal_elements(self.context, tb),
                            ) && ha == hb
                                && matches!(
                                    (self.terms.ids.get(domain_a), self.terms.ids.get(domain_b)),
                                    (Some(&da), Some(&db)) if classes.root(da) == classes.root(db)
                                )
                                && elements_a.len() == elements_b.len()
                                && elements_a.iter().zip(elements_b).all(|(ea, eb)| {
                                    matches!(
                                        (self.terms.ids.get(ea), self.terms.ids.get(eb)),
                                        (Some(&ca), Some(&cb)) if classes.root(ca) == classes.root(cb)
                                    )
                                })
                                && classes.merge(a, b)
                            {
                                new_merges.push(classes.root(a));
                            }
                        }
                    }
                }
                if dirty_parents.len() >= 2 {
                    sig_entries.clear();
                    for &id in &dirty_parents {
                        if !self.terms.children[id].is_empty()
                            && let Some(tag) = congruence_tag(&self.terms.nodes[id], self.context)
                        {
                            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                            sig_entries.push((
                                tag,
                                ChildRoots::from_children(&self.terms.children[id], classes),
                                id,
                            ));
                        }
                    }
                    sig_entries.sort_unstable();
                    let mut run_start = 0;
                    while run_start < sig_entries.len() {
                        let mut run_end = run_start + 1;
                        while run_end < sig_entries.len()
                            && sig_entries[run_end].0 == sig_entries[run_start].0
                            && sig_entries[run_end].1 == sig_entries[run_start].1
                        {
                            run_end += 1;
                        }
                        if run_end - run_start >= 2 {
                            for i in run_start..run_end {
                                let b = sig_entries[i].2;
                                for entry in &sig_entries[(i + 1)..run_end] {
                                    let a = entry.2;
                                    if classes.root(a) == classes.root(b) {
                                        continue;
                                    }
                                    self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                                    if same_congruent_head(
                                        &self.terms.nodes[a],
                                        &self.terms.nodes[b],
                                        self.context,
                                    ) && classes.merge(a, b)
                                    {
                                        new_merges.push(classes.root(a));
                                    }
                                }
                            }
                        }
                        run_start = run_end;
                    }
                }
                if !dirty_roots.is_empty() && !self.terms.error_results.is_empty() {
                    let mut seen_error_views: BTreeMap<(BTreeSet<usize>, usize), usize> =
                        BTreeMap::new();
                    for &a in &self.terms.error_results {
                        self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                        if let Some((labels, res_root)) = self.error_result_view(a, classes)? {
                            if labels.is_empty() {
                                if classes.root(a) != res_root && classes.merge(a, res_root) {
                                    new_merges.push(classes.root(a));
                                }
                            } else {
                                match seen_error_views.entry((labels, res_root)) {
                                    std::collections::btree_map::Entry::Vacant(slot) => {
                                        slot.insert(a);
                                    }
                                    std::collections::btree_map::Entry::Occupied(slot) => {
                                        let prev = *slot.get();
                                        if classes.root(a) != classes.root(prev)
                                            && classes.merge(a, prev)
                                        {
                                            new_merges.push(classes.root(a));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !self.terms.computations.is_empty() {
                    for &a in &self.terms.computations {
                        self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                        if let Some((ops, res_root)) = self.computation_view(a, classes)?
                            && ops.is_empty()
                            && classes.root(a) != res_root
                            && classes.merge(a, res_root)
                        {
                            new_merges.push(classes.root(a));
                        }
                    }
                    if self.terms.computations.len() >= 2 {
                        for i in 0..self.terms.computations.len() {
                            let b = self.terms.computations[i];
                            for &a in &self.terms.computations[(i + 1)..] {
                                if classes.root(a) == classes.root(b) {
                                    continue;
                                }
                                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                                if self.computation_congruent(a, b, classes, assignment)?
                                    && classes.merge(a, b)
                                {
                                    new_merges.push(classes.root(a));
                                }
                            }
                        }
                    }
                }
                if !dirty_roots.is_empty() {
                    for &id in &self.terms.field_types {
                        if let Term::FieldType { subject, field } = &self.terms.nodes[id] {
                            let subj_root = classes.root(self.terms.ids[subject]);
                            let field_root = classes.root(self.terms.ids[field]);
                            for ty_id in classes.ordered_members(subj_root, &mut self.steps)? {
                                for f_id in classes.ordered_members(field_root, &mut self.steps)? {
                                    if let Term::Symbol(name) = &self.terms.nodes[f_id]
                                        && let Some(resolved) = has_field::resolve_field_type(
                                            &self.context.theory,
                                            &self.terms.nodes[ty_id],
                                            name.as_ref(),
                                        )
                                        && let Some(&resolved_id) = self.terms.ids.get(&resolved)
                                        && classes.merge(id, resolved_id)
                                    {
                                        new_merges.push(classes.root(id));
                                    }
                                }
                            }
                        }
                    }
                    for &id in &self.terms.tuple_appends {
                        if let Term::TupleAppend { tuple, element } = &self.terms.nodes[id] {
                            let tuple_root = classes.root(self.terms.ids[tuple]);
                            for tup_id in classes.ordered_members(tuple_root, &mut self.steps)? {
                                let candidate = match &self.terms.nodes[tup_id] {
                                    Term::Primitive(Primitive::Void) | Term::Unit => {
                                        Some(Term::Tuple(vec![(**element).clone()]))
                                    }
                                    Term::Tuple(items) => {
                                        let mut next = items.clone();
                                        next.push((**element).clone());
                                        Some(Term::Tuple(next))
                                    }
                                    _ => None,
                                };
                                if let Some(candidate) = candidate
                                    && let Some(&cand_id) = self.terms.ids.get(&candidate)
                                    && classes.merge(id, cand_id)
                                {
                                    new_merges.push(classes.root(id));
                                }
                            }
                        }
                    }
                }
                dirty_roots.clear();
                for root in new_merges.drain(..) {
                    let r = classes.root(root);
                    dirty_roots.insert(r);
                    all_merged_roots.insert(r);
                    any_merged = true;
                }
            }
            if any_merged && self.has_structural_type_cycle_from(classes, &all_merged_roots)? {
                return Ok(None);
            }
        } else {
            for (atom, value) in self.atoms.iter().zip(assignment) {
                if let Atom::TypeEqual(atom) = atom {
                    if *value == Some(true) {
                        classes.merge(self.terms.ids[&atom.0], self.terms.ids[&atom.1]);
                    }
                }
            }
            let n = self.terms.nodes.len();
            let mut congruent_nodes = Vec::new();
            for id in 0..n {
                if !self.terms.children[id].is_empty()
                    && let Some(tag) = congruence_tag(&self.terms.nodes[id], self.context)
                {
                    congruent_nodes.push((tag, id));
                }
            }
            let mut class_head = vec![usize::MAX; n];
            let mut class_next = vec![usize::MAX; n];
            let mut multi_roots = Vec::new();
            let mut class_members = Vec::new();
            let mut sig_entries: Vec<(u8, ChildRoots, usize)> =
                Vec::with_capacity(congruent_nodes.len());
            let mut merged_roots = Vec::new();
            loop {
                let mut changed = false;
                class_head.fill(usize::MAX);
                multi_roots.clear();
                for id in 0..n {
                    self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                    let r = classes.root(id);
                    let prev = class_head[r];
                    if prev != usize::MAX && class_next[prev] == usize::MAX {
                        multi_roots.push(r);
                    }
                    class_next[id] = prev;
                    class_head[r] = id;
                }
                for &root in &multi_roots {
                    class_members.clear();
                    let mut cur = class_head[root];
                    while cur != usize::MAX {
                        class_members.push(cur);
                        cur = class_next[cur];
                    }
                    class_members.reverse();
                    for i in 0..class_members.len() {
                        let b = class_members[i];
                        for &a in &class_members[(i + 1)..] {
                            merged_roots.clear();
                            if !self.check_same_class_pair(
                                a,
                                b,
                                assignment,
                                classes,
                                &mut merged_roots,
                            )? {
                                return Ok(None);
                            }
                            if !merged_roots.is_empty() {
                                changed = true;
                            }
                        }
                    }
                }
                if tuple_normals.len() >= 2 {
                    for i in 0..tuple_normals.len() {
                        let b = tuple_normals[i];
                        for &a in &tuple_normals[(i + 1)..] {
                            if classes.root(a) == classes.root(b) {
                                continue;
                            }
                            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                            let (ta, tb) = (&self.terms.nodes[a], &self.terms.nodes[b]);
                            if let (
                                Some((ha, domain_a, elements_a)),
                                Some((hb, domain_b, elements_b)),
                            ) = (
                                tuple_normal_elements(self.context, ta),
                                tuple_normal_elements(self.context, tb),
                            ) && ha == hb
                                && matches!(
                                    (self.terms.ids.get(domain_a), self.terms.ids.get(domain_b)),
                                    (Some(&da), Some(&db)) if classes.root(da) == classes.root(db)
                                )
                                && elements_a.len() == elements_b.len()
                                && elements_a.iter().zip(elements_b).all(|(ea, eb)| {
                                    matches!(
                                        (self.terms.ids.get(ea), self.terms.ids.get(eb)),
                                        (Some(&ca), Some(&cb)) if classes.root(ca) == classes.root(cb)
                                    )
                                })
                            {
                                changed |= classes.merge(a, b);
                            }
                        }
                    }
                }
                if congruent_nodes.len() >= 2 {
                    sig_entries.clear();
                    for &(tag, id) in &congruent_nodes {
                        self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                        sig_entries.push((
                            tag,
                            ChildRoots::from_children(&self.terms.children[id], classes),
                            id,
                        ));
                    }
                    sig_entries.sort_unstable();
                    let mut run_start = 0;
                    while run_start < sig_entries.len() {
                        let mut run_end = run_start + 1;
                        while run_end < sig_entries.len()
                            && sig_entries[run_end].0 == sig_entries[run_start].0
                            && sig_entries[run_end].1 == sig_entries[run_start].1
                        {
                            run_end += 1;
                        }
                        if run_end - run_start >= 2 {
                            for i in run_start..run_end {
                                let b = sig_entries[i].2;
                                for entry in &sig_entries[(i + 1)..run_end] {
                                    let a = entry.2;
                                    if classes.root(a) == classes.root(b) {
                                        continue;
                                    }
                                    self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                                    if same_congruent_head(
                                        &self.terms.nodes[a],
                                        &self.terms.nodes[b],
                                        self.context,
                                    ) {
                                        changed |= classes.merge(a, b);
                                    }
                                }
                            }
                        }
                        run_start = run_end;
                    }
                }
                if !self.terms.error_results.is_empty() {
                    let mut seen_error_views: BTreeMap<(BTreeSet<usize>, usize), usize> =
                        BTreeMap::new();
                    for &a in &self.terms.error_results {
                        self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                        if let Some((labels, res_root)) = self.error_result_view(a, classes)? {
                            if labels.is_empty() {
                                if classes.root(a) != res_root {
                                    changed |= classes.merge(a, res_root);
                                }
                            } else {
                                match seen_error_views.entry((labels, res_root)) {
                                    std::collections::btree_map::Entry::Vacant(slot) => {
                                        slot.insert(a);
                                    }
                                    std::collections::btree_map::Entry::Occupied(slot) => {
                                        let prev = *slot.get();
                                        if classes.root(a) != classes.root(prev) {
                                            changed |= classes.merge(a, prev);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !self.terms.computations.is_empty() {
                    for &a in &self.terms.computations {
                        self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                        if let Some((ops, res_root)) = self.computation_view(a, classes)?
                            && ops.is_empty()
                            && classes.root(a) != res_root
                        {
                            changed |= classes.merge(a, res_root);
                        }
                    }
                    if self.terms.computations.len() >= 2 {
                        for i in 0..self.terms.computations.len() {
                            let b = self.terms.computations[i];
                            for &a in &self.terms.computations[(i + 1)..] {
                                if classes.root(a) == classes.root(b) {
                                    continue;
                                }
                                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                                if self.computation_congruent(a, b, classes, assignment)? {
                                    changed |= classes.merge(a, b);
                                }
                            }
                        }
                    }
                }
                for &id in &self.terms.field_types {
                    if let Term::FieldType { subject, field } = &self.terms.nodes[id] {
                        let subj_root = classes.root(self.terms.ids[subject]);
                        let field_root = classes.root(self.terms.ids[field]);
                        for ty_id in classes.ordered_members(subj_root, &mut self.steps)? {
                            for f_id in classes.ordered_members(field_root, &mut self.steps)? {
                                if let Term::Symbol(name) = &self.terms.nodes[f_id]
                                    && let Some(resolved) = has_field::resolve_field_type(
                                        &self.context.theory,
                                        &self.terms.nodes[ty_id],
                                        name.as_ref(),
                                    )
                                    && let Some(&resolved_id) = self.terms.ids.get(&resolved)
                                {
                                    changed |= classes.merge(id, resolved_id);
                                }
                            }
                        }
                    }
                }
                for &id in &self.terms.tuple_appends {
                    if let Term::TupleAppend { tuple, element } = &self.terms.nodes[id] {
                        let tuple_root = classes.root(self.terms.ids[tuple]);
                        for tup_id in classes.ordered_members(tuple_root, &mut self.steps)? {
                            let candidate = match &self.terms.nodes[tup_id] {
                                Term::Primitive(Primitive::Void) | Term::Unit => {
                                    Some(Term::Tuple(vec![(**element).clone()]))
                                }
                                Term::Tuple(items) => {
                                    let mut next = items.clone();
                                    next.push((**element).clone());
                                    Some(Term::Tuple(next))
                                }
                                _ => None,
                            };
                            if let Some(candidate) = candidate
                                && let Some(&cand_id) = self.terms.ids.get(&candidate)
                            {
                                changed |= classes.merge(id, cand_id);
                            }
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
            if !multi_roots.is_empty() && self.has_structural_type_cycle(classes)? {
                return Ok(None);
            }
        }
        for (atom, value) in self.atoms.iter().zip(assignment) {
            if let Atom::TypeEqual(atom) = atom {
                if *value == Some(false)
                    && classes.root(self.terms.ids[&atom.0])
                        == classes.root(self.terms.ids[&atom.1])
                {
                    return Ok(None);
                }
            }
        }
        // Equal inputs denote the same trait proposition, including retained
        // comptime indices. This is congruence only: equal truth values never
        // imply equal subjects or equal indices, and introduce no value equations.
        let mut trait_truths = BTreeMap::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::Trait(query), Some(value)) = (atom, value) else {
                continue;
            };
            let mut inputs = Vec::new();
            for term in query.inputs() {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                inputs.push(classes.root(self.terms.ids[term]));
            }
            if trait_truths
                .insert((query.interface, inputs), *value)
                .is_some_and(|old| old != *value)
            {
                return Ok(None);
            }
        }
        let mut kinds: Vec<(usize, TypeKind, bool)> = Vec::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::Kind(query), Some(value)) = (atom, value) else {
                continue;
            };
            let root = classes.root(self.terms.ids[&query.ty]);
            for id in classes.ordered_members(root, &mut self.steps)? {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                if self
                    .context
                    .evaluate_kind(query.kind, &self.terms.nodes[id])
                    .is_some_and(|actual| actual != *value)
                {
                    return Ok(None);
                }
            }
            for &(other_root, other, truth) in &kinds {
                if root == other_root
                    && other
                        .consequence(truth, query.kind)
                        .is_some_and(|inferred| inferred != *value)
                {
                    return Ok(None);
                }
            }
            kinds.push((root, query.kind, *value));
        }
        let mut not_sized: Vec<(usize, bool)> = Vec::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::NotSized(query), Some(value)) = (atom, value) else {
                continue;
            };
            let root = classes.root(self.terms.ids[&query.ty]);
            for id in classes.ordered_members(root, &mut self.steps)? {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                match not_sized::evaluate_in(&self.terms.nodes[id], &self.context.theory) {
                    not_sized::NotSizedStatus::InvalidRepresentation(message) => {
                        return Err(UnknownReason::UnresolvedPrerequisite(message.into()));
                    }
                    not_sized::NotSizedStatus::Known(actual) if actual != *value => {
                        return Ok(None);
                    }
                    not_sized::NotSizedStatus::Known(_) | not_sized::NotSizedStatus::Unknown => {}
                }
            }
            for &(other_root, truth) in &not_sized {
                if root == other_root && truth != *value {
                    return Ok(None);
                }
            }
            not_sized.push((root, *value));
        }
        // A06 `HasHeadShape` checks direct preserved head shape without blind propagation across Eq.
        let mut head_shapes: Vec<(&HeadShapeQuery, bool)> = Vec::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::HasHeadShape(query), Some(value)) = (atom, value) else {
                continue;
            };
            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
            if query.evaluate().is_some_and(|actual| actual != *value) {
                return Ok(None);
            }
            for &(other, other_val) in &head_shapes {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                if other.ty == query.ty {
                    if (other.head == query.head && other_val != *value)
                        || (*value && other_val && other.head != query.head)
                    {
                        return Ok(None);
                    }
                }
            }
            head_shapes.push((query, *value));
        }
        // `HasField` checks field membership across EUF equivalence classes and enforces congruence.
        let mut seen_fields: Vec<(usize, usize, bool)> = Vec::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::HasField(query), Some(value)) = (atom, value) else {
                continue;
            };
            let ty_root = classes.root(self.terms.ids[&query.ty]);
            let field_root = classes.root(self.terms.ids[&query.field]);
            for ty_id in classes.ordered_members(ty_root, &mut self.steps)? {
                if *value
                    && has_field::has_no_fields(&self.context.theory, &self.terms.nodes[ty_id])
                {
                    return Ok(None);
                }
                for f_id in classes.ordered_members(field_root, &mut self.steps)? {
                    self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                    if let Term::Symbol(name) = &self.terms.nodes[f_id]
                        && let Some(actual) = has_field::has_field_known(
                            &self.context.theory,
                            &self.terms.nodes[ty_id],
                            name.as_ref(),
                        )
                        && actual != *value
                    {
                        return Ok(None);
                    }
                }
            }
            for &(other_ty, other_field, other_val) in &seen_fields {
                if other_ty == ty_root && other_field == field_root && other_val != *value {
                    return Ok(None);
                }
            }
            seen_fields.push((ty_root, field_root, *value));
        }
        // A03 `InUniverse`: check across EUF classes and sound cross-universe implications.
        let mut universes: Vec<(usize, Universe, bool)> = Vec::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::InUniverse(query), Some(value)) = (atom, value) else {
                continue;
            };
            let root = classes.root(self.terms.ids[&query.ty]);
            for id in classes.ordered_members(root, &mut self.steps)? {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                if universe::evaluate_term(
                    &self.terms.nodes[id],
                    query.universe,
                    &self.context.theory,
                )
                .is_some_and(|actual| actual != *value)
                {
                    return Ok(None);
                }
            }
            for &(other_root, other_u, other_val) in &universes {
                if root == other_root
                    && universe::consequence(other_u, other_val, query.universe)
                        .is_some_and(|inferred| inferred != *value)
                {
                    return Ok(None);
                }
            }
            universes.push((root, query.universe, *value));
        }
        // A04 `Qualified`: check outer qualification across EUF classes and mutual exclusion.
        let mut qualifiers: Vec<(usize, TypeQualifier, bool)> = Vec::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::Qualified(query), Some(value)) = (atom, value) else {
                continue;
            };
            let root = classes.root(self.terms.ids[&query.ty]);
            for id in classes.ordered_members(root, &mut self.steps)? {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                if qualifier::evaluate_term(&self.terms.nodes[id], query.qualifier)
                    .is_some_and(|actual| actual != *value)
                {
                    return Ok(None);
                }
            }
            for &(other_root, other_q, other_val) in &qualifiers {
                if root == other_root
                    && qualifier::consequence(other_q, other_val, query.qualifier)
                        .is_some_and(|inferred| inferred != *value)
                {
                    return Ok(None);
                }
            }
            qualifiers.push((root, query.qualifier, *value));
        }
        // A05 `HasSlot`: check member slots across EUF classes and bridge `Field` with `HasField`.
        let mut seen_slots: Vec<(usize, &SlotSelector, bool)> = Vec::new();
        for (atom, value) in self.atoms.iter().zip(assignment) {
            let (Atom::HasSlot(query), Some(value)) = (atom, value) else {
                continue;
            };
            let ty_root = classes.root(self.terms.ids[&query.ty]);
            for ty_id in classes.ordered_members(ty_root, &mut self.steps)? {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                if slot::evaluate_term(&self.context.theory, &self.terms.nodes[ty_id], &query.slot)
                    .is_some_and(|actual| actual != *value)
                {
                    return Ok(None);
                }
            }
            for &(other_root, other_slot, other_val) in &seen_slots {
                if other_root == ty_root && other_slot == &query.slot && other_val != *value {
                    return Ok(None);
                }
            }
            // Bridge `HasSlot(T, Field(name))` with `HasField(T, Symbol(name))`.
            if let SlotSelector::Field(name) = &query.slot {
                for &(other_ty, other_field, other_val) in &seen_fields {
                    if other_ty == ty_root && other_val != *value {
                        for f_id in classes.ordered_members(other_field, &mut self.steps)? {
                            if let Term::Symbol(sym) = &self.terms.nodes[f_id]
                                && sym.as_ref() == name.as_ref()
                            {
                                return Ok(None);
                            }
                        }
                    }
                }
            }
            seen_slots.push((ty_root, &query.slot, *value));
        }
        // A07 `Matches`, A08 `Compatible`, A09 `Subtype`, A14–A15 bit-vector order, A19 `PredicateCall`.
        if !self.check_matches_atoms(classes, assignment)? {
            return Ok(None);
        }
        if !self.check_compatible_atoms(classes, assignment)? {
            return Ok(None);
        }
        if !self.check_subtype_atoms(classes, assignment)? {
            return Ok(None);
        }
        if !self.check_bitvec_atoms(classes, assignment)? {
            return Ok(None);
        }
        if !self.check_predicate_call_atoms(classes, assignment)? {
            return Ok(None);
        }
        // A16–A18 row predicates (`RowContains`, `RowSubset`, `RowDisjoint`).
        if !self.check_row_atoms(classes, assignment)? {
            return Ok(None);
        }
        Ok(Some(TypeSummary {
            kinds,
            not_sized,
            universes,
            qualifiers,
        }))
    }

    /// Reject finite-tree occurs cycles (e.g. `R == *R` or `A == *B /\ B == *A`)
    /// among `Sort::Type` equivalence-class roots using a metered iterative DFS.
    /// Incremental acyclicity check starting only from newly merged roots:
    /// if the previous equivalence graph was acyclic, any newly formed cycle
    /// must pass through at least one root in `seeds`.
    fn has_structural_type_cycle_from(
        &mut self,
        classes: &Classes,
        seeds: &BTreeSet<usize>,
    ) -> Result<bool, UnknownReason> {
        let mut state: BTreeMap<usize, u8> = BTreeMap::new();
        let mut outgoing_cache: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut stack: Vec<(usize, usize)> = Vec::new();
        for &seed in seeds {
            let start = classes.root(seed);
            if state.get(&start).copied().unwrap_or(0) != 0 {
                continue;
            }
            state.insert(start, 1);
            stack.push((start, 0));
            while let Some((node, edge_index)) = stack.last_mut() {
                let node = *node;
                if !outgoing_cache.contains_key(&node) {
                    let members = classes.ordered_members(node, &mut self.steps)?;
                    let mut edges = Vec::new();
                    for member in members {
                        for &child in strict_structural_children(self.context, self.terms, member) {
                            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                            if self.terms.nodes[child].sort() != Sort::Type {
                                continue;
                            }
                            let to = classes.root(child);
                            if to == node {
                                return Ok(true);
                            }
                            edges.push(to);
                        }
                    }
                    outgoing_cache.insert(node, edges);
                }
                let edges = &outgoing_cache[&node];
                if *edge_index < edges.len() {
                    let next = edges[*edge_index];
                    *edge_index += 1;
                    self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                    match state.get(&next).copied().unwrap_or(0) {
                        1 => return Ok(true),
                        0 => {
                            state.insert(next, 1);
                            stack.push((next, 0));
                        }
                        _ => {}
                    }
                } else {
                    state.insert(node, 2);
                    stack.pop();
                }
            }
        }
        Ok(false)
    }

    fn has_structural_type_cycle(&mut self, classes: &Classes) -> Result<bool, UnknownReason> {
        let count = self.terms.nodes.len();
        let mut outgoing: Vec<Vec<usize>> = Vec::new();
        for id in 0..count {
            let children = strict_structural_children(self.context, self.terms, id);
            if children.is_empty() {
                continue;
            }
            let from = classes.root(id);
            for &child in children {
                self.steps = self
                    .steps
                    .checked_sub(1)
                    .ok_or(UnknownReason::BudgetExhausted)?;
                if self.terms.nodes[child].sort() != Sort::Type {
                    continue;
                }
                let to = classes.root(child);
                if from == to {
                    return Ok(true);
                }
                if outgoing.is_empty() {
                    outgoing.resize_with(count, Vec::new);
                }
                outgoing[from].push(to);
            }
        }
        if outgoing.is_empty() {
            return Ok(false);
        }
        let mut state = vec![0u8; count];
        let mut stack: Vec<(usize, usize)> = Vec::new();
        for start in 0..count {
            if state[start] != 0 || outgoing[start].is_empty() {
                continue;
            }
            state[start] = 1;
            stack.push((start, 0));
            while let Some((node, edge_index)) = stack.last_mut() {
                let edges = &outgoing[*node];
                if *edge_index < edges.len() {
                    let next = edges[*edge_index];
                    *edge_index += 1;
                    self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                    match state[next] {
                        1 => return Ok(true),
                        0 => {
                            state[next] = 1;
                            stack.push((next, 0));
                        }
                        _ => {}
                    }
                } else {
                    let done = *node;
                    state[done] = 2;
                    stack.pop();
                }
            }
        }
        Ok(false)
    }
}

/// Child term indices whose closed interpretation is strictly smaller than
/// the parent `Type` in every finite closed model. Excludes `NormalForm`,
/// `AssociatedType`, unregistered nominals, binders with open captures, and
/// both `ErrorResult::result` and `Computation::result` tails so cyclic row
/// tails remain pending per `error_results.rs` and `effects.rs`.
fn strict_structural_children<'a>(context: &Context, terms: &'a Terms, id: usize) -> &'a [usize] {
    let term = &terms.nodes[id];
    let children = &terms.children[id];
    match term {
        Term::Pointer(_)
        | Term::Optional(_)
        | Term::Lift(_)
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(_, _)
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_)
        | Term::Tuple(_)
        | Term::Record(_) => children,
        Term::Function { .. } if !has_bound(term) => children,
        Term::Closure { environment, .. } if !environment.is_empty() => children,
        Term::Nominal { declaration, .. } if context.is_nominal_constructor(*declaration) => {
            children
        }
        Term::NormalForm {
            sort: Sort::Type, ..
        } if context.is_array_type(term) => &children[..1],
        Term::NormalForm {
            sort: Sort::Type, ..
        } if context.is_storage_type(term) => children,
        Term::TraitObject { .. } => children,
        Term::Computation { effects, .. } if !effects.is_empty() => &children[..children.len() - 1],
        Term::ErrorResult { errors, .. } if !errors.is_empty() => &children[..errors.len()],
        _ => &[],
    }
}

fn evaluate_kind_with_synthetic(
    kind: TypeKind,
    ty: &Term,
    nominal: &NominalConstructors,
    tuple_heads: &BTreeSet<DeclarationId>,
    synthetic_nominals: &BTreeMap<DeclarationId, nir::NominalKind>,
) -> Option<bool> {
    if let Term::Nominal {
        declaration,
        arguments,
    } = ty
    {
        if arguments.is_empty()
            && let Some(&synthetic_kind) = synthetic_nominals.get(declaration)
        {
            return kind.evaluate_with_declarations(
                ty,
                |head| tuple_heads.contains(&head),
                |id| (id == *declaration).then_some(synthetic_kind),
            );
        }
        if nominal.get(declaration) == Some(&None) {
            // A generative nominal head excludes the structural and scalar kinds
            // even when its precise declaration category has not been published.
            return if matches!(kind, TypeKind::Nominal(_)) {
                None
            } else {
                Some(false)
            };
        }
    }
    kind.evaluate_with_declarations(
        ty,
        |head| tuple_heads.contains(&head),
        |id| nominal.get(&id).copied().flatten(),
    )
}

fn evaluate_kind_with_heads(
    kind: TypeKind,
    ty: &Term,
    nominal: &NominalConstructors,
    tuple_heads: &BTreeSet<DeclarationId>,
) -> Option<bool> {
    evaluate_kind_with_synthetic(kind, ty, nominal, tuple_heads, &BTreeMap::new())
}

fn evaluate_model(
    formula: &Formula,
    env: &ModelEnv<'_>,
    fuel: &std::cell::Cell<usize>,
) -> Option<bool> {
    evaluate(formula, &|atom| model_atom(atom, env, fuel))
}

fn model_atom(
    atom: &Atom,
    env: &ModelEnv<'_>,
    fuel: &std::cell::Cell<usize>,
) -> Option<bool> {
    let theory = env.theory;
    let nominal = &theory.constructors.nominal_constructors;
    let tuple_heads = &theory.constructors.tuple_heads;
    match atom {
        // An abstract SAT assignment is not implementation-world or opaque-predicate evidence.
        Atom::Trait(_) | Atom::PredicateCall(_) => None,
        Atom::IntLe(atom) => atom.evaluate(env.integers),
        Atom::IntCongruent(atom) => atom.evaluate(env.integers),
        Atom::InUniverse(query) => {
            if let Some(direct) = universe::evaluate_term(&query.ty, query.universe, theory) {
                return Some(direct);
            }
            let ty = substitute_types(&query.ty, env, fuel)?;
            if let Term::Nominal {
                declaration,
                arguments,
            } = &ty
                && arguments.is_empty()
                && env.synthetic_nominals.contains_key(declaration)
            {
                return Some(matches!(
                    query.universe,
                    Universe::Runtime | Universe::Comptime
                ));
            }
            universe::evaluate_term(&ty, query.universe, theory)
        }
        Atom::Qualified(query) => {
            if let Some(direct) = qualifier::evaluate_term(&query.ty, query.qualifier) {
                return Some(direct);
            }
            let ty = substitute_types(&query.ty, env, fuel)?;
            qualifier::evaluate_term(&ty, query.qualifier)
        }
        Atom::HasSlot(query) => {
            if let Some(direct) = slot::evaluate_term(theory, &query.ty, &query.slot) {
                return Some(direct);
            }
            let ty = substitute_types(&query.ty, env, fuel)?;
            slot::evaluate_term(theory, &ty, &query.slot)
        }
        Atom::Matches(query) => {
            if let Some(direct) =
                matches::eval_model(query.domain, &query.subject, &query.pattern, theory, fuel)
            {
                return Some(direct);
            }
            let subject = if query.domain == MatchDomain::Type {
                substitute_types(&query.subject, env, fuel)?
            } else {
                model_applications::copy(&query.subject, fuel)?
            };
            let pattern = matches::substitute_pattern(&query.pattern, env, fuel)?;
            matches::eval_model(query.domain, &subject, &pattern, theory, fuel)
        }
        Atom::Compatible(query) => {
            let (left, right) = if query.domain == CompatibilityDomain::Type {
                (
                    substitute_types(&query.left, env, fuel)?,
                    substitute_types(&query.right, env, fuel)?,
                )
            } else {
                (
                    model_applications::copy(&query.left, fuel)?,
                    model_applications::copy(&query.right, fuel)?,
                )
            };
            compatible::eval_model(query.domain, &left, &right, theory, fuel)
        }
        Atom::Subtype(query) => {
            let sub = substitute_types(&query.sub, env, fuel)?;
            let sup = substitute_types(&query.sup, env, fuel)?;
            subtype::eval_model(&sub, &sup, theory, fuel)
        }
        Atom::BvUnsignedLe(query) => {
            bitvec::eval_model(&query.left, &query.right, query.width, false)
        }
        Atom::BvSignedLe(query) => bitvec::eval_model(&query.left, &query.right, query.width, true),
        Atom::HasHeadShape(query) => match &query.ty {
            Term::Rigid {
                declaration,
                sort: Sort::Type,
            } => {
                let ty = env.types.get(declaration)?;
                head_shape::evaluate_term(ty, query.head)
            }
            Term::Bound {
                depth,
                index,
                sort: Sort::Type,
            } => {
                let ty = env.bound_types.get(&TypeBinder {
                    depth: *depth,
                    index: *index,
                })?;
                head_shape::evaluate_term(ty, query.head)
            }
            other => head_shape::evaluate_term(other, query.head),
        },
        Atom::HasField(query) => {
            let ty = substitute_types(&query.ty, env, fuel)?;
            if let Term::Symbol(name) = &query.field {
                has_field::has_field_known(theory, &ty, name.as_ref())
            } else {
                has_field::has_no_fields(theory, &ty).then_some(false)
            }
        }
        Atom::RowContains(query) => {
            let row = substitute_types(&query.row, env, fuel)?;
            if !closed_type(&row, nominal) {
                return None;
            }
            let label = match &query.label {
                RowLabel::Error(ty) => {
                    let ty = substitute_types(ty, env, fuel)?;
                    if !closed_type(&ty, nominal) {
                        return None;
                    }
                    RowLabel::Error(ty)
                }
                RowLabel::Effect(op) => {
                    let mut args = Vec::with_capacity(op.arguments.len());
                    for arg in &op.arguments {
                        if model_applications::fixed_argument(arg) {
                            args.push(arg.clone());
                        } else {
                            let s = substitute_types(arg, env, fuel)?;
                            if !closed_type(&s, nominal) {
                                return None;
                            }
                            args.push(s);
                        }
                    }
                    RowLabel::Effect(nir::effects::Operation {
                        declaration: op.declaration,
                        arguments: args,
                    })
                }
            };
            rows::eval_model_row_contains(query, &row, &label, fuel)
        }
        Atom::RowSubset(query) => {
            let left = substitute_types(&query.left, env, fuel)?;
            let right = substitute_types(&query.right, env, fuel)?;
            if !closed_type(&left, nominal) || !closed_type(&right, nominal) {
                return None;
            }
            rows::eval_model_row_subset(query.kind, &left, &right, fuel)
        }
        Atom::RowDisjoint(query) => {
            let left = substitute_types(&query.left, env, fuel)?;
            let right = substitute_types(&query.right, env, fuel)?;
            if !closed_type(&left, nominal) || !closed_type(&right, nominal) {
                return None;
            }
            rows::eval_model_row_disjoint(query.kind, &left, &right, fuel)
        }
        Atom::Kind(query) => {
            // Classification is independent of Tuple elements, but a concrete
            // counterexample must not hide unresolved value-list inputs.
            let closed_tuple = matches!(&query.ty,Term::NormalForm {head,sort:Sort::Type,arguments}
                if tuple_heads.contains(head) && matches!(arguments.as_slice(), [input]
                    if closed_classification_input(input, nominal, 0)));
            if closed_tuple {
                evaluate_kind_with_synthetic(
                    query.kind,
                    &query.ty,
                    nominal,
                    tuple_heads,
                    env.synthetic_nominals,
                )
            } else {
                evaluate_kind_with_synthetic(
                    query.kind,
                    &substitute_types(&query.ty, env, fuel)?,
                    nominal,
                    tuple_heads,
                    env.synthetic_nominals,
                )
            }
        }
        Atom::NotSized(query) => {
            let ty = substitute_types(&query.ty, env, fuel)?;
            if let Term::Nominal {
                declaration,
                arguments,
            } = &ty
                && arguments.is_empty()
                && env.synthetic_nominals.contains_key(declaration)
            {
                return Some(false);
            }
            match not_sized::evaluate_in(&ty, theory) {
                not_sized::NotSizedStatus::Known(value) => Some(value),
                not_sized::NotSizedStatus::InvalidRepresentation(_)
                | not_sized::NotSizedStatus::Unknown => None,
            }
        }
        Atom::TypeEqual(atom) => {
            let a = substitute_types(&atom.0, env, fuel)?;
            let b = substitute_types(&atom.1, env, fuel)?;
            if !closed_type(&a, nominal) || !closed_type(&b, nominal) {
                return None;
            }
            Some(a == b)
        }
    }
}

// Kind witnesses need a completed input, not a model of its producing code.
// This structural closure check never compares opaque results or supplies
// equations for values. Formation/domain admission belongs to the caller.
fn closed_classification_input(term: &Term, nominal: &NominalConstructors, depth: usize) -> bool {
    if depth >= 128 {
        return false;
    }
    if term.scalar_index_domain().is_some() {
        return true;
    }
    let children = match term {
        Term::NormalForm {
            sort: Sort::Type,
            arguments,
            ..
        }
        | Term::TupleValue(arguments) => arguments.iter().collect(),
        Term::NominalValue { ty, fields, .. } => {
            std::iter::once(ty.as_ref()).chain(fields).collect()
        }
        Term::OptionalValue { .. } | Term::ErrorValue { .. } | Term::RecordValue(_) => {
            subterms(term)
        }
        // Existing closed type constructors retain their established admission
        // boundary. Pending projections, concatenations and inputs stay opaque.
        _ => return closed_type(term, nominal),
    };
    children
        .into_iter()
        .all(|child| closed_classification_input(child, nominal, depth + 1))
}

fn reify(
    id: usize,
    terms: &Terms,
    classes: &Classes,
    representatives: &BTreeMap<usize, usize>,
    free: &mut BTreeMap<usize, Term>,
    free_runtimes: &mut BTreeMap<usize, Term>,
    active: &mut BTreeSet<usize>,
    nominal: &NominalConstructors,
    fuel: &mut usize,
) -> Option<Term> {
    *fuel = fuel.checked_sub(1)?;
    let root = classes.root(id);
    if !active.insert(root) {
        return None;
    }
    let result = if let Some(&representative) = representatives.get(&root) {
        let term = &terms.nodes[representative];
        if let Term::Computation { effects, .. } = term {
            // Nullary operations still allocate and participate in ordering.
            *fuel = fuel.checked_sub(effects.len())?;
        }
        if model_applications::fixed_argument(term)
            || matches!(
                term,
                Term::TupleValue(_)
                    | Term::RecordValue(_)
                    | Term::NominalValue { .. }
                    | Term::OptionalValue { .. }
                    | Term::ErrorValue { .. }
                    | Term::FunctionValue { .. }
                    | Term::ClosureValue { .. }
                    | Term::MethodValue(_)
            )
        {
            nir::type_computations::charge_term(term, fuel).ok()?;
        }
        rebuild(term, nominal, &mut |child| {
            reify(
                terms.ids[child],
                terms,
                classes,
                representatives,
                free,
                free_runtimes,
                active,
                nominal,
                fuel,
            )
        })
    } else if terms.nodes[id].sort() == Sort::Runtime {
        if !free_runtimes.contains_key(&root) {
            let mut local = 0u32;
            loop {
                *fuel = fuel.checked_sub(1)?;
                let candidate = Term::Runtime(nir::RuntimeId {
                    instance: u64::MAX,
                    local,
                });
                let used = terms.ids.contains_key(&candidate)
                    || free_runtimes.values().any(|value| value == &candidate);
                if !used {
                    free_runtimes.insert(root, candidate);
                    break;
                }
                local = local.checked_add(1)?;
            }
        }
        let value = &free_runtimes[&root];
        nir::type_computations::charge_term(value, fuel).ok()?;
        Some(value.clone())
    } else {
        if !free.contains_key(&root) {
            let mut candidate_index = 0;
            loop {
                let candidate = model_search::fresh_candidate(candidate_index, fuel)?;
                // A fresh model element must not accidentally equal an explicit
                // type appearing in a disequality (or another free class).
                let mut used = terms.ids.contains_key(&candidate);
                for value in free.values() {
                    nir::type_computations::charge_term(value, fuel).ok()?;
                    used |= value == &candidate;
                }
                if !used {
                    free.insert(root, candidate);
                    break;
                }
                candidate_index = candidate_index.checked_add(1)?;
            }
        }
        let value = &free[&root];
        nir::type_computations::charge_term(value, fuel).ok()?;
        Some(value.clone())
    };
    active.remove(&root);
    result
}

fn rebuild(
    term: &Term,
    nominal: &NominalConstructors,
    child: &mut impl FnMut(&Term) -> Option<Term>,
) -> Option<Term> {
    match term {
        Term::Primitive(p) => Some(Term::Primitive(*p)),
        term if model_applications::fixed_argument(term) => Some(term.clone()),
        Term::RuntimeField { base, index } => Some(Term::RuntimeField {
            base: Box::new(child(base)?),
            index: *index,
        }),
        Term::FunctionValue {
            declaration,
            arguments,
        } => Some(Term::FunctionValue {
            declaration: *declaration,
            arguments: arguments.iter().map(&mut *child).collect::<Option<_>>()?,
        }),
        Term::ClosureValue { ty, body, captures } => Some(Term::ClosureValue {
            ty: Box::new(child(ty)?),
            body: body.clone(),
            captures: captures.iter().map(&mut *child).collect::<Option<_>>()?,
        }),
        Term::MethodValue(method) => Some(Term::MethodValue(Box::new(nir::TraitMethodIdentity {
            interface: nir::program::InterfaceInstance {
                declaration: method.interface.declaration,
                arguments: method
                    .interface
                    .arguments
                    .iter()
                    .map(&mut *child)
                    .collect::<Option<_>>()?,
            },
            subject: child(&method.subject)?,
            member: method.member,
            method_arguments: method
                .method_arguments
                .iter()
                .map(&mut *child)
                .collect::<Option<_>>()?,
        }))),
        Term::NominalValue {
            ty,
            variant,
            fields,
        } if ty.sort() == Sort::Type => Some(Term::NominalValue {
            ty: Box::new(child(ty)?),
            variant: *variant,
            fields: fields.iter().map(&mut *child).collect::<Option<_>>()?,
        }),
        Term::OptionalValue { ty, value } => Some(Term::OptionalValue {
            ty: Box::new(child(ty)?),
            value: match value {
                Some(value) => Some(Box::new(child(value)?)),
                None => None,
            },
        }),
        Term::ErrorValue { ty, label, value } => Some(Term::ErrorValue {
            ty: Box::new(child(ty)?),
            label: match label {
                Some(label) => Some(Box::new(child(label)?)),
                None => None,
            },
            value: Box::new(child(value)?),
        }),
        Term::TupleValue(values) => Some(Term::TupleValue(
            values.iter().map(&mut *child).collect::<Option<_>>()?,
        )),
        Term::RecordValue(fields) => Some(Term::RecordValue(
            fields
                .iter()
                .map(|(label, value)| Some((label.clone(), child(value)?)))
                .collect::<Option<_>>()?,
        )),
        Term::Computation { effects, result } => {
            model_effects::rebuild(effects, result, nominal, child)
        }
        Term::ErrorResult { errors, result } => Some(Term::error_result(
            errors.iter().map(&mut *child).collect::<Option<Vec<_>>>()?,
            child(result)?,
        )),
        Term::Optional(t) => Some(Term::Optional(Box::new(child(t)?))),
        Term::Pointer(t) => Some(Term::Pointer(Box::new(child(t)?))),
        Term::Lift(t) => Some(Term::Lift(Box::new(child(t)?))),
        Term::ComptimeFunction(t) => Some(Term::ComptimeFunction(Box::new(child(t)?))),
        Term::NormalFormFunction(t, collector) => {
            Some(Term::NormalFormFunction(Box::new(child(t)?), *collector))
        }
        Term::UnsafeFunction(t) => Some(Term::UnsafeFunction(Box::new(child(t)?))),
        Term::PureFunction(t) => Some(Term::PureFunction(Box::new(child(t)?))),
        Term::Tuple(items) => Some(Term::Tuple(
            items.iter().map(&mut *child).collect::<Option<_>>()?,
        )),
        Term::Record(fields) => Some(Term::Record(
            fields
                .iter()
                .map(|(label, ty)| Some((label.clone(), child(ty)?)))
                .collect::<Option<_>>()?,
        )),
        Term::Function { parameters, result } if !has_bound(term) => Some(Term::Function {
            parameters: parameters
                .iter()
                .map(|p| {
                    Some(nir::Parameter {
                        sort: p.sort,
                        ty: child(&p.ty)?,
                    })
                })
                .collect::<Option<_>>()?,
            result: Box::new(child(result)?),
        }),
        Term::Closure {
            environment,
            signature,
        } => Term::contextual_closure(
            Term::ClosureContextValue(environment.iter().map(&mut *child).collect::<Option<_>>()?),
            child(signature)?,
        )
        .ok(),
        Term::Nominal {
            declaration,
            arguments,
        } if arguments.is_empty() || nominal.contains_key(declaration) => Some(Term::Nominal {
            declaration: *declaration,
            arguments: arguments.iter().map(&mut *child).collect::<Option<_>>()?,
        }),
        Term::TraitObject {
            interface,
            arguments,
        } => Some(Term::TraitObject {
            interface: *interface,
            arguments: arguments.iter().map(&mut *child).collect::<Option<_>>()?,
        }),
        _ => None,
    }
}

fn substitute_types(
    term: &Term,
    env: &ModelEnv<'_>,
    fuel: &std::cell::Cell<usize>,
) -> Option<Term> {
    let theory = env.theory;
    let nominal = &theory.constructors.nominal_constructors;
    let Some(remaining) = fuel.get().checked_sub(1) else {
        fuel.set(0);
        return None;
    };
    fuel.set(remaining);
    if model_applications::fixed_argument(term) {
        return model_applications::copy(term, fuel);
    }
    if let Term::Rigid {
        declaration,
        sort: Sort::Type,
    } = term
    {
        return model_applications::copy(env.types.get(declaration)?, fuel);
    }
    if let Term::Bound {
        depth,
        index,
        sort: Sort::Type,
    } = term
    {
        return model_applications::copy(
            env.bound_types.get(&TypeBinder {
                depth: *depth,
                index: *index,
            })?,
            fuel,
        );
    }
    if let Term::Rigid {
        declaration,
        sort: Sort::Runtime,
    } = term
    {
        return model_applications::copy(env.runtimes.get(declaration)?, fuel);
    }
    if let Term::Bound {
        depth,
        index,
        sort: Sort::Runtime,
    } = term
    {
        return model_applications::copy(
            env.bound_runtimes.get(&TypeBinder {
                depth: *depth,
                index: *index,
            })?,
            fuel,
        );
    }
    if let Term::FieldType { subject, field } = term {
        let subject = substitute_types(subject, env, fuel)?;
        let field = substitute_types(field, env, fuel)?;
        let Term::Symbol(name) = &field else {
            return None;
        };
        let resolved = has_field::resolve_field_type(theory, &subject, name.as_ref())?;
        model_applications::charge(&resolved, fuel)?;
        return Some(resolved);
    }
    if let Term::TupleAppend { tuple, element } = term {
        let tuple = substitute_types(tuple, env, fuel)?;
        let element = substitute_types(element, env, fuel)?;
        let resolved = match tuple {
            Term::Primitive(Primitive::Void) | Term::Unit => Term::Tuple(vec![element]),
            Term::Tuple(mut items) => {
                items.push(element);
                Term::Tuple(items)
            }
            Term::NormalForm {
                head,
                sort: Sort::Type,
                arguments,
            } if theory.constructors.tuple_heads.contains(&head)
                && matches!(
                    arguments.as_slice(),
                    [Term::NominalValue { variant: None, fields, .. }]
                        if fields.iter().all(|field| field.sort() == Sort::Type)
                ) =>
            {
                let mut items = match arguments.into_iter().next() {
                    Some(Term::NominalValue { fields, .. }) => fields,
                    _ => return None,
                };
                items.push(element);
                Term::Tuple(items)
            }
            _ => return None,
        };
        model_applications::charge(&resolved, fuel)?;
        return Some(resolved);
    }
    if let Term::NormalForm {
        head,
        sort: Sort::Type,
        arguments,
    } = term
    {
        let arguments = arguments
            .iter()
            .map(|arg| substitute_types(arg, env, fuel))
            .collect::<Option<Vec<_>>>()?;
        // Child substitution charged each ground argument before hashing it.
        return model_applications::copy(env.applications.get(&(*head, arguments))?, fuel);
    }
    if let Term::Computation { effects, .. } = term {
        let Some(remaining) = fuel.get().checked_sub(effects.len()) else {
            fuel.set(0);
            return None;
        };
        fuel.set(remaining);
    }
    let value = rebuild(term, nominal, &mut |child| {
        substitute_types(child, env, fuel)
    })?;
    model_applications::charge(&value, fuel)?;
    Some(value)
}

impl fmt::Display for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TypeEqual(atom) => atom.fmt(f),
            Self::IntLe(atom) => atom.fmt(f),
            Self::IntCongruent(atom) => atom.fmt(f),
            Self::Kind(query) => query.fmt(f),
            Self::NotSized(query) => query.fmt(f),
            Self::InUniverse(query) => query.fmt(f),
            Self::Qualified(query) => query.fmt(f),
            Self::HasSlot(query) => query.fmt(f),
            Self::HasHeadShape(query) => query.fmt(f),
            Self::HasField(query) => query.fmt(f),
            Self::Matches(query) => query.fmt(f),
            Self::Compatible(query) => query.fmt(f),
            Self::Subtype(query) => query.fmt(f),
            Self::BvUnsignedLe(query) => query.fmt(f),
            Self::BvSignedLe(query) => query.fmt(f),
            Self::RowContains(query) => query.fmt(f),
            Self::RowSubset(query) => query.fmt(f),
            Self::RowDisjoint(query) => query.fmt(f),
            Self::Trait(query) => query.fmt(f),
            Self::PredicateCall(query) => query.fmt(f),
        }
    }
}

impl fmt::Display for Equality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(type-eq {} {})", self.0, self.1)
    }
}

impl fmt::Display for Formula {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::True => f.write_str("true"),
            Self::False => f.write_str("false"),
            Self::Equal(atom) => atom.fmt(f),
            Self::IntLe(atom) => atom.fmt(f),
            Self::IntCongruent(atom) => atom.fmt(f),
            Self::Kind(query) => query.fmt(f),
            Self::NotSized(query) => query.fmt(f),
            Self::InUniverse(query) => query.fmt(f),
            Self::Qualified(query) => query.fmt(f),
            Self::HasSlot(query) => query.fmt(f),
            Self::HasHeadShape(query) => query.fmt(f),
            Self::HasField(query) => query.fmt(f),
            Self::Matches(query) => query.fmt(f),
            Self::Compatible(query) => query.fmt(f),
            Self::Subtype(query) => query.fmt(f),
            Self::BvUnsignedLe(query) => query.fmt(f),
            Self::BvSignedLe(query) => query.fmt(f),
            Self::RowContains(query) => query.fmt(f),
            Self::RowSubset(query) => query.fmt(f),
            Self::RowDisjoint(query) => query.fmt(f),
            Self::Trait(query) => query.fmt(f),
            Self::PredicateCall(query) => query.fmt(f),
            Self::Not(inner) => write!(f, "(not {inner})"),
            Self::And(items) | Self::Or(items) => {
                f.write_str(if matches!(self, Self::And(_)) {
                    "(and"
                } else {
                    "(or"
                })?;
                for item in items {
                    write!(f, " {item}")?;
                }
                f.write_str(")")
            }
        }
    }
}

impl fmt::Display for ProofTree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BooleanConflict => f.write_str("(boolean-conflict)"),
            Self::IntegerBound(proof) => proof.fmt(f),
            Self::ClauseConflict(trace) => {
                f.write_str("(clause-conflict")?;
                for clause in trace.iter() {
                    write!(f, " {clause}")?;
                }
                f.write_str(")")
            }
            Self::TheoryConflict(literals) => {
                f.write_str("(theory-conflict")?;
                for (atom, value) in literals.iter() {
                    write!(f, " (literal {value} {atom})")?;
                }
                f.write_str(")")
            }
            Self::Lemma { premises, proof } => {
                write!(f, "(lemma (premises")?;
                for (atom, value) in premises.iter() {
                    write!(f, " (literal {value} {atom})")?;
                }
                write!(f, ") (proof {proof}))")
            }
            Self::Split {
                atom,
                negative,
                positive,
            } => write!(
                f,
                "(split {atom} (negative {negative}) (positive {positive}))"
            ),
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Entailed(proof) => proof.fmt(f),
            Self::NotEntailed(witness) => {
                f.write_str("(not-entailed (assumptions")?;
                for fact in witness.assumptions.iter() {
                    write!(f, " {fact}")?;
                }
                f.write_str(") (bindings")?;
                for (id, ty) in &witness.types {
                    write!(f, " (type {id} {ty})")?;
                }
                for (binder, ty) in &witness.bound_types {
                    write!(f, " (type {binder} {ty})")?;
                }
                for (id, rt) in &witness.runtimes {
                    write!(f, " (runtime {id} {rt})")?;
                }
                for (binder, rt) in &witness.bound_runtimes {
                    write!(f, " (runtime {binder} {rt})")?;
                }
                for (id, value) in &witness.integers {
                    write!(f, " (integer {id} {value})")?;
                }
                f.write_str(") (applications")?;
                for application in &witness.applications {
                    write!(f, " {application}")?;
                }
                if !witness.synthetic_nominals.is_empty() {
                    f.write_str(") (synthetic-nominals")?;
                    for (id, kind) in &witness.synthetic_nominals {
                        write!(f, " ({id} {kind})")?;
                    }
                }
                write!(f, ") (goal {}) {}", witness.goal, witness.constructors)?;
                display_scope(f, &witness.scope)?;
                f.write_str(")")
            }
            Self::Unknown { reason, residual } => {
                write!(f, "(unknown (reason {:?}) (residual {residual}))", reason)
            }
            Self::IllFormed(message) => write!(f, "(ill-formed {:?})", message),
        }
    }
}

fn display_scope(f: &mut fmt::Formatter<'_>, scope: &[Vec<Sort>]) -> fmt::Result {
    f.write_str(" (scope")?;
    for frame in scope {
        f.write_str(" (frame")?;
        for sort in frame {
            write!(f, " {sort}")?;
        }
        f.write_str(")")?;
    }
    f.write_str(")")
}

impl fmt::Display for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(type-context")?;
        display_scope(f, &self.scope)?;
        f.write_str(" (assumptions")?;
        for assumption in self.assumptions.iter() {
            write!(f, " {assumption}")?;
        }
        write!(f, ") {})", self.theory)
    }
}

impl fmt::Display for Proof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let proof = self;

        f.write_str("(entailed (assumptions")?;
        for fact in proof.assumptions.iter() {
            write!(f, " {fact}")?;
        }
        write!(f, ") (goal {}) {}", proof.goal, proof.constructors)?;
        display_scope(f, &proof.scope)?;
        write!(f, " (proof {}))", proof.tree)
    }
}

#[cfg(test)]
mod context_snapshot_tests {
    use super::*;

    #[test]
    fn required_literals_precede_disjunctions_with_checkable_proofs() {
        let types: Vec<_> = (0..8)
            .map(|local| Term::Rigid {
                declaration: DeclarationId { package: 90, local },
                sort: Sort::Type,
            })
            .collect();
        let mut context = Context::with_scope(vec![]);
        for ty in &types {
            context.assume(Formula::Or(vec![
                Formula::equal(ty.clone(), Term::Primitive(Primitive::I8)),
                Formula::equal(ty.clone(), Term::Primitive(Primitive::I16)),
            ]));
        }
        context.assume(Formula::And(
            types[1..]
                .iter()
                .map(|ty| Formula::equal(types[0].clone(), ty.clone()))
                .collect(),
        ));
        let goal = Formula::Not(Box::new(Formula::equal(
            types[7].clone(),
            Term::Primitive(Primitive::U8),
        )));
        let small = Budget {
            steps: 4096,
            ..Default::default()
        };
        let Outcome::Entailed(proof) = context.prove(goal.clone(), small) else {
            panic!("required equality premises must be processed before domain choices");
        };
        context.verify_proof(&proof, Budget::default()).unwrap();
        assert!(matches!(
            context.prove(
                goal.clone(),
                Budget {
                    steps: 0,
                    ..Default::default()
                }
            ),
            Outcome::Unknown { .. }
        ));
        assert!(matches!(context.prove(goal, small), Outcome::Entailed(_)));
        let Outcome::NotEntailed(witness) = context.prove(
            Formula::equal(types[0].clone(), Term::Primitive(Primitive::I8)),
            Budget::default(),
        ) else {
            panic!("the alternatives must not become unconditional premises");
        };
        context.verify_witness(&witness, Budget::default()).unwrap();

        let mut negative = Context::with_scope(vec![]);
        negative.assume(Formula::Not(Box::new(Formula::Or(vec![
            Formula::Not(Box::new(Formula::equal(
                types[0].clone(),
                Term::Primitive(Primitive::I8),
            ))),
            Formula::Not(Box::new(Formula::equal(
                types[1].clone(),
                Term::Primitive(Primitive::I8),
            ))),
        ]))));
        let Outcome::Entailed(proof) =
            negative.prove(Formula::equal(types[0].clone(), types[1].clone()), small)
        else {
            panic!("negative disjunction must preserve required literal polarity");
        };
        negative.verify_proof(&proof, Budget::default()).unwrap();
    }

    #[test]
    fn forks_share_support_until_the_affected_component_changes() {
        let head = DeclarationId {
            package: 82,
            local: 101,
        };
        let mut parent = Context::with_scope(vec![vec![Sort::Type]]);
        parent.assume(Formula::And(vec![Formula::True; 256]));
        let mut child = parent.fork();
        assert!(Arc::ptr_eq(&parent.scope, &child.scope));
        assert!(Arc::ptr_eq(&parent.assumptions, &child.assumptions));
        child.assume(Formula::False);
        child.admit_congruence(head);
        child.admit_nominal_constructor(head);
        child.admit_tuple_head(head);
        assert!(!Arc::ptr_eq(&parent.assumptions, &child.assumptions));
        assert!(Arc::ptr_eq(&parent.scope, &child.scope));
        assert_eq!(parent.assumptions.len(), 1);
        assert!(!parent.theory.constructors.congruence_heads.contains(&head));
        assert!(!parent.is_nominal_constructor(head));
        assert!(!parent.is_tuple_head(head));
        assert!(matches!(
            parent.prove(Formula::False, Budget::default()),
            Outcome::NotEntailed(_)
        ));
        assert!(matches!(
            child.prove(Formula::False, Budget::default()),
            Outcome::Entailed(_)
        ));

        let scoped = child.theory_in_scope(vec![vec![Sort::ComptimeValue]]);
        assert!(scoped.assumptions().is_empty());
        assert!(Arc::ptr_eq(
            &scoped.theory.constructors.tuple_heads,
            &child.theory.constructors.tuple_heads
        ));
        assert!(Arc::ptr_eq(
            &scoped.theory.constructors.nominal_constructors,
            &child.theory.constructors.nominal_constructors
        ));
    }

    #[test]
    fn proof_support_survives_branch_mutation_but_cannot_be_replayed_there() {
        let parent = Context::default();
        let mut child = parent.fork();
        let Outcome::Entailed(proof) = child.prove(Formula::True, Budget::default()) else {
            panic!("true must be proved");
        };
        child.assume(Formula::False);
        parent.verify_proof(&proof, Budget::default()).unwrap();
        assert_eq!(
            child.verify_proof(&proof, Budget::default()),
            Err(ProofError::Invalid)
        );
        assert!(proof.assumptions.is_empty());
    }
}

#[cfg(test)]
mod tuple_classification_tests {
    use super::*;

    fn frozen_types(fields: Vec<nir::Term>) -> nir::Term {
        nir::Term::NominalValue {
            ty: Box::new(nir::Term::NormalForm {
                head: nir::DeclarationId {
                    package: 901,
                    local: 1,
                },
                sort: nir::Sort::Type,
                arguments: vec![nir::Term::Primitive(nir::Primitive::Type)],
            }),
            variant: None,
            fields,
        }
    }

    #[test]
    fn completed_nominal_value_indices_require_constructor_authority() {
        let head = DeclarationId {
            package: 82,
            local: 90,
        };
        let indexed = |value| Term::Nominal {
            declaration: head,
            arguments: vec![Term::Bool(value)],
        };
        let goal = Formula::equal(indexed(true), indexed(false)).negate();
        let unknown = Context::default();
        assert!(!matches!(
            unknown.prove(goal.clone(), Budget::default()),
            Outcome::Entailed(_)
        ));
        let mut registered = Context::default();
        registered.admit_nominal_constructor(head);
        let Outcome::Entailed(proof) = registered.prove(goal, Budget::default()) else {
            panic!("completed distinct indices must separate admitted nominal types")
        };
        registered.verify_proof(&proof, Budget::default()).unwrap();
        assert!(unknown.verify_proof(&proof, Budget::default()).is_err());
        assert!(matches!(
            registered.prove(
                Formula::equal(indexed(true), indexed(true)),
                Budget::default()
            ),
            Outcome::Entailed(_)
        ));
    }

    #[test]
    fn tuple_classification_counterexamples_retain_their_authority() {
        let head = DeclarationId {
            package: 82,
            local: 0,
        };
        let nominal_head = DeclarationId {
            package: 82,
            local: 1,
        };
        let tuple = Term::NormalForm {
            head,
            sort: Sort::Type,
            arguments: vec![frozen_types(vec![])],
        };
        let nominal = Term::Nominal {
            declaration: nominal_head,
            arguments: vec![],
        };
        let mut context = Context::default();
        context.admit_tuple_head(head);
        context.admit_nominal_constructor(nominal_head);
        for goal in [
            Formula::kind(tuple.clone(), TypeKind::Boolean),
            Formula::kind(nominal, TypeKind::Tuple),
            Formula::kind(tuple.clone(), TypeKind::Tuple).negate(),
        ] {
            let outcome = context.prove(goal, Budget::default());
            let Outcome::NotEntailed(witness) = &outcome else {
                panic!("{outcome}")
            };
            context.verify_witness(witness, Budget::default()).unwrap();
            assert!(outcome.to_string().contains("(tuple-heads"));
            let mut removed = context.fork();
            Arc::make_mut(&mut removed.theory.constructors.tuple_heads).clear();
            assert!(removed.verify_witness(witness, Budget::default()).is_err());
            let mut altered = witness.clone();
            altered.goal = Formula::kind(tuple.clone(), TypeKind::Tuple);
            assert!(context.verify_witness(&altered, Budget::default()).is_err());
        }
        assert!(matches!(
            Context::default().prove(Formula::kind(tuple, TypeKind::Boolean), Budget::default()),
            Outcome::Unknown { .. }
        ));
        let open = Term::NormalForm {
            head,
            sort: Sort::Type,
            arguments: vec![Term::Rigid {
                declaration: DeclarationId {
                    package: 82,
                    local: 2,
                },
                sort: Sort::ComptimeValue,
            }],
        };
        assert!(matches!(
            context.prove(Formula::kind(open, TypeKind::Boolean), Budget::default()),
            Outcome::Unknown { .. }
        ));
    }

    #[test]
    fn tuple_kind_witnesses_accept_ordinary_closed_inputs_without_value_equations() {
        let id = |local| DeclarationId { package: 83, local };
        let list = Term::NormalForm {
            head: id(1),
            sort: Sort::Type,
            arguments: vec![Term::Primitive(Primitive::Type)],
        };
        let tuple = |fields| Term::NormalForm {
            head: id(2),
            sort: Sort::Type,
            arguments: vec![Term::NominalValue {
                ty: Box::new(list.clone()),
                variant: None,
                fields,
            }],
        };
        let mut context = Context::default();
        context.admit_tuple_head(id(2));
        let boolean = Term::Primitive(Primitive::Bool);
        let opaque = Term::NormalForm {
            head: id(3),
            sort: Sort::Type,
            arguments: vec![boolean.clone()],
        };
        for fields in [vec![], vec![boolean.clone()], vec![opaque.clone()]] {
            let input = tuple(fields);
            let outcome = context.prove(
                Formula::kind(input.clone(), TypeKind::Boolean),
                Budget::default(),
            );
            let Outcome::NotEntailed(witness) = outcome else {
                panic!("{outcome}")
            };
            context.verify_witness(&witness, Budget::default()).unwrap();
            assert!(
                Context::default()
                    .verify_witness(&witness, Budget::default())
                    .is_err()
            );
            let mut forged = witness.clone();
            forged.goal = Formula::kind(input, TypeKind::Tuple);
            assert!(context.verify_witness(&forged, Budget::default()).is_err());
        }
        let open = tuple(vec![Term::Rigid {
            declaration: id(4),
            sort: Sort::Type,
        }]);
        assert!(matches!(
            context.prove(Formula::kind(open, TypeKind::Boolean), Budget::default()),
            Outcome::Unknown { .. }
        ));
        assert!(!matches!(
            context.prove(Formula::equal(opaque, boolean.clone()), Budget::default()),
            Outcome::Entailed(_)
        ));
        let data = Term::NominalValue {
            ty: Box::new(list.clone()),
            variant: None,
            fields: vec![boolean.clone()],
        };
        assert!(matches!(
            context.prove(Formula::equal(data.clone(), data), Budget::default()),
            Outcome::IllFormed(_)
        ));
        let pending = Term::NormalForm {
            head: id(2),
            sort: Sort::Type,
            arguments: vec![Term::ListConcat {
                ty: Box::new(list.clone()),
                parts: vec![Term::NominalValue {
                    ty: Box::new(list.clone()),
                    variant: None,
                    fields: vec![boolean.clone()],
                }],
            }],
        };
        assert!(matches!(
            context.prove(Formula::kind(pending, TypeKind::Boolean), Budget::default()),
            Outcome::Unknown { .. }
        ));
        let goal = Formula::kind(tuple(vec![boolean]), TypeKind::Boolean);
        assert!(matches!(
            context.prove(
                goal.clone(),
                Budget {
                    steps: 0,
                    ..Budget::default()
                }
            ),
            Outcome::Unknown { .. }
        ));
        assert!(matches!(
            context.prove(goal, Budget::default()),
            Outcome::NotEntailed(_)
        ));
    }

    #[test]
    fn tuple_classification_is_replayable_without_unfolding_or_injectivity() {
        let head = DeclarationId {
            package: 81,
            local: 0,
        };
        let boolean = Term::Primitive(Primitive::Bool);
        let tuple = |field| Term::NormalForm {
            head,
            sort: Sort::Type,
            arguments: vec![frozen_types(vec![field])],
        };
        let value = tuple(boolean.clone());
        let mut context = Context::default();
        let unrelated = Formula::equal(value.clone(), boolean.clone()).negate();
        assert!(!matches!(
            context.prove(unrelated.clone(), Budget::default()),
            Outcome::Entailed(_)
        ));
        context.admit_tuple_head(head);
        for goal in [
            unrelated,
            Formula::kind(value.clone(), TypeKind::Tuple),
            Formula::kind(value.clone(), TypeKind::Boolean).negate(),
        ] {
            let Outcome::Entailed(proof) = context.prove(goal.clone(), Budget::default()) else {
                panic!("{goal}")
            };
            context.verify_proof(&proof, Budget::default()).unwrap();
            assert!(
                Context::default()
                    .verify_proof(&proof, Budget::default())
                    .is_err()
            );
            assert!(proof.to_string().contains("(tuple-heads"));
        }
        let rigid = Term::Rigid {
            declaration: DeclarationId {
                package: 81,
                local: 1,
            },
            sort: Sort::Type,
        };
        let mut linked = context.fork();
        linked.assume(Formula::equal(rigid.clone(), value.clone()));
        assert!(matches!(
            linked.prove(Formula::kind(rigid, TypeKind::Tuple), Budget::default()),
            Outcome::Entailed(_)
        ));
        // No element injectivity, representation equality, or unregistered nominal exclusion.
        let byte = Term::Primitive(Primitive::U8);
        for goal in [
            Formula::equal(value.clone(), Term::Tuple(vec![boolean.clone()])),
            Formula::equal(
                value.clone(),
                Term::Nominal {
                    declaration: DeclarationId {
                        package: 81,
                        local: 2,
                    },
                    arguments: vec![],
                },
            )
            .negate(),
            Formula::equal(value.clone(), tuple(byte)).negate(),
        ] {
            assert!(!matches!(
                context.prove(goal, Budget::default()),
                Outcome::Entailed(_)
            ));
        }
        let nominal_head = DeclarationId {
            package: 81,
            local: 2,
        };
        let nominal = Term::Nominal {
            declaration: nominal_head,
            arguments: vec![],
        };
        let mut registered = context.fork();
        registered.admit_nominal_constructor(nominal_head);
        for goal in [
            Formula::equal(value.clone(), nominal.clone()).negate(),
            Formula::kind(nominal, TypeKind::Tuple).negate(),
        ] {
            let Outcome::Entailed(proof) = registered.prove(goal, Budget::default()) else {
                panic!("nominal distinction")
            };
            registered.verify_proof(&proof, Budget::default()).unwrap();
            assert!(context.verify_proof(&proof, Budget::default()).is_err());
        }
        assert!(matches!(
            context.prove(
                Formula::kind(value.clone(), TypeKind::Tuple),
                Budget {
                    steps: 0,
                    ..Default::default()
                }
            ),
            Outcome::Unknown { .. }
        ));
        assert!(matches!(
            context.prove(Formula::kind(value, TypeKind::Tuple), Budget::default()),
            Outcome::Entailed(_)
        ));
    }

    #[test]
    fn distinct_runtime_identities_and_lift_heads_separate_properly() {
        let box_head = DeclarationId {
            package: 82,
            local: 1,
        };
        let alloc_head = DeclarationId {
            package: 82,
            local: 2,
        };
        let alloc_ty = Term::Nominal {
            declaration: alloc_head,
            arguments: vec![],
        };
        let boolean = Term::Primitive(Primitive::Bool);
        let runtime_a = Term::Runtime(nir::RuntimeId {
            instance: 5,
            local: 1,
        });
        let runtime_b = Term::Runtime(nir::RuntimeId {
            instance: 5,
            local: 2,
        });
        let box_a = Term::Nominal {
            declaration: box_head,
            arguments: vec![boolean.clone(), alloc_ty.clone(), runtime_a.clone()],
        };
        let box_b = Term::Nominal {
            declaration: box_head,
            arguments: vec![boolean.clone(), alloc_ty, runtime_b],
        };
        let mut context = Context::default();
        context.admit_nominal_constructor(box_head);

        let same_goal = Formula::equal(box_a.clone(), box_a.clone());
        assert!(matches!(
            context.prove(same_goal, Budget::default()),
            Outcome::Entailed(_)
        ));
        let diff_eq = Formula::equal(box_a.clone(), box_b.clone());
        assert!(matches!(
            context.prove(diff_eq.clone(), Budget::default()),
            Outcome::NotEntailed(_)
        ));
        let Outcome::Entailed(proof) = context.prove(diff_eq.negate(), Budget::default()) else {
            panic!("distinct RuntimeId arguments should entail inequality");
        };
        context.verify_proof(&proof, Budget::default()).unwrap();

        let lift_ptr = Term::Lift(Box::new(Term::Pointer(Box::new(boolean.clone()))));
        let raw_ptr = Term::Pointer(Box::new(boolean));
        assert!(distinct_outer_type_heads(&lift_ptr, &raw_ptr));
    }

    #[test]
    fn open_runtime_equality_assumptions_validate_witnesses_and_structural_view() {
        let id_head = DeclarationId {
            package: 83,
            local: 1,
        };
        let alloc_decl = DeclarationId {
            package: 83,
            local: 2,
        };
        let t_decl = DeclarationId {
            package: 83,
            local: 3,
        };
        let alloc_param = Term::Rigid {
            declaration: alloc_decl,
            sort: Sort::Runtime,
        };
        let default_rt = Term::Runtime(nir::RuntimeId {
            instance: 9,
            local: 1,
        });
        let id_alloc = Term::Nominal {
            declaration: id_head,
            arguments: vec![alloc_param],
        };
        let id_default = Term::Nominal {
            declaration: id_head,
            arguments: vec![default_rt.clone()],
        };
        let t_param = Term::Rigid {
            declaration: t_decl,
            sort: Sort::Type,
        };

        // Positive branch: Id<allocator> == Id<DefaultAllocator.default>
        let mut eq_ctx = Context::default();
        eq_ctx.admit_nominal_constructor(id_head);
        eq_ctx.assume(Formula::equal(id_alloc.clone(), id_default.clone()));
        let Outcome::NotEntailed(witness) = eq_ctx.prove(
            Formula::equal(t_param.clone(), id_alloc.clone()),
            Budget::default(),
        ) else {
            panic!("unrelated type equality under open runtime equation must produce witness");
        };
        assert_eq!(witness.runtimes.get(&alloc_decl), Some(&default_rt));
        eq_ctx.verify_witness(&witness, Budget::default()).unwrap();
        assert!(matches!(
            eq_ctx.structural_view(&t_param, Budget::default()),
            Ok(None)
        ));

        // Negative branch: Id<allocator> != Id<DefaultAllocator.default>
        let mut neq_ctx = Context::default();
        neq_ctx.admit_nominal_constructor(id_head);
        neq_ctx.assume(Formula::equal(id_alloc.clone(), id_default).negate());
        let Outcome::NotEntailed(witness) = neq_ctx.prove(
            Formula::equal(t_param.clone(), id_alloc),
            Budget::default(),
        ) else {
            panic!("unrelated type equality under open runtime disequation must produce witness");
        };
        assert_ne!(witness.runtimes.get(&alloc_decl), Some(&default_rt));
        assert!(matches!(
            witness.runtimes.get(&alloc_decl),
            Some(Term::Runtime(_))
        ));
        neq_ctx.verify_witness(&witness, Budget::default()).unwrap();
        assert!(matches!(
            neq_ctx.structural_view(&t_param, Budget::default()),
            Ok(None)
        ));
    }

    #[test]
    fn formula_has_bound_or_hole_detects_nested_frame_references() {
        let bool_ty = Term::Primitive(Primitive::Bool);
        let rigid = Term::Rigid {
            declaration: DeclarationId {
                package: 1,
                local: 1,
            },
            sort: Sort::Type,
        };
        let bound = Term::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        };
        let hole = Term::Hole {
            index: 7,
            sort: Sort::ComptimeValue,
        };
        let fn_with_bound = Term::Function {
            parameters: vec![nir::Parameter {
                sort: Sort::Type,
                ty: bool_ty.clone(),
            }],
            result: Box::new(bound),
        };
        let snap_with_hole = Term::ClosureSnapshot {
            factory: DeclarationId {
                package: 1,
                local: 2,
            },
            arguments: vec![Term::Pointer(Box::new(hole))],
        };
        let iface = DeclarationId {
            package: 1,
            local: 3,
        };

        assert!(!Formula::True.has_bound_or_hole());
        assert!(!Formula::equal(rigid.clone(), bool_ty.clone()).has_bound_or_hole());
        assert!(!Formula::kind(rigid.clone(), TypeKind::Tuple).has_bound_or_hole());
        assert!(
            !Formula::Trait(TraitQuery {
                interface: iface,
                subject: rigid.clone(),
                arguments: vec![bool_ty.clone()],
            })
            .has_bound_or_hole()
        );

        assert!(Formula::equal(fn_with_bound.clone(), bool_ty.clone()).has_bound_or_hole());
        assert!(
            Formula::And(vec![
                Formula::equal(rigid.clone(), bool_ty),
                Formula::Or(vec![Formula::kind(fn_with_bound, TypeKind::Tuple).negate()]),
            ])
            .has_bound_or_hole()
        );
        assert!(
            Formula::Trait(TraitQuery {
                interface: iface,
                subject: rigid,
                arguments: vec![snap_with_hole],
            })
            .has_bound_or_hole()
        );
    }

    #[test]
    fn finite_tree_acyclicity_proves_structural_self_containment_distinct() {
        let id = |local| DeclarationId { package: 95, local };
        let rigid = |local| Term::Rigid {
            declaration: id(local),
            sort: Sort::Type,
        };
        let r = rigid(1);
        let a = rigid(2);
        let b = rigid(3);
        let nominal_head = id(10);
        let bool_ty = Term::Primitive(Primitive::Bool);

        let mut context = Context::default();
        context.admit_nominal_constructor(nominal_head);

        for larger in [
            Term::Pointer(Box::new(r.clone())),
            Term::Optional(Box::new(r.clone())),
            Term::Lift(Box::new(r.clone())),
            Term::Tuple(vec![r.clone(), bool_ty.clone()]),
            Term::Nominal {
                declaration: nominal_head,
                arguments: vec![r.clone()],
            },
            Term::ErrorResult {
                errors: vec![r.clone()],
                result: Box::new(bool_ty.clone()),
            },
        ] {
            let outcome = context.prove(
                Formula::equal(r.clone(), larger).negate(),
                Budget::default(),
            );
            let Outcome::Entailed(proof) = outcome else {
                panic!("expected structural cycle refutation, got {outcome}");
            };
            context.verify_proof(&proof, Budget::default()).unwrap();
        }

        let mut transitive = context.fork();
        transitive.assume(Formula::equal(
            a.clone(),
            Term::Pointer(Box::new(b.clone())),
        ));
        let Outcome::Entailed(proof) = transitive.prove(
            Formula::equal(b, Term::Pointer(Box::new(a))).negate(),
            Budget::default(),
        ) else {
            panic!("two-step pointer cycle must be refuted");
        };
        transitive.verify_proof(&proof, Budget::default()).unwrap();
    }

    #[test]
    fn finite_tree_acyclicity_preserves_flattening_and_opaque_heads() {
        let id = |local| DeclarationId { package: 96, local };
        let r = Term::Rigid {
            declaration: id(1),
            sort: Sort::Type,
        };
        let io_err = Term::Nominal {
            declaration: id(2),
            arguments: vec![],
        };
        let err_wrap = Term::ErrorResult {
            errors: vec![io_err.clone()],
            result: Box::new(r.clone()),
        };
        let nf = Term::NormalForm {
            head: id(3),
            sort: Sort::Type,
            arguments: vec![r.clone()],
        };
        let assoc = Term::AssociatedType {
            origin: Box::new(nir::AssociatedTypeOrigin {
                interface: id(4),
                member: id(5),
            }),
            arguments: vec![],
            subject: Box::new(r.clone()),
        };
        let unregistered_nominal = Term::Nominal {
            declaration: id(6),
            arguments: vec![r.clone()],
        };
        let eff_wrap = Term::Computation {
            effects: vec![nir::effects::Operation {
                declaration: id(7),
                arguments: vec![],
            }],
            result: Box::new(r.clone()),
        };

        let context = Context::default();
        for term in [err_wrap, eff_wrap, nf, assoc, unregistered_nominal] {
            let outcome =
                context.prove(Formula::equal(r.clone(), term).negate(), Budget::default());
            assert!(
                !matches!(outcome, Outcome::Entailed(_)),
                "must not falsely refute flattening or opaque self-reference: {outcome}"
            );
        }

        let unit_eq = Formula::equal(Term::Primitive(Primitive::Unit), Term::Tuple(vec![]));
        let mut with_unit = context.fork();
        with_unit.assume(unit_eq.clone());
        assert!(!matches!(
            with_unit.prove(Formula::False, Budget::default()),
            Outcome::Entailed(_)
        ));
        assert!(!matches!(
            context.prove(unit_eq.negate(), Budget::default()),
            Outcome::Entailed(_)
        ));
    }

    #[test]
    fn boolean_conflict_with_missing_atom_returns_invalid_without_panicking() {
        let rigid = Term::Rigid {
            declaration: DeclarationId {
                package: 77,
                local: 1,
            },
            sort: Sort::Type,
        };
        let formula = Formula::equal(rigid, Term::Primitive(Primitive::Bool));
        let context = Context::default();
        let terms = Terms::default();
        let mut search = Search {
            boolean: None,
            theory_state: None,
            learned: learning::Clauses::default(),
            context: &context,
            formula: &formula,
            atoms: &[],
            terms: &terms,
            steps: 1000,
            max_depth: 128,
        };
        assert_eq!(
            search.check_tree(&ProofTree::BooleanConflict, &mut [], 0),
            Err(ProofError::Invalid)
        );
    }

    #[test]
    fn trait_irrelevance_and_synthetic_nominal_witnesses_are_sound() {
        let id = |local| DeclarationId { package: 78, local };
        let rigid = |local| Term::Rigid {
            declaration: id(local),
            sort: Sort::Type,
        };
        let t = rigid(1);
        let u = rigid(2);
        let trait_atom = Formula::Trait(TraitQuery {
            interface: id(10),
            subject: u.clone(),
            arguments: vec![],
        });

        // Irrelevant `Trait` in goal/assumption must not block concrete refutation.
        let mut ctx = Context::default();
        ctx.assume(Formula::Or(vec![
            Formula::equal(t.clone(), Term::Primitive(Primitive::U8)),
            trait_atom.clone(),
        ]));
        let Outcome::NotEntailed(witness) = ctx.prove(
            Formula::And(vec![
                trait_atom.clone(),
                Formula::equal(t.clone(), Term::Primitive(Primitive::U32)),
            ]),
            Budget::default(),
        ) else {
            panic!("irrelevant trait should still refute T == u32");
        };
        ctx.verify_witness(&witness, Budget::default()).unwrap();

        // Positively required `Trait` assumption must stay `Unknown`, never `NotEntailed`.
        let mut dependent = Context::default();
        dependent.assume(trait_atom);
        assert!(matches!(
            dependent.prove(
                Formula::equal(t.clone(), Term::Primitive(Primitive::U32)),
                Budget::default(),
            ),
            Outcome::Unknown { .. }
        ));

        // Synthetic nullary nominal witnesses allow `Context::prove` to refute
        // unpopulated nominal kinds while keeping `search_type_inputs` `Unknown`.
        let mut nom_ctx = Context::default();
        nom_ctx.assume(Formula::kind(
            t.clone(),
            TypeKind::Nominal(nir::NominalKind::Struct),
        ));
        nom_ctx.assume(Formula::kind(
            u.clone(),
            TypeKind::Nominal(nir::NominalKind::Struct),
        ));
        nom_ctx.assume(Formula::equal(t.clone(), u.clone()).negate());
        let Outcome::NotEntailed(nom_witness) = nom_ctx.prove(Formula::False, Budget::default())
        else {
            panic!("Context::prove should synthesize fresh distinct struct nominals");
        };
        assert_ne!(nom_witness.types[&id(1)], nom_witness.types[&id(2)]);
        assert!(!nom_witness.synthetic_nominals.is_empty());
        nom_ctx
            .verify_witness(&nom_witness, Budget::default())
            .unwrap();
        assert!(matches!(
            Context::default().search_type_inputs(
                &[id(1)],
                Formula::kind(t, TypeKind::Nominal(nir::NominalKind::Struct)),
                &mut Budget::default(),
            ),
            TypeInputOutcome::Unknown(_)
        ));
    }

    #[test]
    fn priority_atoms_head_shape_int_congruent_and_rows_enforce_soundness() {
        let id = |local| DeclarationId { package: 79, local };
        let rigid = |local| Term::Rigid {
            declaration: id(local),
            sort: Sort::Type,
        };
        let int_var = |local, offset| IntegerTerm::variable(id(local), offset);

        // A06 HasHeadShape: direct structural head without blind propagation across Eq.
        let nf = Term::NormalForm {
            head: id(100),
            sort: Sort::Type,
            arguments: vec![Term::Primitive(Primitive::U8)],
        };
        let mut hs_ctx = Context::default();
        hs_ctx.admit_congruence(id(100));
        hs_ctx.assume(Formula::equal(nf.clone(), Term::Primitive(Primitive::U8)));
        hs_ctx.assume(Formula::has_head_shape(nf.clone(), id(100)));
        assert!(matches!(
            hs_ctx.prove(
                Formula::has_head_shape(Term::Primitive(Primitive::U8), id(100)),
                Budget::default(),
            ),
            Outcome::NotEntailed(_)
        ));
        let Outcome::Entailed(proof) = hs_ctx.prove(
            Formula::has_head_shape(nf.clone(), id(100)),
            Budget::default(),
        ) else {
            panic!("direct HasHeadShape should entail itself");
        };
        hs_ctx.verify_proof(&proof, Budget::default()).unwrap();
        assert!(matches!(
            hs_ctx.prove(Formula::has_head_shape(nf, id(101)), Budget::default()),
            Outcome::NotEntailed(_)
        ));
        // Conflicting head claims on the same term entail False.
        let mut clash = Context::default();
        clash.assume(Formula::has_head_shape(rigid(1), id(100)));
        clash.assume(Formula::has_head_shape(rigid(1), id(101)));
        let Outcome::Entailed(p) = clash.prove(Formula::False, Budget::default()) else {
            panic!("distinct head shapes on same term conflict");
        };
        clash.verify_proof(&p, Budget::default()).unwrap();

        // A13 IntCongruent: IllFormed on non-positive m; CRT + IntLe bounds + witnesses.
        let bad_mod = Context::default().prove(
            Formula::int_congruent(int_var(20, 0), 0, 0),
            Budget::default(),
        );
        assert!(matches!(bad_mod, Outcome::IllFormed(_)));

        let mut int_ctx = Context::default();
        int_ctx.assume(Formula::int_le(IntegerTerm::constant(0), int_var(21, 0)));
        int_ctx.assume(Formula::int_le(int_var(21, 0), IntegerTerm::constant(2)));
        int_ctx.assume(Formula::int_congruent(int_var(21, 0), 1, 2));
        let Outcome::NotEntailed(int_witness) = int_ctx.prove(Formula::False, Budget::default())
        else {
            panic!("0 <= x <= 2 and x == 1 mod 2 has witness x = 1");
        };
        assert_eq!(int_witness.integers[&id(21)], 1);
        int_ctx
            .verify_witness(&int_witness, Budget::default())
            .unwrap();

        let mut crt_unsat = Context::default();
        crt_unsat.assume(Formula::int_congruent(int_var(22, 0), 0, 2));
        crt_unsat.assume(Formula::int_congruent(int_var(22, 0), 1, 4));
        let Outcome::Entailed(crt_proof) = crt_unsat.prove(Formula::False, Budget::default())
        else {
            panic!("mod 2 == 0 and mod 4 == 1 conflict");
        };
        crt_unsat
            .verify_proof(&crt_proof, Budget::default())
            .unwrap();

        // A16-A18 RowContains / RowSubset / RowDisjoint: open tail never infers absence.
        let err_a = Term::Nominal {
            declaration: id(200),
            arguments: vec![],
        };
        let err_b = Term::Nominal {
            declaration: id(201),
            arguments: vec![],
        };
        let mut open_row_ctx = Context::default();
        open_row_ctx.admit_nominal_kind(id(200), nir::NominalKind::Enum);
        open_row_ctx.admit_nominal_kind(id(201), nir::NominalKind::Enum);
        let open_row = Term::error_result(vec![err_a.clone()], rigid(3));
        assert!(matches!(
            open_row_ctx.prove(
                Formula::row_contains(
                    RowKind::Error,
                    open_row.clone(),
                    RowLabel::Error(err_b.clone()),
                )
                .negate(),
                Budget::default(),
            ),
            Outcome::Unknown { .. } | Outcome::NotEntailed(_)
        ));
        // Closed tail refutes absence cleanly.
        let closed_row = Term::error_result(vec![err_a.clone()], Term::Primitive(Primitive::U32));
        let Outcome::Entailed(row_proof) = open_row_ctx.prove(
            Formula::row_contains(
                RowKind::Error,
                closed_row.clone(),
                RowLabel::Error(err_b.clone()),
            )
            .negate(),
            Budget::default(),
        ) else {
            panic!("closed error row without ErrB entails absence of ErrB");
        };
        open_row_ctx
            .verify_proof(&row_proof, Budget::default())
            .unwrap();

        // RowSubset + RowContains monotonicity and RowDisjoint conflict.
        let mut sub_ctx = Context::default();
        sub_ctx.assume(Formula::row_contains(
            RowKind::Error,
            rigid(4),
            RowLabel::Error(err_a.clone()),
        ));
        sub_ctx.assume(Formula::row_subset(rigid(4), rigid(5)));
        let Outcome::Entailed(sub_proof) = sub_ctx.prove(
            Formula::row_contains(RowKind::Error, rigid(5), RowLabel::Error(err_a.clone())),
            Budget::default(),
        ) else {
            panic!("l in R and R <= S entails l in S");
        };
        sub_ctx.verify_proof(&sub_proof, Budget::default()).unwrap();

        let mut disj_ctx = Context::default();
        disj_ctx.assume(Formula::row_disjoint(
            Term::error_result(vec![err_a.clone()], Term::Primitive(Primitive::U32)),
            Term::error_result(vec![err_b.clone()], Term::Primitive(Primitive::U32)),
        ));
        let Outcome::Entailed(disj_proof) = disj_ctx.prove(
            Formula::row_disjoint(
                closed_row,
                Term::error_result(vec![err_b], Term::Primitive(Primitive::Bool)),
            ),
            Budget::default(),
        ) else {
            panic!("distinct closed error rows are disjoint");
        };
        disj_ctx
            .verify_proof(&disj_proof, Budget::default())
            .unwrap();
    }
}
