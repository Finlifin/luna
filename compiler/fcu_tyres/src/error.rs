//! Common error types, metered fuel [`Budget`], and query phase definitions for `fcu_tyres`.

use std::fmt;

use fcu::{DeclId, ElabError, ImplPhase, PackageId, SymId, TypeHeadKey};
use semantic_pool::{InferenceError, MetaId, Sort, TermId, TypeRef};
use smallvec::SmallVec;

/// Default maximum step budget for type resolution / trait selection / unification queries.
pub const DEFAULT_BUDGET_STEPS: usize = 65_536;

/// Default maximum recursion / structural nesting depth.
pub const DEFAULT_MAX_DEPTH: usize = 128;

/// Deterministic fuel budget for all `fcu_tyres` queries.
///
/// Exhausting fuel ALWAYS reports `BudgetExhausted` — NEVER "does not implement" or "not equal"
/// (`docs/compilation/candidate-solving.md` & `docs/traits/implementation-resolution.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub steps: usize,
    pub max_depth: usize,
}

impl Default for Budget {
    #[inline]
    fn default() -> Self {
        Self {
            steps: DEFAULT_BUDGET_STEPS,
            max_depth: DEFAULT_MAX_DEPTH,
        }
    }
}

impl Budget {
    #[inline]
    pub const fn new(steps: usize, max_depth: usize) -> Self {
        Self { steps, max_depth }
    }

    #[inline]
    pub fn charge(&mut self, cost: usize) -> Result<(), BudgetExhausted> {
        match self.steps.checked_sub(cost) {
            Some(rem) => {
                self.steps = rem;
                Ok(())
            }
            None => {
                self.steps = 0;
                Err(BudgetExhausted)
            }
        }
    }

    #[inline]
    pub fn tick(&mut self, depth: usize) -> Result<(), BudgetExhausted> {
        if depth >= self.max_depth.min(256) {
            return Err(BudgetExhausted);
        }
        self.charge(1)
    }
}

/// Marker error indicating deterministic fuel or depth exhaustion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BudgetExhausted;

impl fmt::Display for BudgetExhausted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("type resolution budget exhausted")
    }
}

impl std::error::Error for BudgetExhausted {}

/// Execution / resolution phase of a query (`AGENTS.md` §3 two-phase trait selection).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QueryPhase {
    Runtime = 0,
    Comptime = 1,
}

impl QueryPhase {
    /// Returns whether an `ImplPhase` satisfies this `QueryPhase`.
    #[inline]
    pub const fn satisfied_by(self, impl_phase: ImplPhase) -> bool {
        match (self, impl_phase) {
            (_, ImplPhase::Both) => true,
            (Self::Runtime, ImplPhase::Runtime) => true,
            (Self::Comptime, ImplPhase::Comptime) => true,
            _ => false,
        }
    }

    /// Returns whether two `ImplPhase`s overlap in at least one execution phase.
    #[inline]
    pub const fn phases_overlap(a: ImplPhase, b: ImplPhase) -> bool {
        match (a, b) {
            (ImplPhase::Both, _) | (_, ImplPhase::Both) => true,
            (ImplPhase::Runtime, ImplPhase::Runtime) => true,
            (ImplPhase::Comptime, ImplPhase::Comptime) => true,
            _ => false,
        }
    }
}

impl fmt::Display for QueryPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Runtime => f.write_str("runtime"),
            Self::Comptime => f.write_str("comptime"),
        }
    }
}

/// Unification and term-freezing errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnifyError {
    /// Underlying `InferenceArena` error (unresolved meta, cycle, sort mismatch, already assigned).
    Inference(InferenceError),
    /// Attempting to unify a rigid definition-side parameter with a different type/value.
    RigidMismatch { rigid: DeclId, other: TermId },
    /// Attempting to unify two distinct runtime identities (objects/environments never rebind).
    RuntimeIdentityMismatch { left: TypeRef, right: TypeRef },
    /// Two structurally incompatible types or values failed to unify (and PTC did not prove them equal).
    Mismatch { left: TypeRef, right: TypeRef },
    /// Attempted to assign a meta variable that is reserved for its producer.
    ReservedMeta(MetaId),
    /// Occurs check failed: assigning `meta` to a term containing `meta`.
    OccursCheck(MetaId),
    /// Sort mismatch between two inference terms.
    SortMismatch { expected: Sort, found: Sort },
    /// Normal-form head mismatch (normal-form heads NEVER unfold: `Identity<T> != T`).
    NormalFormMismatch { left: TermId, right: TermId },
    /// Bound de Bruijn index escaped its local binder frame into an outer meta.
    EscapingBound { depth: u32, index: u32 },
    /// Missing argument when instantiating a `Bound` slot.
    MissingBoundArg { index: u32, arity: usize },
    /// Deterministic fuel or recursion depth exhausted.
    BudgetExhausted,
}

impl From<InferenceError> for UnifyError {
    fn from(err: InferenceError) -> Self {
        Self::Inference(err)
    }
}

impl From<BudgetExhausted> for UnifyError {
    fn from(_: BudgetExhausted) -> Self {
        Self::BudgetExhausted
    }
}

impl fmt::Display for UnifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inference(e) => write!(f, "{e}"),
            Self::RigidMismatch { rigid, other } => {
                write!(
                    f,
                    "cannot unify rigid parameter (decl {}) with {other:?}",
                    rigid.0
                )
            }
            Self::RuntimeIdentityMismatch { left, right } => {
                write!(
                    f,
                    "runtime-dependent identity mismatch: {left:?} != {right:?}"
                )
            }
            Self::Mismatch { left, right } => {
                write!(f, "type mismatch: expected {left:?}, found {right:?}")
            }
            Self::ReservedMeta(m) => {
                write!(
                    f,
                    "inference variable ?{} is reserved for its producer",
                    m.0
                )
            }
            Self::OccursCheck(m) => {
                write!(f, "occurs check failed: cyclic assignment to ?{}", m.0)
            }
            Self::SortMismatch { expected, found } => {
                write!(f, "sort mismatch: expected {expected:?}, found {found:?}")
            }
            Self::NormalFormMismatch { left, right } => {
                write!(
                    f,
                    "normal-form head mismatch (heads never unfold): {left:?} != {right:?}"
                )
            }
            Self::EscapingBound { depth, index } => {
                write!(f, "bound variable ({depth}, {index}) escapes binder scope")
            }
            Self::MissingBoundArg { index, arity } => {
                write!(f, "missing bound argument {index} (arity {arity})")
            }
            Self::BudgetExhausted => f.write_str("unification budget exhausted"),
        }
    }
}

impl std::error::Error for UnifyError {}

/// Orphan rule & ownership errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnershipError {
    /// Neither the trait nor any uncovered local nominal/normal-form belongs to the impl's package,
    /// and the impl's package is NOT one of the 6 builtin exempt packages.
    OrphanViolation {
        impl_pkg: PackageId,
        trait_id: DeclId,
        subject_head: TypeHeadKey,
    },
    /// An open type parameter appeared before any local nominal identity.
    OpenBeforeLocalIdentity { impl_pkg: PackageId },
    /// Inherent `impl` must target a nominal or normal-form head declared in the same package
    /// (unless the package is one of the 6 builtin exempt packages implementing on a builtin type).
    InherentRequiresLocalHead {
        impl_pkg: PackageId,
        subject_head: TypeHeadKey,
    },
    /// Anonymous `impl` outside the trait/type module or its non-root submodules.
    AnonymousImplOutsideSubtree { impl_decl: DeclId },
    /// Closure types (`%c T` / `Closure`) cannot be the subject of user `impl` declarations.
    ClosureSubjectForbidden { impl_pkg: PackageId },
}

impl fmt::Display for OwnershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OrphanViolation {
                impl_pkg,
                trait_id,
                subject_head,
            } => write!(
                f,
                "orphan rule violation: package {} cannot implement foreign trait (decl {}) for {subject_head}",
                impl_pkg.0, trait_id.0
            ),
            Self::OpenBeforeLocalIdentity { impl_pkg } => write!(
                f,
                "orphan rule violation in package {}: uncovered type parameter precedes local type",
                impl_pkg.0
            ),
            Self::InherentRequiresLocalHead {
                impl_pkg,
                subject_head,
            } => write!(
                f,
                "inherent impl in package {} requires a local type head, found {subject_head}",
                impl_pkg.0
            ),
            Self::AnonymousImplOutsideSubtree { impl_decl } => write!(
                f,
                "anonymous impl (decl {}) must reside in the trait or type module subtree",
                impl_decl.0
            ),
            Self::ClosureSubjectForbidden { impl_pkg } => write!(
                f,
                "closure types cannot be the subject of user `impl` declarations (package {})",
                impl_pkg.0
            ),
        }
    }
}

impl std::error::Error for OwnershipError {}

/// Coherence / overlap diagnostic code (`COHERENCE_OVERLAP`).
pub const COHERENCE_OVERLAP_CODE: &str = "COHERENCE_OVERLAP";

/// Coherence error between implementations in a bucket or across blankets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoherenceConflict {
    /// Two implementations with equal structural precision overlap on a common instance.
    Overlap {
        code: &'static str,
        trait_id: DeclId,
        impl_a: DeclId,
        impl_b: DeclId,
        precision: u32,
        witness: Option<TypeRef>,
    },
    /// Invalid ownership / orphan violation on an implementation in the bucket.
    Ownership {
        impl_decl: DeclId,
        error: OwnershipError,
    },
    /// Fuel exhausted while checking coherence.
    BudgetExhausted,
}

impl fmt::Display for CoherenceConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Overlap {
                code,
                trait_id,
                impl_a,
                impl_b,
                precision,
                ..
            } => write!(
                f,
                "[{code}] overlapping implementations (decl {}) and (decl {}) for trait (decl {}) at precision {precision}",
                impl_a.0, impl_b.0, trait_id.0
            ),
            Self::Ownership { impl_decl, error } => {
                write!(f, "impl (decl {}): {error}", impl_decl.0)
            }
            Self::BudgetExhausted => f.write_str("coherence check budget exhausted"),
        }
    }
}

impl std::error::Error for CoherenceConflict {}

/// Call inference and parameter routing errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallError {
    InvalidSignature,
    WrongArity { expected: usize, found: usize },
    WrongTypeArgCount { expected: usize, found: usize },
    UnknownNamedArg(SymId),
    DuplicateArg(SymId),
    MissingRequiredArg(SymId),
    MissingImplicitArg(SymId),
    AmbiguousPostDoTarget,
    NoPostDoTarget,
    PostDoAlreadySupplied(SymId),
    AmbiguousVariadicTarget,
    Unify(UnifyError),
    Inference(InferenceError),
    ObligationFailed(String),
    UnresolvedMetas(SmallVec<[MetaId; 4]>),
    CapabilityUnsatisfied { trait_id: DeclId, subject: TypeRef },
    Elab(ElabError),
    BudgetExhausted,
}

impl From<UnifyError> for CallError {
    fn from(e: UnifyError) -> Self {
        Self::Unify(e)
    }
}

impl From<InferenceError> for CallError {
    fn from(e: InferenceError) -> Self {
        Self::Inference(e)
    }
}

impl From<BudgetExhausted> for CallError {
    fn from(_: BudgetExhausted) -> Self {
        Self::BudgetExhausted
    }
}

impl From<ElabError> for CallError {
    fn from(e: ElabError) -> Self {
        Self::Elab(e)
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSignature => f.write_str("callee does not have a callable signature"),
            Self::WrongArity { expected, found } => {
                write!(f, "expected {expected} arguments, found {found}")
            }
            Self::WrongTypeArgCount { expected, found } => {
                write!(f, "expected {expected} clause arguments, found {found}")
            }
            Self::UnknownNamedArg(name) => write!(f, "unknown named argument (sym {})", name.0),
            Self::DuplicateArg(name) => {
                write!(f, "duplicate argument for parameter (sym {})", name.0)
            }
            Self::MissingRequiredArg(name) => {
                write!(
                    f,
                    "missing required argument for parameter (sym {})",
                    name.0
                )
            }
            Self::MissingImplicitArg(name) => {
                write!(
                    f,
                    "missing implicit argument for parameter (sym {})",
                    name.0
                )
            }
            Self::AmbiguousPostDoTarget => {
                f.write_str("ambiguous post-do target: multiple lambda-marked parameters")
            }
            Self::NoPostDoTarget => f.write_str("no eligible parameter target for post-do clause"),
            Self::PostDoAlreadySupplied(name) => {
                write!(
                    f,
                    "post-do target parameter (sym {}) was already supplied",
                    name.0
                )
            }
            Self::AmbiguousVariadicTarget => {
                f.write_str("ambiguous variadic collector target for arguments")
            }
            Self::Unify(e) => write!(f, "{e}"),
            Self::Inference(e) => write!(f, "{e}"),
            Self::ObligationFailed(msg) => write!(f, "obligation failed: {msg}"),
            Self::UnresolvedMetas(ms) => write!(f, "unresolved inference variables: {ms:?}"),
            Self::CapabilityUnsatisfied { trait_id, subject } => write!(
                f,
                "unsatisfied trait bound: {subject:?} does not satisfy trait (decl {})",
                trait_id.0
            ),
            Self::Elab(e) => write!(f, "elaboration query error: {e:?}"),
            Self::BudgetExhausted => f.write_str("call inference budget exhausted"),
        }
    }
}

impl std::error::Error for CallError {}
