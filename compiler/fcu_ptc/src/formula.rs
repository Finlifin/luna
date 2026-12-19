//! Compact `TermId` / `TypeRef`-based logical formulas, atoms, `TypeKind` lattice,
//! `Budget`, and `QueryOutcome` for the FCU-native Proposition Type Checker (`fcu_ptc`).
//!
//! Strictly handles type propositions only (`AGENTS.md` §5):
//! - No program state, memory predicates, or user equality overloads.
//! - `TypeRef` carries BOTH `core: TermId` AND `env: RuntimeEnvId`.
//! - Error rows and effect rows are strictly separated atom families.
//! - Deterministic S-expression formatting never leaks thread lanes or pointers.

use std::fmt;

use semantic_pool::{
    DeclId, ExtraSlice, NominalKind, NormalFormRole, OptTermId, Primitive, PtcWorld, SemanticPool,
    Sort, SymId, TermData, TermId, TypeRef,
};

// ── Budget & QueryOutcome ────────────────────────────────────────────────────

/// Deterministic resource budget for PTC queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Budget {
    /// Maximum solver work units (propagations, theory checks, graph relaxations).
    pub steps: usize,
    /// Maximum CDCL search decision depth / recursion nesting depth.
    pub max_depth: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            steps: 200_000,
            max_depth: 64,
        }
    }
}

impl Budget {
    #[inline]
    pub const fn new(steps: usize, max_depth: usize) -> Self {
        Self { steps, max_depth }
    }

    #[inline]
    pub fn consume(&mut self, cost: usize) -> Result<(), QueryOutcome> {
        match self.steps.checked_sub(cost) {
            Some(rem) => {
                self.steps = rem;
                Ok(())
            }
            None => {
                self.steps = 0;
                Err(QueryOutcome::BudgetExhausted)
            }
        }
    }

    #[inline]
    pub fn tick(&mut self) -> Result<(), QueryOutcome> {
        self.consume(1)
    }
}

/// Deterministic outcome of a PTC entailment or satisfiability query.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QueryOutcome {
    /// Proposition is provably valid (entailed by context + world) or satisfiable (for `is_satisfiable`).
    Valid,
    /// Proposition is provably refuted (its negation is entailed / unsatisfiable).
    Refuted,
    /// Undecided given open/abstract terms or incomplete theory — NEVER a negative proof!
    Unknown,
    /// Deterministic resource budget (`steps` or `max_depth`) exhausted.
    BudgetExhausted,
}

impl QueryOutcome {
    #[inline]
    pub const fn is_valid(self) -> bool {
        matches!(self, Self::Valid)
    }

    #[inline]
    pub const fn is_refuted(self) -> bool {
        matches!(self, Self::Refuted)
    }

    #[inline]
    pub const fn is_unknown(self) -> bool {
        matches!(self, Self::Unknown)
    }

    #[inline]
    pub const fn is_budget_exhausted(self) -> bool {
        matches!(self, Self::BudgetExhausted)
    }
}

impl fmt::Display for QueryOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Valid => "(query-outcome valid)",
            Self::Refuted => "(query-outcome refuted)",
            Self::Unknown => "(query-outcome unknown)",
            Self::BudgetExhausted => "(query-outcome budget-exhausted)",
        })
    }
}

// ── Comparison, Compatibility, Match & Row Kinds ─────────────────────────────

/// Integer comparison operators for `Atom::IntCmp`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CmpOp {
    Lt = 0,
    Le = 1,
    Eq = 2,
    Ne = 3,
    Ge = 4,
    Gt = 5,
}

impl CmpOp {
    #[inline]
    pub const fn negate(self) -> Self {
        match self {
            Self::Lt => Self::Ge,
            Self::Le => Self::Gt,
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Ge => Self::Lt,
            Self::Gt => Self::Le,
        }
    }

    #[inline]
    pub const fn flip(self) -> Self {
        match self {
            Self::Lt => Self::Gt,
            Self::Le => Self::Ge,
            Self::Eq => Self::Eq,
            Self::Ne => Self::Ne,
            Self::Ge => Self::Le,
            Self::Gt => Self::Lt,
        }
    }

    #[inline]
    pub const fn eval_i128(self, a: i128, b: i128) -> bool {
        match self {
            Self::Lt => a < b,
            Self::Le => a <= b,
            Self::Eq => a == b,
            Self::Ne => a != b,
            Self::Ge => a >= b,
            Self::Gt => a > b,
        }
    }
}

impl fmt::Display for CmpOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Ge => ">=",
            Self::Gt => ">",
        })
    }
}

/// Domain for `Atom::Compatible`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CompatibilityDomain {
    Type = 0,
    Value = 1,
}

impl fmt::Display for CompatibilityDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Type => "type",
            Self::Value => "value",
        })
    }
}

/// Domain for `Atom::Matches`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MatchDomain {
    Type = 0,
    Value = 1,
}

impl fmt::Display for MatchDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Type => "type",
            Self::Value => "value",
        })
    }
}

/// Structural pattern for `Atom::Matches` (never produces variable bindings).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MatchPattern {
    Wild,
    Exact(TermId),
    Head(DeclId),
    Tuple(Vec<MatchPattern>),
    Or(Vec<MatchPattern>),
}

/// Row domain discriminator (error rows and effect rows are strictly disjoint).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RowKind {
    Error = 0,
    Effect = 1,
}

impl fmt::Display for RowKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Error => "error-row",
            Self::Effect => "effect-row",
        })
    }
}

// ── TypeKind Classification Lattice ──────────────────────────────────────────

/// Audited Flurry type-classification lattice.
///
/// Lattice structure:
/// - `SignedInteger => Integer`
/// - `UnsignedInteger => Integer`
/// - All other pairs are mutually disjoint (`!a.implies(b) && !b.implies(a)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TypeKind {
    Boolean,
    Char,
    Symbol,
    Integer,
    SignedInteger,
    UnsignedInteger,
    FloatingPoint,
    Nominal(NominalKind),
    Record,
    Union,
    Module,
    Tuple,
    Pointer,
    Function,
}

impl TypeKind {
    /// Whether holding `self` implies holding `other`.
    #[inline]
    pub const fn implies(self, other: Self) -> bool {
        match (self, other) {
            (Self::Boolean, Self::Boolean)
            | (Self::Char, Self::Char)
            | (Self::Symbol, Self::Symbol)
            | (Self::Integer, Self::Integer)
            | (Self::SignedInteger, Self::SignedInteger)
            | (Self::UnsignedInteger, Self::UnsignedInteger)
            | (Self::FloatingPoint, Self::FloatingPoint)
            | (Self::Record, Self::Record)
            | (Self::Union, Self::Union)
            | (Self::Module, Self::Module)
            | (Self::Tuple, Self::Tuple)
            | (Self::Pointer, Self::Pointer)
            | (Self::Function, Self::Function) => true,
            (Self::Nominal(a), Self::Nominal(b)) => (a as u8) == (b as u8),
            (Self::Nominal(NominalKind::Union), Self::Union)
            | (Self::Union, Self::Nominal(NominalKind::Union)) => true,
            (Self::SignedInteger | Self::UnsignedInteger, Self::Integer) => true,
            _ => false,
        }
    }

    /// Whether `self` and `other` cannot both hold for the same type.
    #[inline]
    pub const fn disjoint(self, other: Self) -> bool {
        !self.implies(other) && !other.implies(self)
    }

    /// Logical consequence of `(self == truth)` for `query`.
    #[inline]
    pub const fn consequence(self, truth: bool, query: Self) -> Option<bool> {
        if truth && self.implies(query) {
            Some(true)
        } else if (truth && self.disjoint(query)) || (!truth && query.implies(self)) {
            Some(false)
        } else {
            None
        }
    }

    /// Evaluate `self` on a `TermId` using `PtcWorld` (checks `NormalFormRole::Tuple` and `nominal_kind`).
    pub fn evaluate_in<W: PtcWorld + ?Sized>(self, world: &mut W, ty: TermId) -> Option<bool> {
        let data = world.pool().view(ty);
        match data {
            TermData::NormalForm {
                head,
                sort: Sort::Type,
                args,
            } => {
                if world.normal_form_role(head) == Some(NormalFormRole::Tuple)
                    && matches!(args.as_slice(), [input] if world.pool().sort(*input) == Sort::ComptimeValue)
                {
                    return Some(Self::Tuple.implies(self));
                }
                if matches!(
                    world.normal_form_role(head),
                    Some(
                        NormalFormRole::List
                            | NormalFormRole::Array
                            | NormalFormRole::MaybeUninitStorage
                            | NormalFormRole::ManuallyDropStorage
                            | NormalFormRole::SimdVector
                    )
                ) {
                    return Some(false);
                }
                None
            }
            TermData::Nominal { decl, .. } => world
                .nominal_kind(decl)
                .map(|k| Self::Nominal(k).implies(self)),
            _ => self.evaluate_term_data(&data),
        }
    }

    /// Evaluate `self` purely from `TermData` without declaration lookup.
    pub fn evaluate_term_data(self, data: &TermData) -> Option<bool> {
        let actual = match data {
            TermData::Primitive(Primitive::Bool) => Self::Boolean,
            TermData::Primitive(Primitive::Char) => Self::Char,
            TermData::Primitive(Primitive::Symbol) => Self::Symbol,
            TermData::Primitive(
                Primitive::I8
                | Primitive::I16
                | Primitive::I32
                | Primitive::I64
                | Primitive::I128
                | Primitive::SizedInt { signed: true, .. }
                | Primitive::Isize,
            ) => Self::SignedInteger,
            TermData::Primitive(
                Primitive::U8
                | Primitive::U16
                | Primitive::U32
                | Primitive::U64
                | Primitive::U128
                | Primitive::SizedInt { signed: false, .. }
                | Primitive::Usize,
            ) => Self::UnsignedInteger,
            TermData::Primitive(Primitive::Integer) => {
                if matches!(self, Self::SignedInteger | Self::UnsignedInteger) {
                    return None;
                }
                Self::Integer
            }
            TermData::Primitive(
                Primitive::Float
                | Primitive::F16
                | Primitive::Bf16
                | Primitive::F32
                | Primitive::F64,
            ) => Self::FloatingPoint,
            TermData::Primitive(Primitive::Unit) => return None,
            TermData::Primitive(_) => return Some(false),
            TermData::Tuple(_) => Self::Tuple,
            TermData::Record(_) => Self::Record,
            TermData::Optional(_)
            | TermData::Lift(_)
            | TermData::ErrorResult { .. }
            | TermData::Computation { .. }
            | TermData::DomainMarker(_) => return Some(false),
            TermData::Pointer(_) => Self::Pointer,
            TermData::Function { .. }
            | TermData::ComptimeFunction(_)
            | TermData::NormalFormFunction { .. }
            | TermData::UnsafeFunction(_)
            | TermData::PureFunction(_)
            | TermData::AbiFunction { .. } => Self::Function,
            _ => return None,
        };
        Some(actual.implies(self))
    }
}

impl fmt::Display for TypeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Boolean => f.write_str("boolean"),
            Self::Char => f.write_str("char"),
            Self::Symbol => f.write_str("symbol"),
            Self::Integer => f.write_str("integer"),
            Self::SignedInteger => f.write_str("signed-integer"),
            Self::UnsignedInteger => f.write_str("unsigned-integer"),
            Self::FloatingPoint => f.write_str("floating-point"),
            Self::Nominal(NominalKind::Struct) => f.write_str("struct"),
            Self::Nominal(NominalKind::Enum) => f.write_str("enum"),
            Self::Nominal(NominalKind::Newtype) => f.write_str("newtype"),
            Self::Nominal(NominalKind::Union) => f.write_str("union"),
            Self::Record => f.write_str("record"),
            Self::Union => f.write_str("union"),
            Self::Module => f.write_str("module"),
            Self::Tuple => f.write_str("tuple"),
            Self::Pointer => f.write_str("pointer"),
            Self::Function => f.write_str("function"),
        }
    }
}

// ── Atomic Propositions & Boolean Formulas ───────────────────────────────────

/// Compact `TermId` / `TypeRef`-based atomic type proposition.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Atom {
    /// Full runtime-dependent type equality (requires BOTH `core` AND `env` equivalence).
    TypeEq(TypeRef, TypeRef),
    /// Explicit type disequality (semantic negation of `TypeEq`).
    TypeNeq(TypeRef, TypeRef),
    /// Directional subtyping `sub <: sup` (Never <: T, T <: ?T, PureFn <: Fn, error widening).
    Subtype(TypeRef, TypeRef),
    /// Partial-information compatibility (reflexive, symmetric, EUF-congruent, NOT transitive).
    Compatible {
        domain: CompatibilityDomain,
        left: TypeRef,
        right: TypeRef,
    },
    /// Logical trait bound `subject :- interface<args...>`.
    HasTrait {
        subject: TermId,
        interface: DeclId,
        args: ExtraSlice,
    },
    /// Type classification predicate `kind(subject)`.
    HasKind(TermId, TypeKind),
    /// Structural/nominal field membership with optional expected field type.
    HasField {
        subject: TermId,
        field: SymId,
        field_ty: OptTermId,
    },
    /// Integer comparison (`<`, `<=`, `==`, `!=`, `>=`, `>`) over integer/comptime terms.
    IntCmp(CmpOp, TermId, TermId),
    /// Integer modular congruence `term ≡ remainder (mod modulus)` (`modulus > 0`).
    IntCongruent {
        term: TermId,
        remainder: i128,
        modulus: i128,
    },
    /// BitVec width equality constraint (`width(left) == width(right)`).
    BitVecWidthEq(TermId, TermId),
    /// Unsigned fixed-width bit-vector comparison `left <=_u right` at `width` bits.
    BvUnsignedLe {
        left: TermId,
        right: TermId,
        width: u32,
    },
    /// Signed two's-complement bit-vector comparison `left <=_s right` at `width` bits.
    BvSignedLe {
        left: TermId,
        right: TermId,
        width: u32,
    },
    /// Error row subset `errors(left) ⊆ errors(right)` (strictly separate from effect rows).
    ErrorRowSubset(TermId, TermId),
    /// Error row disjointness `errors(left) ∩ errors(right) = ∅`.
    ErrorRowDisjoint(TermId, TermId),
    /// Error row membership `label ∈ errors(row)`.
    ErrorRowContains { row: TermId, label: TermId },
    /// Effect row subset `effects(left) ⊆ effects(right)` (strictly separate from error rows).
    EffectRowSubset(TermId, TermId),
    /// Effect row disjointness `effects(left) ∩ effects(right) = ∅`.
    EffectRowDisjoint(TermId, TermId),
    /// Effect row membership `op(args) ∈ effects(row)`.
    EffectRowContains {
        row: TermId,
        op: DeclId,
        args: ExtraSlice,
    },
    /// Runtime layout predicate: `subject` is unsized / dynamically sized.
    NotSized(TermId),
    /// Structural pattern-matching predicate (produces no variable bindings).
    Matches {
        domain: MatchDomain,
        subject: TermId,
        pattern: MatchPattern,
    },
}

/// Propositional Boolean formula over `Atom`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Formula {
    True,
    False,
    Atom(Atom),
    Not(Box<Formula>),
    And(Vec<Formula>),
    Or(Vec<Formula>),
    Implies(Box<Formula>, Box<Formula>),
}

impl Formula {
    #[inline]
    pub fn atom(atom: Atom) -> Self {
        Self::Atom(atom)
    }

    #[inline]
    pub fn type_eq(left: TypeRef, right: TypeRef) -> Self {
        Self::Atom(Atom::TypeEq(left, right))
    }

    #[inline]
    pub fn term_eq(left: TermId, right: TermId) -> Self {
        Self::Atom(Atom::TypeEq(
            TypeRef::from_closed(left),
            TypeRef::from_closed(right),
        ))
    }

    #[inline]
    pub fn type_neq(left: TypeRef, right: TypeRef) -> Self {
        Self::Atom(Atom::TypeNeq(left, right))
    }

    #[inline]
    pub fn term_neq(left: TermId, right: TermId) -> Self {
        Self::Atom(Atom::TypeNeq(
            TypeRef::from_closed(left),
            TypeRef::from_closed(right),
        ))
    }

    #[inline]
    pub fn subtype(sub: TypeRef, sup: TypeRef) -> Self {
        Self::Atom(Atom::Subtype(sub, sup))
    }

    #[inline]
    pub fn term_subtype(sub: TermId, sup: TermId) -> Self {
        Self::Atom(Atom::Subtype(
            TypeRef::from_closed(sub),
            TypeRef::from_closed(sup),
        ))
    }

    #[inline]
    pub fn compatible(domain: CompatibilityDomain, left: TypeRef, right: TypeRef) -> Self {
        Self::Atom(Atom::Compatible {
            domain,
            left,
            right,
        })
    }

    #[inline]
    pub fn has_trait(subject: TermId, interface: DeclId, args: ExtraSlice) -> Self {
        Self::Atom(Atom::HasTrait {
            subject,
            interface,
            args,
        })
    }

    #[inline]
    pub fn has_kind(subject: TermId, kind: TypeKind) -> Self {
        Self::Atom(Atom::HasKind(subject, kind))
    }

    #[inline]
    pub fn has_field(subject: TermId, field: SymId, field_ty: OptTermId) -> Self {
        Self::Atom(Atom::HasField {
            subject,
            field,
            field_ty,
        })
    }

    #[inline]
    pub fn int_cmp(op: CmpOp, left: TermId, right: TermId) -> Self {
        Self::Atom(Atom::IntCmp(op, left, right))
    }

    #[inline]
    pub fn int_congruent(term: TermId, remainder: i128, modulus: i128) -> Self {
        Self::Atom(Atom::IntCongruent {
            term,
            remainder,
            modulus,
        })
    }

    #[inline]
    pub fn bv_width_eq(left: TermId, right: TermId) -> Self {
        Self::Atom(Atom::BitVecWidthEq(left, right))
    }

    #[inline]
    pub fn bv_unsigned_le(left: TermId, right: TermId, width: u32) -> Self {
        Self::Atom(Atom::BvUnsignedLe { left, right, width })
    }

    #[inline]
    pub fn bv_signed_le(left: TermId, right: TermId, width: u32) -> Self {
        Self::Atom(Atom::BvSignedLe { left, right, width })
    }

    #[inline]
    pub fn error_row_subset(left: TermId, right: TermId) -> Self {
        Self::Atom(Atom::ErrorRowSubset(left, right))
    }

    #[inline]
    pub fn error_row_disjoint(left: TermId, right: TermId) -> Self {
        Self::Atom(Atom::ErrorRowDisjoint(left, right))
    }

    #[inline]
    pub fn error_row_contains(row: TermId, label: TermId) -> Self {
        Self::Atom(Atom::ErrorRowContains { row, label })
    }

    #[inline]
    pub fn effect_row_subset(left: TermId, right: TermId) -> Self {
        Self::Atom(Atom::EffectRowSubset(left, right))
    }

    #[inline]
    pub fn effect_row_disjoint(left: TermId, right: TermId) -> Self {
        Self::Atom(Atom::EffectRowDisjoint(left, right))
    }

    #[inline]
    pub fn effect_row_contains(row: TermId, op: DeclId, args: ExtraSlice) -> Self {
        Self::Atom(Atom::EffectRowContains { row, op, args })
    }

    #[inline]
    pub fn not_sized(subject: TermId) -> Self {
        Self::Atom(Atom::NotSized(subject))
    }

    #[inline]
    pub fn matches(domain: MatchDomain, subject: TermId, pattern: MatchPattern) -> Self {
        Self::Atom(Atom::Matches {
            domain,
            subject,
            pattern,
        })
    }

    #[inline]
    pub fn negate(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Not(inner) => *inner,
            other => Self::Not(Box::new(other)),
        }
    }

    #[inline]
    pub fn and(items: impl IntoIterator<Item = Formula>) -> Self {
        Self::And(items.into_iter().collect())
    }

    #[inline]
    pub fn or(items: impl IntoIterator<Item = Formula>) -> Self {
        Self::Or(items.into_iter().collect())
    }

    #[inline]
    pub fn implies(lhs: Formula, rhs: Formula) -> Self {
        Self::Implies(Box::new(lhs), Box::new(rhs))
    }

    /// Return `true` if any term mentioned in this formula contains a De Bruijn `Bound`
    /// or unresolved `Hole` slot.
    pub fn has_bound_or_hole(&self, pool: &SemanticPool) -> bool {
        let mut stack = vec![self];
        while let Some(f) = stack.pop() {
            match f {
                Self::True | Self::False => {}
                Self::Not(inner) => stack.push(inner),
                Self::And(items) | Self::Or(items) => stack.extend(items.iter()),
                Self::Implies(lhs, rhs) => {
                    stack.push(lhs);
                    stack.push(rhs);
                }
                Self::Atom(atom) => {
                    if atom.has_bound_or_hole(pool) {
                        return true;
                    }
                }
            }
        }
        false
    }
}

impl Atom {
    /// Return `true` if any `TermId` referenced by this atom contains `Bound` or `Hole`.
    pub fn has_bound_or_hole(&self, pool: &SemanticPool) -> bool {
        match self {
            Self::TypeEq(a, b)
            | Self::TypeNeq(a, b)
            | Self::Subtype(a, b)
            | Self::Compatible {
                left: a, right: b, ..
            } => term_has_bound_or_hole(pool, a.core) || term_has_bound_or_hole(pool, b.core),
            Self::HasTrait { subject, args, .. } => {
                term_has_bound_or_hole(pool, *subject)
                    || pool
                        .term_slice(*args)
                        .iter()
                        .any(|&t| term_has_bound_or_hole(pool, t))
            }
            Self::HasKind(t, _) | Self::NotSized(t) | Self::IntCongruent { term: t, .. } => {
                term_has_bound_or_hole(pool, *t)
            }
            Self::HasField {
                subject, field_ty, ..
            } => {
                term_has_bound_or_hole(pool, *subject)
                    || field_ty
                        .get()
                        .is_some_and(|t| term_has_bound_or_hole(pool, t))
            }
            Self::IntCmp(_, a, b)
            | Self::BitVecWidthEq(a, b)
            | Self::BvUnsignedLe {
                left: a, right: b, ..
            }
            | Self::BvSignedLe {
                left: a, right: b, ..
            }
            | Self::ErrorRowSubset(a, b)
            | Self::ErrorRowDisjoint(a, b)
            | Self::ErrorRowContains { row: a, label: b }
            | Self::EffectRowSubset(a, b)
            | Self::EffectRowDisjoint(a, b) => {
                term_has_bound_or_hole(pool, *a) || term_has_bound_or_hole(pool, *b)
            }
            Self::EffectRowContains { row, args, .. } => {
                term_has_bound_or_hole(pool, *row)
                    || pool
                        .term_slice(*args)
                        .iter()
                        .any(|&t| term_has_bound_or_hole(pool, t))
            }
            Self::Matches {
                subject, pattern, ..
            } => term_has_bound_or_hole(pool, *subject) || pattern_has_bound_or_hole(pool, pattern),
        }
    }
}

pub(crate) fn pattern_has_bound_or_hole(pool: &SemanticPool, pat: &MatchPattern) -> bool {
    let mut stack = vec![pat];
    while let Some(p) = stack.pop() {
        match p {
            MatchPattern::Wild | MatchPattern::Head(_) => {}
            MatchPattern::Exact(t) => {
                if term_has_bound_or_hole(pool, *t) {
                    return true;
                }
            }
            MatchPattern::Tuple(items) | MatchPattern::Or(items) => stack.extend(items.iter()),
        }
    }
    false
}

/// Iterative check whether `root` contains any `Bound` or `Hole` node.
pub fn term_has_bound_or_hole(pool: &SemanticPool, root: TermId) -> bool {
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(id) = stack.pop() {
        visited += 1;
        if visited > 4096 {
            return true;
        }
        match pool.view(id) {
            TermData::Bound { .. } | TermData::Hole { .. } => return true,
            TermData::Optional(x)
            | TermData::Pointer(x)
            | TermData::Lift(x)
            | TermData::ComptimeFunction(x)
            | TermData::UnsafeFunction(x)
            | TermData::PureFunction(x)
            | TermData::AbiFunction { inner: x, .. }
            | TermData::NormalFormFunction { inner: x, .. }
            | TermData::RuntimeField { base: x, .. } => stack.push(x),
            TermData::Nominal { args, .. }
            | TermData::TraitObject { args, .. }
            | TermData::NormalForm { args, .. }
            | TermData::Tuple(args)
            | TermData::ValTuple(args)
            | TermData::ClosureContextValue(args)
            | TermData::ValFunction { args, .. }
            | TermData::ValClosureSnapshot { args, .. } => stack.extend(args),
            TermData::RefinedTrait { base, args, .. } => {
                stack.push(base);
                stack.extend(args);
            }
            TermData::RefinedCallback { base, .. } => {
                stack.push(base);
            }
            TermData::Function { params, result } => {
                stack.push(result);
                for p in params {
                    stack.push(p.ty);
                }
            }
            TermData::TypeCore { holes, body } => {
                stack.push(body);
                for h in holes {
                    stack.push(h.ty);
                }
            }
            TermData::ErrorResult { errors, result } => {
                stack.push(result);
                stack.extend(errors);
            }
            TermData::DeferredErrorResult { errors, result } => {
                stack.push(errors);
                stack.push(result);
            }
            TermData::Computation { effects, result } => {
                stack.push(result);
                for op in effects {
                    stack.extend(op.args);
                }
            }
            TermData::ContextualClosure { context, signature } => {
                stack.push(context);
                stack.push(signature);
            }
            TermData::Closure {
                environment,
                signature,
            } => {
                stack.push(signature);
                stack.extend(environment);
            }
            TermData::Record(fields) | TermData::ValRecord(fields) => {
                for (_, ty) in fields {
                    stack.push(ty);
                }
            }
            TermData::FieldType { subject, field } => {
                stack.push(subject);
                stack.push(field);
            }
            TermData::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                stack.push(subject);
                stack.push(variant);
                stack.push(field);
            }
            TermData::TupleAppend { tuple, element } => {
                stack.push(tuple);
                stack.push(element);
            }
            TermData::AssociatedType { subject, args, .. }
            | TermData::AssociatedValue { subject, args, .. } => {
                stack.push(subject);
                stack.extend(args);
            }
            TermData::AssociatedTypeCall {
                subject,
                args,
                call_args,
                ..
            } => {
                stack.push(subject);
                stack.extend(args);
                stack.extend(call_args);
            }
            TermData::ComptimeCall {
                ty,
                type_args,
                args,
                ..
            } => {
                stack.push(ty);
                stack.extend(type_args);
                stack.extend(args);
            }
            TermData::CodeExpr { context, result } => {
                stack.push(result);
                for (_, ty) in context {
                    stack.push(ty);
                }
            }
            TermData::CodePattern { subject, context } => {
                stack.push(subject);
                for (_, ty) in context {
                    stack.push(ty);
                }
            }
            TermData::ValNominal { ty, fields, .. } => {
                stack.push(ty);
                stack.extend(fields);
            }
            TermData::ValListConcat { ty, parts } => {
                stack.push(ty);
                stack.extend(parts);
            }
            TermData::ValOptional { ty, value } => {
                stack.push(ty);
                if let Some(v) = value {
                    stack.push(v);
                }
            }
            TermData::ValError { ty, label, value } => {
                stack.push(ty);
                if let Some(l) = label {
                    stack.push(l);
                }
                stack.push(value);
            }
            TermData::ValMethod {
                subject,
                interface_args,
                method_args,
                ..
            } => {
                stack.push(subject);
                stack.extend(interface_args);
                stack.extend(method_args);
            }
            TermData::ValClosure { ty, captures, .. } => {
                stack.push(ty);
                stack.extend(captures);
            }
            TermData::Primitive(_)
            | TermData::DomainMarker(_)
            | TermData::Rigid { .. }
            | TermData::RuntimeGlobal(_)
            | TermData::ValUnit
            | TermData::ValBool(_)
            | TermData::ValChar(_)
            | TermData::ValFloat16(_)
            | TermData::ValBFloat16(_)
            | TermData::ValFloat32(_)
            | TermData::ValFloat64(_)
            | TermData::ValInt(_)
            | TermData::ValDecimal(_)
            | TermData::ValBitVec(_)
            | TermData::ValString(_)
            | TermData::ValSymbol(_)
            | TermData::ValStoreHandle { .. } => {}
        }
    }
    false
}

// ── Deterministic S-Expression Display Adapters ──────────────────────────────

/// Deterministic S-expression formatter for an [`Atom`] using `SemanticPool`.
pub struct AtomDisplay<'a>(pub &'a SemanticPool, pub &'a Atom);

impl fmt::Display for AtomDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use semantic_pool::{TermDisplay, TypeRefDisplay};
        let pool = self.0;
        match self.1 {
            Atom::TypeEq(a, b) => {
                write!(
                    f,
                    "(type-eq {} {})",
                    TypeRefDisplay(pool, *a),
                    TypeRefDisplay(pool, *b)
                )
            }
            Atom::TypeNeq(a, b) => {
                write!(
                    f,
                    "(type-neq {} {})",
                    TypeRefDisplay(pool, *a),
                    TypeRefDisplay(pool, *b)
                )
            }
            Atom::Subtype(a, b) => {
                write!(
                    f,
                    "(subtype {} {})",
                    TypeRefDisplay(pool, *a),
                    TypeRefDisplay(pool, *b)
                )
            }
            Atom::Compatible {
                domain,
                left,
                right,
            } => {
                write!(
                    f,
                    "(compatible {domain} {} {})",
                    TypeRefDisplay(pool, *left),
                    TypeRefDisplay(pool, *right)
                )
            }
            Atom::HasTrait {
                subject,
                interface,
                args,
            } => {
                write!(
                    f,
                    "(has-trait (subject {}) (interface (decl {})) (args",
                    TermDisplay(pool, *subject),
                    interface.0
                )?;
                for t in pool.term_slice(*args) {
                    write!(f, " {}", TermDisplay(pool, t))?;
                }
                f.write_str("))")
            }
            Atom::HasKind(t, kind) => {
                write!(f, "(has-kind {} {kind})", TermDisplay(pool, *t))
            }
            Atom::HasField {
                subject,
                field,
                field_ty,
            } => {
                write!(
                    f,
                    "(has-field {} {:?}",
                    TermDisplay(pool, *subject),
                    pool.sym_str(*field)
                )?;
                if let Some(ty) = field_ty.get() {
                    write!(f, " {}", TermDisplay(pool, ty))?;
                }
                f.write_str(")")
            }
            Atom::IntCmp(op, a, b) => {
                write!(
                    f,
                    "(int-cmp {op} {} {})",
                    TermDisplay(pool, *a),
                    TermDisplay(pool, *b)
                )
            }
            Atom::IntCongruent {
                term,
                remainder,
                modulus,
            } => {
                write!(
                    f,
                    "(int-congruent {} {remainder} {modulus})",
                    TermDisplay(pool, *term)
                )
            }
            Atom::BitVecWidthEq(a, b) => {
                write!(
                    f,
                    "(bv-width-eq {} {})",
                    TermDisplay(pool, *a),
                    TermDisplay(pool, *b)
                )
            }
            Atom::BvUnsignedLe { left, right, width } => {
                write!(
                    f,
                    "(bv-unsigned-le {width} {} {})",
                    TermDisplay(pool, *left),
                    TermDisplay(pool, *right)
                )
            }
            Atom::BvSignedLe { left, right, width } => {
                write!(
                    f,
                    "(bv-signed-le {width} {} {})",
                    TermDisplay(pool, *left),
                    TermDisplay(pool, *right)
                )
            }
            Atom::ErrorRowSubset(a, b) => {
                write!(
                    f,
                    "(error-row-subset {} {})",
                    TermDisplay(pool, *a),
                    TermDisplay(pool, *b)
                )
            }
            Atom::ErrorRowDisjoint(a, b) => {
                write!(
                    f,
                    "(error-row-disjoint {} {})",
                    TermDisplay(pool, *a),
                    TermDisplay(pool, *b)
                )
            }
            Atom::ErrorRowContains { row, label } => {
                write!(
                    f,
                    "(error-row-contains {} {})",
                    TermDisplay(pool, *row),
                    TermDisplay(pool, *label)
                )
            }
            Atom::EffectRowSubset(a, b) => {
                write!(
                    f,
                    "(effect-row-subset {} {})",
                    TermDisplay(pool, *a),
                    TermDisplay(pool, *b)
                )
            }
            Atom::EffectRowDisjoint(a, b) => {
                write!(
                    f,
                    "(effect-row-disjoint {} {})",
                    TermDisplay(pool, *a),
                    TermDisplay(pool, *b)
                )
            }
            Atom::EffectRowContains { row, op, args } => {
                write!(
                    f,
                    "(effect-row-contains {} (op (decl {}))",
                    TermDisplay(pool, *row),
                    op.0
                )?;
                for t in pool.term_slice(*args) {
                    write!(f, " {}", TermDisplay(pool, t))?;
                }
                f.write_str(")")
            }
            Atom::NotSized(t) => write!(f, "(not-sized {})", TermDisplay(pool, *t)),
            Atom::Matches {
                domain,
                subject,
                pattern,
            } => {
                write!(f, "(matches {domain} {} ", TermDisplay(pool, *subject))?;
                fmt_pattern(pool, pattern, f)?;
                f.write_str(")")
            }
        }
    }
}

fn fmt_pattern(pool: &SemanticPool, pat: &MatchPattern, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    use semantic_pool::TermDisplay;
    match pat {
        MatchPattern::Wild => f.write_str("_"),
        MatchPattern::Exact(t) => write!(f, "(exact {})", TermDisplay(pool, *t)),
        MatchPattern::Head(d) => write!(f, "(head (decl {}))", d.0),
        MatchPattern::Tuple(items) => {
            f.write_str("(tuple")?;
            for item in items {
                f.write_str(" ")?;
                fmt_pattern(pool, item, f)?;
            }
            f.write_str(")")
        }
        MatchPattern::Or(items) => {
            f.write_str("(or")?;
            for item in items {
                f.write_str(" ")?;
                fmt_pattern(pool, item, f)?;
            }
            f.write_str(")")
        }
    }
}

/// Deterministic S-expression formatter for a [`Formula`] using `SemanticPool`.
pub struct FormulaDisplay<'a>(pub &'a SemanticPool, pub &'a Formula);

impl fmt::Display for FormulaDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.1 {
            Formula::True => f.write_str("true"),
            Formula::False => f.write_str("false"),
            Formula::Atom(atom) => AtomDisplay(self.0, atom).fmt(f),
            Formula::Not(inner) => write!(f, "(not {})", FormulaDisplay(self.0, inner)),
            Formula::And(items) => {
                f.write_str("(and")?;
                for item in items {
                    write!(f, " {}", FormulaDisplay(self.0, item))?;
                }
                f.write_str(")")
            }
            Formula::Or(items) => {
                f.write_str("(or")?;
                for item in items {
                    write!(f, " {}", FormulaDisplay(self.0, item))?;
                }
                f.write_str(")")
            }
            Formula::Implies(lhs, rhs) => {
                write!(
                    f,
                    "(implies {} {})",
                    FormulaDisplay(self.0, lhs),
                    FormulaDisplay(self.0, rhs)
                )
            }
        }
    }
}
