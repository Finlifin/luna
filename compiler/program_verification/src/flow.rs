//! Ordered scalar-range analysis of the supported NIR control-flow fragment.
//! This observes checked program facts; it is not a type solver or an effect
//! verifier. Unsupported constructs return an explicit analysis limitation.
mod bit_indices;
mod copies;

#[cfg(test)]
mod declaration_tests;
mod error_results;
mod finite_domains;
mod intrinsics;
mod memory_contracts;
mod nominal;
mod operations;
mod operators;
mod paths;
mod patterns;
mod stores;

use paths::{Component, FieldPath, Projection, record_path};

use super::{
    Comparison as C, Condition, Facts, Interval, Limits, PlaceId, Polynomial, Unknown, ValueId,
};
use comptime_runtime::Integer;
use nir::contracts::CallableProgram;
use nir::{
    Term,
    program::{
        Expr, ExprKind as K, Function, FunctionDeclaration, IntegerOp, Literal, LocalId,
        SourceRange,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

pub struct Report {
    pub points: Vec<Point>,
    pub exit: Facts,
}

pub struct Point {
    pub source: SourceRange,
    pub kind: PointKind,
    pub closure_context: Vec<SourceRange>,
    pub range: Option<Interval>,
    pub facts: Facts,
    /// State before the check publishes any new successful-path facts.
    pub check_input: Option<CheckInput>,
    aggregate_snapshots: BTreeMap<PlaceId, Value>,
    field_paths: BTreeMap<FieldPath, ValueId>,
}

/// Deterministic structural preorder index of an expression inside a function body.
/// Independent of heap allocation addresses and preserved across `Function::clone()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExprSite(pub usize);

impl fmt::Display for ExprSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(site {})", self.0)
    }
}

/// Optional proof queries use an explicit caller budget, independently of the
/// mandatory arithmetic analysis. Unknown leaves the executable check intact.
pub struct CheckInput {
    pub site: ExprSite,
    pub condition: Condition,
    pub facts: Facts,
}

impl CheckInput {
    pub fn prove(&self, limits: &mut Limits) -> Result<super::PredicateProof, Unknown> {
        self.facts.prove_condition(&self.condition, true, limits)
    }
}

impl fmt::Display for CheckInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(check-input {} (condition {}) {})",
            self.site, self.condition, self.facts
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointKind {
    Check,
    Postcondition,
    Arithmetic(IntegerOp),
    Negate,
    BitIndex,
    BitWindow,
}

impl fmt::Display for PointKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Check => f.write_str("check"),
            Self::Postcondition => f.write_str("postcondition"),
            Self::Arithmetic(op) => write!(f, "(arithmetic {op})"),
            Self::Negate => f.write_str("negate"),
            Self::BitIndex => f.write_str("bit-index"),
            Self::BitWindow => f.write_str("bit-window"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Error {
    pub source: SourceRange,
    pub reason: Reason,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reason {
    Unknown(Unknown),
    Unsupported,
    DepthLimit,
    InvalidSignature,
    MissingMachineProof,
    MissingDivisionProof,
    MissingBitIndexProof,
    MissingBitWindowProof,
    MissingPreconditionProof,
    MissingPostconditionProof,
    MissingAssertionProof,
    MissingInvariantProof,
    MissingTerminationProof,
    Phase(&'static str),
    IntegerFormation(String),
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(reason) => reason.fmt(f),
            Self::Unsupported => f.write_str("unsupported-construct"),
            Self::DepthLimit => f.write_str("depth-limit"),
            Self::InvalidSignature => f.write_str("invalid-signature"),
            Self::MissingBitWindowProof => write!(
                f,
                "{:?}",
                "BitVec slice bounds or constant width are not proven; add an earlier checked assumes or a stronger contract"
            ),
            Self::MissingBitIndexProof => write!(
                f,
                "{:?}",
                "BitVec index is not proven in bounds; add an earlier checked assumes or a stronger contract"
            ),
            Self::MissingDivisionProof => write!(
                f,
                "{:?}",
                "integer divisor is not proven nonzero; establish a positive or negative range before division"
            ),
            Self::MissingMachineProof => write!(
                f,
                "{:?}",
                "machine arithmetic range is not proven; add an earlier checked assumes or a stronger contract"
            ),
            Self::MissingPreconditionProof => write!(
                f,
                "{:?}",
                "program precondition is not proven; establish it before the call with checked assumes"
            ),
            Self::MissingPostconditionProof => write!(
                f,
                "{:?}",
                "program postcondition is not proven on this return path"
            ),
            Self::MissingAssertionProof => write!(
                f,
                "{:?}",
                "assertion is not proven; establish it statically before this point"
            ),
            Self::MissingInvariantProof => write!(
                f,
                "{:?}",
                "loop invariant is not proven at loop entry or preserved across the loop body"
            ),
            Self::MissingTerminationProof => write!(
                f,
                "{:?}",
                "termination decreases measure is not proven non-negative and strictly decreasing"
            ),
            Self::Phase(message) => write!(f, "{message:?}"),
            Self::IntegerFormation(message) => write!(
                f,
                "(integer-formation {})",
                Literal::String(message.clone())
            ),
        }
    }
}

// Declaration structure errors reject the interface; exhausted inspection
// supplies no conclusion about its validity or the program contract.
fn declaration_failure(error: nir::type_computations::Error) -> Reason {
    match error {
        nir::type_computations::Error::Budget => {
            Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into())
        }
        _ => Reason::InvalidSignature,
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(flow-error (source {}) (reason {}))",
            self.source, self.reason
        )
    }
}

impl std::error::Error for Error {}

impl Error {
    /// Stable diagnostic code in `7001..=7099` for static flow verification errors.
    pub fn error_code(&self) -> u32 {
        use comptime_runtime::Error as A;
        match &self.reason {
            Reason::MissingMachineProof => 7001,
            Reason::MissingDivisionProof => 7002,
            Reason::MissingBitIndexProof => 7003,
            Reason::MissingBitWindowProof => 7004,
            Reason::MissingPreconditionProof => 7005,
            Reason::MissingPostconditionProof => 7006,
            Reason::MissingAssertionProof => 7007,
            Reason::MissingInvariantProof => 7008,
            Reason::MissingTerminationProof => 7009,
            Reason::Phase(_) => 7010,
            Reason::IntegerFormation(_) => 7011,
            Reason::InvalidSignature => 7012,
            Reason::Unsupported => 7013,
            Reason::DepthLimit => 7014,
            Reason::Unknown(unknown) => match unknown {
                Unknown::Arithmetic(A::BudgetExhausted) => 7015,
                Unknown::Arithmetic(A::SizeLimit) => 7016,
                Unknown::Arithmetic(A::DivisionByZero) => 7017,
                Unknown::Arithmetic(A::InvalidLiteral) => 7018,
                Unknown::Arithmetic(A::OutOfRange) => 7019,
                Unknown::DegreeLimit => 7020,
                Unknown::TermLimit => 7021,
                Unknown::InvalidInterval => 7022,
                Unknown::InvalidMachineWidth => 7023,
                Unknown::MissingBound(_) => 7024,
                Unknown::StaleValue(_) => 7025,
                Unknown::VersionExhausted => 7026,
                Unknown::InsufficientBounds => 7027,
                Unknown::UnreachablePath => 7028,
                Unknown::UnrelatedFacts => 7029,
                Unknown::ConditionDepthLimit => 7030,
            },
        }
    }

    /// Concise human-readable diagnostic headline.
    pub fn headline(&self) -> String {
        use comptime_runtime::Error as A;
        match &self.reason {
            Reason::MissingMachineProof => {
                "machine integer arithmetic could not be proven free of overflow".to_string()
            }
            Reason::MissingDivisionProof => {
                "integer division or remainder could not be proven safe".to_string()
            }
            Reason::MissingBitIndexProof => {
                "BitVec index could not be proven in bounds".to_string()
            }
            Reason::MissingBitWindowProof => {
                "BitVec slice could not be proven in bounds".to_string()
            }
            Reason::MissingPreconditionProof => {
                "callee precondition could not be proven".to_string()
            }
            Reason::MissingPostconditionProof => {
                "function postcondition could not be proven".to_string()
            }
            Reason::MissingAssertionProof => "static assertion could not be proven".to_string(),
            Reason::MissingInvariantProof => "loop invariant could not be proven".to_string(),
            Reason::MissingTerminationProof => {
                "loop or recursion termination could not be proven".to_string()
            }
            Reason::Phase(message) => format!("verification phase error: {message}"),
            Reason::IntegerFormation(_) => "invalid integer type or value formation".to_string(),
            Reason::InvalidSignature => {
                "invalid function signature for static flow verification".to_string()
            }
            Reason::Unsupported => {
                "construct is not supported by static flow verification".to_string()
            }
            Reason::DepthLimit => {
                "static flow verification nesting depth limit exceeded".to_string()
            }
            Reason::Unknown(unknown) => match unknown {
                Unknown::Arithmetic(A::BudgetExhausted) => {
                    "static flow verification arithmetic budget exhausted".to_string()
                }
                Unknown::Arithmetic(A::SizeLimit) => {
                    "static flow verification integer size limit exceeded".to_string()
                }
                Unknown::Arithmetic(A::DivisionByZero) => {
                    "division by zero encountered during static flow verification".to_string()
                }
                Unknown::Arithmetic(A::InvalidLiteral) => {
                    "invalid numeric literal encountered during static flow verification"
                        .to_string()
                }
                Unknown::Arithmetic(A::OutOfRange) => {
                    "numeric value out of representable range during static flow verification"
                        .to_string()
                }
                Unknown::DegreeLimit => {
                    "polynomial degree limit exceeded during static flow verification".to_string()
                }
                Unknown::TermLimit => {
                    "expression term limit exceeded during static flow verification".to_string()
                }
                Unknown::InvalidInterval => {
                    "invalid value interval encountered during static flow verification".to_string()
                }
                Unknown::InvalidMachineWidth => {
                    "invalid machine integer width during static flow verification".to_string()
                }
                Unknown::MissingBound(_) => {
                    "value lacks static bounds required for verification".to_string()
                }
                Unknown::StaleValue(_) => {
                    "value was modified after its proven facts were established".to_string()
                }
                Unknown::VersionExhausted => {
                    "static flow verification version limit exceeded".to_string()
                }
                Unknown::InsufficientBounds => {
                    "known value bounds are insufficient to prove this condition".to_string()
                }
                Unknown::UnreachablePath => "verification path is unreachable".to_string(),
                Unknown::UnrelatedFacts => {
                    "known control-flow facts do not constrain this condition".to_string()
                }
                Unknown::ConditionDepthLimit => {
                    "boolean condition nesting depth limit exceeded during static flow verification"
                        .to_string()
                }
            },
        }
    }

    /// Primary span label describing why verification failed at `self.source`.
    pub fn primary_label(&self) -> String {
        use comptime_runtime::Error as A;
        match &self.reason {
            Reason::MissingMachineProof => {
                "arithmetic result is not proven to fit in its machine integer type".to_string()
            }
            Reason::MissingDivisionProof => "divisor is not proven to be nonzero".to_string(),
            Reason::MissingBitIndexProof => {
                "index is not proven to be within the BitVec width".to_string()
            }
            Reason::MissingBitWindowProof => {
                "slice bounds or constant width are not proven valid for this BitVec".to_string()
            }
            Reason::MissingPreconditionProof => {
                "precondition required by this call is not proven here".to_string()
            }
            Reason::MissingPostconditionProof => {
                "postcondition is not proven on this return path".to_string()
            }
            Reason::MissingAssertionProof => {
                "assertion condition is not proven to hold here".to_string()
            }
            Reason::MissingInvariantProof => {
                "loop invariant is not proven at loop entry or preserved across the loop body"
                    .to_string()
            }
            Reason::MissingTerminationProof => {
                "decreases measure is not proven to be non-negative and strictly decreasing"
                    .to_string()
            }
            Reason::Phase(message) => (*message).to_string(),
            Reason::IntegerFormation(message) => message.clone(),
            Reason::InvalidSignature => {
                "function declaration signature could not be validated for flow analysis"
                    .to_string()
            }
            Reason::Unsupported => "static flow verifier cannot analyze this construct".to_string(),
            Reason::DepthLimit => {
                "expression or control-flow nesting exceeded the verifier depth limit".to_string()
            }
            Reason::Unknown(unknown) => match unknown {
                Unknown::Arithmetic(A::BudgetExhausted) => {
                    "verification ran out of arithmetic work budget while checking this expression"
                        .to_string()
                }
                Unknown::Arithmetic(A::SizeLimit) => {
                    "intermediate integer value exceeded the verifier representation size limit"
                        .to_string()
                }
                Unknown::Arithmetic(A::DivisionByZero) => {
                    "constant or interval arithmetic encountered division by zero".to_string()
                }
                Unknown::Arithmetic(A::InvalidLiteral) => {
                    "numeric literal could not be parsed for range analysis".to_string()
                }
                Unknown::Arithmetic(A::OutOfRange) => {
                    "value fell outside the representable range for verification arithmetic"
                        .to_string()
                }
                Unknown::DegreeLimit => {
                    "arithmetic expression exceeded the polynomial degree supported by the verifier"
                        .to_string()
                }
                Unknown::TermLimit => {
                    "arithmetic constraint expanded beyond the verifier term limit".to_string()
                }
                Unknown::InvalidInterval => {
                    "verifier encountered an inconsistent or malformed numeric interval".to_string()
                }
                Unknown::InvalidMachineWidth => {
                    "machine integer width is not valid for range analysis".to_string()
                }
                Unknown::MissingBound(_) => {
                    "required numeric bound is not known at this point".to_string()
                }
                Unknown::StaleValue(_) => {
                    "earlier range facts are no longer valid after mutation".to_string()
                }
                Unknown::VersionExhausted => {
                    "too many value updates occurred within a single function for flow tracking"
                        .to_string()
                }
                Unknown::InsufficientBounds => {
                    "known value ranges are too wide to prove this obligation".to_string()
                }
                Unknown::UnreachablePath => {
                    "control-flow facts on this path are contradictory".to_string()
                }
                Unknown::UnrelatedFacts => {
                    "available control-flow facts are unrelated to the required condition"
                        .to_string()
                }
                Unknown::ConditionDepthLimit => {
                    "boolean condition exceeded the verifier depth limit".to_string()
                }
            },
        }
    }

    /// Additional explanatory notes for this flow verification failure.
    pub fn notes(&self) -> Vec<String> {
        match &self.reason {
            Reason::MissingMachineProof => vec![
                "verified and spec functions require machine integer arithmetic to be statically proven free of overflow"
                    .to_string(),
            ],
            Reason::MissingDivisionProof => vec![
                "Flurry requires integer division and remainder divisors to be statically proven nonzero"
                    .to_string(),
            ],
            Reason::Unknown(Unknown::StaleValue(_)) => vec![
                "facts established before a variable is reassigned do not automatically carry over"
                    .to_string(),
            ],
            _ => Vec::new(),
        }
    }

    /// Actionable suggestions for resolving this flow verification failure.
    pub fn helps(&self) -> Vec<String> {
        use comptime_runtime::Error as A;
        match &self.reason {
            Reason::MissingMachineProof => vec![
                "add an earlier checked assumption (`assumes`) or strengthen the function's contract to bound the operands"
                    .to_string(),
            ],
            Reason::MissingDivisionProof => vec![
                "establish a strictly positive or strictly negative range for the divisor before dividing"
                    .to_string(),
            ],
            Reason::MissingBitIndexProof => vec![
                "add an earlier checked assumption (`assumes`) or strengthen the contract to bound the bit index"
                    .to_string(),
            ],
            Reason::MissingBitWindowProof => vec![
                "add an earlier checked assumption (`assumes`) or strengthen the contract to establish the slice bounds"
                    .to_string(),
            ],
            Reason::MissingPreconditionProof => vec![
                "establish the precondition before the call using a branch, earlier check, or `assumes`"
                    .to_string(),
            ],
            Reason::MissingPostconditionProof => vec![
                "ensure every return path establishes the declared postcondition".to_string(),
            ],
            Reason::MissingAssertionProof => {
                vec!["establish the asserted condition statically before this point".to_string()]
            }
            Reason::MissingInvariantProof => vec![
                "ensure the invariant holds before entering the loop and is preserved at the end of every iteration"
                    .to_string(),
            ],
            Reason::MissingTerminationProof => vec![
                "provide a decreases measure that remains non-negative and strictly decreases on every iteration or recursive call"
                    .to_string(),
            ],
            Reason::DepthLimit => vec![
                "simplify deeply nested expressions or split the function into smaller helpers"
                    .to_string(),
            ],
            Reason::Unknown(unknown) => match unknown {
                Unknown::Arithmetic(A::BudgetExhausted) => vec![
                    "simplify the arithmetic constraints or split the proof into smaller steps"
                        .to_string(),
                ],
                Unknown::DegreeLimit => vec![
                    "introduce intermediate bindings or explicit assumptions to keep constraints linear"
                        .to_string(),
                ],
                Unknown::TermLimit => vec![
                    "simplify the arithmetic expression or break it into intermediate bindings"
                        .to_string(),
                ],
                Unknown::MissingBound(_) => {
                    vec!["establish explicit lower and upper bounds before this operation".to_string()]
                }
                Unknown::StaleValue(_) => vec![
                    "re-establish the required condition after mutating the variable".to_string(),
                ],
                Unknown::VersionExhausted => {
                    vec!["split the function into smaller functions".to_string()]
                }
                Unknown::InsufficientBounds => vec![
                    "add narrower bounds or an earlier checked assumption (`assumes`)".to_string(),
                ],
                Unknown::UnrelatedFacts => vec![
                    "add an explicit check or `assumes` constraining the relevant values"
                        .to_string(),
                ],
                Unknown::ConditionDepthLimit => vec![
                    "break complex boolean conditions into simpler sequential checks".to_string(),
                ],
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn flow_error_display_handles_normal_and_generated_sources() {
        let normal = Error {
            source: SourceRange { start: 10, end: 20 },
            reason: Reason::MissingDivisionProof,
        };
        assert!(
            normal
                .to_string()
                .starts_with("(flow-error (source (source 10 20)) (reason "),
            "{normal}"
        );

        let generated = Error {
            source: SourceRange::generated(3),
            reason: Reason::Unsupported,
        };
        assert_eq!(
            generated.to_string(),
            "(flow-error (source (generated-source 3)) (reason unsupported-construct))"
        );
    }

    #[test]
    fn flow_error_structured_diagnostics_use_prose_and_codes_in_range() {
        let reasons = [
            Reason::MissingMachineProof,
            Reason::MissingDivisionProof,
            Reason::MissingBitIndexProof,
            Reason::MissingBitWindowProof,
            Reason::MissingPreconditionProof,
            Reason::MissingPostconditionProof,
            Reason::MissingAssertionProof,
            Reason::MissingInvariantProof,
            Reason::MissingTerminationProof,
            Reason::Phase("comptime value required"),
            Reason::IntegerFormation("width must be positive".into()),
            Reason::InvalidSignature,
            Reason::Unsupported,
            Reason::DepthLimit,
            Reason::Unknown(Unknown::Arithmetic(
                comptime_runtime::Error::BudgetExhausted,
            )),
            Reason::Unknown(Unknown::DegreeLimit),
            Reason::Unknown(Unknown::InsufficientBounds),
            Reason::Unknown(Unknown::ConditionDepthLimit),
        ];
        for reason in reasons {
            let err = Error {
                source: SourceRange { start: 0, end: 1 },
                reason,
            };
            let code = err.error_code();
            assert!((7001..=7099).contains(&code), "code {code} out of range");
            let headline = err.headline();
            let label = err.primary_label();
            assert!(!headline.is_empty());
            assert!(!label.is_empty());
            assert!(!headline.contains("unsupported-construct"));
            assert!(!headline.contains("depth-limit"));
            assert!(!headline.contains("(verification-unknown"));
            assert!(!label.contains("(verification-unknown"));
        }
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(program-flow (points")?;
        for point in &self.points {
            write!(f, " {point}")?;
        }
        write!(f, ") (exit {}))", self.exit)
    }
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(point (source {} {}) (kind {}) (closure-context",
            self.source.start, self.source.end, self.kind
        )?;
        for source in &self.closure_context {
            write!(f, " (source {} {})", source.start, source.end)?;
        }
        f.write_str(") (range ")?;
        match &self.range {
            Some(range) => range.fmt(f)?,
            None => f.write_str("unknown")?,
        }
        write!(f, ") {}", self.facts)?;
        if let Some(input) = &self.check_input {
            write!(f, " {input}")?;
        }
        f.write_str(" (aggregate-snapshots")?;
        for (place, value) in &self.aggregate_snapshots {
            write!(
                f,
                " (aggregate (place {} {}) {value})",
                place.owner, place.local
            )?;
        }
        f.write_str(") (field-paths")?;
        for (path, value) in &self.field_paths {
            write!(f, " ({path} {value})")?;
        }
        f.write_str("))")
    }
}

type ChangedPlaces = BTreeSet<(LocalId, Vec<(nir::program::FieldOwner, usize)>)>;

type InvariantLoads<'a> = Option<(&'a State, &'a ChangedPlaces)>;

type InputPointerPlaces = BTreeMap<(usize, Vec<usize>), Vec<nir::program::Place>>;

#[derive(Clone)]
enum PointerOrigin {
    Local(nir::program::Place),
    External(Projection),
}

impl PointerOrigin {
    fn path_len(&self) -> usize {
        match self {
            Self::Local(place) => place.fields.len(),
            Self::External(p) => p.path.fields.len(),
        }
    }

    fn current(&self, state: &State) -> bool {
        match self {
            Self::Local(_) => true,
            Self::External(p) => state.facts.value(p.path.root) == Some(p.root_version),
        }
    }

    fn project(&mut self, fields: &[(nir::program::FieldOwner, usize)]) {
        match self {
            Self::Local(place) => place.fields.extend_from_slice(fields),
            Self::External(p) => p.path.fields.extend(paths::record_path(fields)),
        }
    }
}

impl fmt::Display for PointerOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(place) => write!(f, "(local {place})"),
            Self::External(projection) => write!(f, "(external {projection})"),
        }
    }
}

#[derive(Default)]
struct Value {
    // Mathematical Integer can carry scalar facts without a finite interval.
    unbounded_integer: bool,
    pointer_target: Option<(u64, Vec<nir::program::Place>)>,
    // Complete local/external address alternatives, not observations of their
    // contents. Reads consult the current state; copies keep frame/version guards.
    pointer_origins: Option<(u64, Vec<PointerOrigin>)>,
    evidence: Option<std::sync::Arc<copies::PreparedCopy>>,
    polynomial: Option<Polynomial>,
    projection: Option<Projection>,
    immutable_projection: Option<(u64, Projection)>,
    range: Option<Interval>,
    scalar: Option<Scalar>,
    condition: Option<Condition>,
    fields: Option<Vec<Value>>,
    aggregate_kind: Option<AggregateKind>,
    nominal_type: Option<std::sync::Arc<Term>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AggregateKind {
    AnonymousRecord,
    Tuple,
    Record(nir::DeclarationId),
    Variant(nir::DeclarationId, usize),
    EnumTag(nir::DeclarationId),
    Optional(bool),
    OptionalTag,
    ErrorResult(usize),
    ErrorTag,
}

impl fmt::Display for AggregateKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AnonymousRecord => f.write_str("(anonymous-record)"),
            Self::Tuple => f.write_str("tuple"),
            Self::Record(id) => write!(f, "(record {id})"),
            Self::Variant(id, index) => write!(f, "(variant {id} {index})"),
            Self::EnumTag(id) => write!(f, "(enum-tag {id})"),
            Self::ErrorResult(tag) => write!(f, "(error-result {tag})"),
            Self::ErrorTag => f.write_str("(error-tag)"),
            Self::Optional(present) => write!(f, "(optional {present})"),
            Self::OptionalTag => f.write_str("(optional-tag)"),
        }
    }
}

enum Scalar {
    Local(ValueId),
    Constant(Integer),
}

struct State {
    target: Option<nir::target::TargetData>,
    frame: u64,
    facts: Facts,
    domains: BTreeMap<PlaceId, Option<Interval>>,
    aggregates: BTreeMap<PlaceId, Value>,
    paths: BTreeMap<FieldPath, ValueId>,
    frozen: BTreeMap<PlaceId, Term>,
    // Same-address observations, not ownership roots or disjointness evidence.
    // External observations use current address paths. Writes retire possible
    // overlaps; proven disjoint projections can retain their scalar facts.
    reads: BTreeMap<FieldPath, (Term, PlaceId)>,
    // Copy-time pointer identities. Both binding versions must still match.
    read_aliases: BTreeMap<PlaceId, (FieldPath, ValueId, ValueId)>,
}

impl State {
    fn unreachable(&self, limits: &mut Limits) -> Result<Self, Unknown> {
        Ok(Self {
            target: self.target,
            frame: self.frame,
            facts: self.facts.unreachable_clone(limits)?,
            domains: BTreeMap::new(),
            aggregates: BTreeMap::new(),
            paths: BTreeMap::new(),
            frozen: BTreeMap::new(),
            reads: BTreeMap::new(),
            read_aliases: BTreeMap::new(),
        })
    }

    fn fork(&self, limits: &mut Limits) -> Result<Self, Unknown> {
        if !self.facts.is_reachable() {
            return self.unreachable(limits);
        }
        limits.step(self.frozen.len())?;
        self.charge_read_paths(limits)?;
        let mut domains = BTreeMap::new();
        for (place, bound) in &self.domains {
            limits.step(1)?;
            domains.insert(*place, bound.as_ref().map(|b| b.copy(limits)).transpose()?);
        }
        Ok(Self {
            target: self.target,
            frame: self.frame,
            facts: self.facts.fork(limits)?,
            domains,
            aggregates: copy_aggregates(&self.aggregates, limits)?,
            paths: paths::copy_paths(&self.paths, limits)?,
            frozen: self.frozen.clone(),
            reads: self.reads.clone(),
            read_aliases: self.read_aliases.clone(),
        })
    }

    fn charge_read_paths(&self, limits: &mut Limits) -> Result<(), Unknown> {
        for (path, _, _) in self.read_aliases.values() {
            limits.step(path.fields.len().saturating_add(1))?;
        }
        for path in self.reads.keys() {
            limits.step(path.fields.len().saturating_add(1))?;
        }
        Ok(())
    }

    fn forget_reads(&mut self, limits: &mut Limits) -> Result<(), Unknown> {
        limits.step(self.reads.len())?;
        self.reads.clear();
        Ok(())
    }

    fn havoc(&mut self, limits: &mut Limits) -> Result<(), Unknown> {
        self.havoc_with_private_scalars(None, limits)
    }

    fn havoc_with_private_scalars(
        &mut self,
        addressed: Option<&BTreeSet<LocalId>>,
        limits: &mut Limits,
    ) -> Result<(), Unknown> {
        self.havoc_with_retained_reads(addressed, BTreeMap::new(), limits)
    }
}

/// Conservative entry stability for a repeatedly callable environment. This
/// is a program-state footprint, independent of trait/type proposition solving.
fn mutable_capture_paths(
    body: &Expr,
    captures: &[nir::program::Capture],
    immutable: &BTreeSet<LocalId>,
    limits: &mut Limits,
) -> Result<BTreeMap<LocalId, BTreeSet<Vec<(nir::program::FieldOwner, usize)>>>, Reason> {
    if captures.is_empty() {
        return Ok(BTreeMap::new());
    }
    fn may_alias(ty: &Term, limits: &mut Limits, depth: usize) -> Result<bool, Unknown> {
        limits.step(1)?;
        if depth >= 128 {
            return Err(Unknown::ConditionDepthLimit);
        }
        match ty {
            Term::Primitive(_)
            | Term::Function { .. }
            | Term::UnsafeFunction(_)
            | Term::PureFunction(_)
            | Term::ComptimeFunction(_)
            | Term::NormalFormFunction(..) => Ok(false),
            Term::Record(fields) => {
                for (_, ty) in fields {
                    if may_alias(ty, limits, depth + 1)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Term::Tuple(fields)
            | Term::Closure {
                environment: fields,
                ..
            } => {
                for field in fields {
                    if may_alias(field, limits, depth + 1)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            // Nominal/opaque layouts require a memory preservation contract.
            _ => Ok(true),
        }
    }
    let mut roots = BTreeSet::new();
    let mut aliases = false;
    for capture in captures {
        roots.insert(capture.binding);
        aliases |= may_alias(&capture.ty, limits, 0)?;
    }
    let mut changed: BTreeMap<LocalId, BTreeSet<Vec<(nir::program::FieldOwner, usize)>>> =
        BTreeMap::new();
    let mut unknown_write = false;
    let mut fuel = limits.arithmetic.steps;
    let result = iir::visit::expression(body, &mut fuel, |expression, fuel| {
        match &expression.kind {
            K::Assign { place, .. } | K::BitAssign { place, .. } | K::BitUpdate { place, .. }
                if roots.contains(&place.root) =>
            {
                *fuel = fuel
                    .checked_sub(place.fields.len())
                    .ok_or("capture path budget exhausted")?;
                changed
                    .entry(place.root)
                    .or_default()
                    .insert(place.fields.clone());
            }
            K::AddressOf(_) | K::WritePointer { .. } | K::BitWritePointer { .. } => {
                unknown_write = true
            }
            K::Call { .. }
            | K::EffectHandle { .. }
            | K::EffectRequest { .. }
            | K::EffectRun { .. }
                if aliases =>
            {
                unknown_write = true
            }
            _ => {}
        }
        Ok(())
    });
    limits.arithmetic.steps = fuel;
    result.map_err(|_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()))?;
    if unknown_write {
        for root in roots {
            // A staged input proven neither written nor address-exposed by
            // the enclosing traversal cannot be changed by an opaque callee.
            // Keep direct write paths above even for inconsistent input IR.
            if !immutable.contains(&root) {
                changed.entry(root).or_default().insert(vec![]);
            }
        }
    }
    Ok(changed)
}

fn place(id: LocalId) -> PlaceId {
    PlaceId {
        owner: u64::from(id.owner),
        local: id.index,
    }
}

fn insert_pointer_target(
    targets: &mut Vec<nir::program::Place>,
    target: nir::program::Place,
    fuel: &mut usize,
) -> Result<(), Unknown> {
    let mut index = targets.len();
    for (offset, previous) in targets.iter().enumerate() {
        *fuel = fuel
            .checked_sub(
                previous
                    .fields
                    .len()
                    .saturating_add(target.fields.len())
                    .saturating_add(1),
            )
            .ok_or_else(|| Unknown::from(comptime_runtime::Error::BudgetExhausted))?;
        match (&previous.root, &previous.fields).cmp(&(&target.root, &target.fields)) {
            std::cmp::Ordering::Equal => return Ok(()),
            std::cmp::Ordering::Greater => {
                index = offset;
                break;
            }
            std::cmp::Ordering::Less => {}
        }
    }
    *fuel = fuel
        .checked_sub(targets.len().saturating_add(1))
        .ok_or_else(|| Unknown::from(comptime_runtime::Error::BudgetExhausted))?;
    targets.insert(index, target);
    Ok(())
}

/// Recognize only a syntactically fixed address of owned local storage. Pointer
/// locals, calls, branches and arbitrary pointer computations remain unknown.
fn direct_pointer_place(
    expr: &Expr,
    fuel: &mut usize,
) -> Result<Option<nir::program::Place>, String> {
    syntactic_place(expr, fuel, true)
}

fn field_owner_kind(owner: nir::program::FieldOwner) -> AggregateKind {
    match owner {
        nir::program::FieldOwner::Nominal(id) => AggregateKind::Record(id),
        nir::program::FieldOwner::Anonymous => AggregateKind::AnonymousRecord,
    }
}

fn syntactic_place(
    expr: &Expr,
    fuel: &mut usize,
    mut pointer: bool,
) -> Result<Option<nir::program::Place>, String> {
    let mut current = expr;
    let mut fields = Vec::new();
    for _ in 0..128 {
        *fuel = fuel.checked_sub(1).ok_or("pointer path budget exhausted")?;
        match (&current.kind, pointer) {
            (
                K::PointerField {
                    pointer: base,
                    declaration,
                    index,
                },
                true,
            ) => {
                fields.push((nir::program::FieldOwner::Nominal(*declaration), *index));
                current = base;
            }
            (
                K::PointerAnonymousField {
                    pointer: base,
                    index,
                    ..
                },
                true,
            ) => {
                fields.push((nir::program::FieldOwner::Anonymous, *index));
                current = base;
            }
            (K::AnonymousField { value, index, .. }, false) => {
                fields.push((nir::program::FieldOwner::Anonymous, *index));
                current = value;
            }
            (K::AddressOf(value), true) => {
                pointer = false;
                current = value;
            }
            (
                K::Field {
                    value,
                    declaration,
                    index,
                },
                false,
            ) => {
                fields.push((nir::program::FieldOwner::Nominal(*declaration), *index));
                current = value;
            }
            (K::Local(root), false) => {
                fields.reverse();
                return Ok(Some(nir::program::Place {
                    root: *root,
                    fields,
                }));
            }
            _ => return Ok(None),
        }
    }
    Ok(None)
}

fn domain(ty: &Term, limits: &mut Limits) -> Result<Option<Interval>, Unknown> {
    domain_in(ty, None, limits)
}

fn domain_in(
    ty: &Term,
    target: Option<nir::target::TargetData>,
    limits: &mut Limits,
) -> Result<Option<Interval>, Unknown> {
    let Term::Primitive(primitive) = ty else {
        return Ok(None);
    };
    // Logical 0/1 encoding in the program prover, not a runtime ABI/layout.
    if *primitive == nir::Primitive::Bool {
        return Ok(Some(Interval::new(
            Integer::zero(),
            Integer::from_u128(1),
            limits,
        )?));
    }
    // Unicode scalar order, independent of storage layout. The convex range
    // deliberately includes the surrogate gap: this is an overapproximation,
    // never permission to construct an invalid character or perform arithmetic.
    if *primitive == nir::Primitive::Char {
        return Ok(Some(Interval::new(
            Integer::zero(),
            Integer::from_u128(0x10ffff),
            limits,
        )?));
    }
    target
        .map_or_else(
            || primitive.fixed_integer_layout(),
            |target| target.integer_layout(*primitive),
        )
        .map(|(signed, width)| Interval::machine(width as u16, signed, limits))
        .transpose()
}

fn hull(a: &Interval, b: &Interval, limits: &mut Limits) -> Result<Interval, Unknown> {
    let lower = if limits.compare(a.lower(), b.lower())?.is_lt() {
        a.lower()
    } else {
        b.lower()
    };
    let upper = if limits.compare(a.upper(), b.upper())?.is_gt() {
        a.upper()
    } else {
        b.upper()
    };
    Interval::new(limits.integer(lower)?, limits.integer(upper)?, limits)
}

fn bind(
    state: &mut State,
    local: LocalId,
    ty: &Term,
    bound: Option<Interval>,
    limits: &mut Limits,
) -> Result<(), Unknown> {
    bind_place(state, place(local), ty, bound, limits)
}

fn bind_place(
    state: &mut State,
    place: PlaceId,
    ty: &Term,
    bound: Option<Interval>,
    limits: &mut Limits,
) -> Result<(), Unknown> {
    // Rebinding an existing pointer name invalidates its observation identity,
    // including malformed/reused IR bindings and pattern-delivered parameters.
    if let Ok(owner) = u32::try_from(place.owner) {
        limits.step(state.reads.len())?;
        let root = self::place(LocalId {
            owner,
            index: place.local,
        });
        state.reads.retain(|address, _| address.root != root);
    }
    state.invalidate_paths(Some(place), &[], limits)?;
    state.aggregates.remove(&place);
    if matches!(
        ty,
        Term::ErrorResult { .. }
            | Term::Optional(_)
            | Term::Nominal { .. }
            | Term::Tuple(_)
            | Term::Primitive(nir::Primitive::Integer)
    ) {
        state.aggregates.insert(place, Value::unknown(ty, limits)?);
    }
    let domain = domain_in(ty, state.target, limits)?;
    let bound = match (bound, &domain) {
        (Some(bound), _) => Some(bound),
        (None, Some(domain)) => Some(domain.copy(limits)?),
        _ => None,
    };
    state.domains.insert(place, domain);
    match bound {
        Some(bound) => {
            state.facts.assign(place, bound)?;
        }
        None => {
            state.facts.invalidate(place)?;
        }
    }
    Ok(())
}

use nir::callable_source::RegionDeclarations;

pub fn analyze(function: &Function, limits: &mut Limits) -> Result<Report, Error> {
    analyze_impl(
        CallableProgram::function(function),
        &function.requirements,
        None,
        None,
        None,
        None,
        None,
        limits,
        true,
    )
}

pub fn analyze_in_package(
    package: &nir::program::Package,
    function: &Function,
    limits: &mut Limits,
) -> Result<Report, Error> {
    analyze_impl(
        CallableProgram::function(function),
        &function.requirements,
        Some(package),
        None,
        None,
        None,
        None,
        limits,
        true,
    )
}

pub(crate) fn analyze_in_package_with_context<'a>(
    package: &'a nir::program::Package,
    declarations: Option<std::rc::Rc<crate::declarations::Metadata<'a>>>,
    declaration_source: Option<::materialization::DeclarationSource<'a>>,
    function: &Function,
    limits: &mut Limits,
) -> Result<Report, Error> {
    analyze_impl(
        CallableProgram::function(function),
        &function.requirements,
        Some(package),
        None,
        None,
        declarations,
        declaration_source,
        limits,
        true,
    )
}

/// Recheck program contracts, machine arithmetic and bit endpoints after
/// staging has exposed concrete types and callable targets. The package must
/// include the residual runtime-instance overlay. Bodies without these
/// obligations retain their independent resource-verification path.
pub fn validate_residual_contracts(
    package: &nir::program::Package,
    function: &Function,
    limits: &mut Limits,
) -> Result<(), Error> {
    let declarations = std::rc::Rc::new(crate::declarations::Metadata::new(Some(package)));
    validate_residual_contracts_with_declarations(package, declarations, function, limits)
}

pub(crate) fn validate_residual_contracts_with_declarations<'a>(
    package: &'a nir::program::Package,
    declarations: std::rc::Rc<crate::declarations::Metadata<'a>>,
    function: &Function,
    limits: &mut Limits,
) -> Result<(), Error> {
    let mut required = !function.preconditions.is_empty()
        || !function.postconditions.is_empty()
        || package.safety_contracts.is_verified(function.declaration)
        || !package
            .safety_contracts
            .decreases_for(function.declaration)
            .is_empty();
    let mut invalid_target = false;
    iir::visit::expressions(function, &mut limits.arithmetic.steps, |expr, fuel| {
        required |= nir::program::machine_integer_type_in(expr, package.target).is_some()
            || matches!(
                expr.kind,
                K::RequirePredicate(_)
                    | K::EnsurePredicate(_)
                    | K::BitIndex(..)
                    | K::BitWindow { .. }
                    | K::BitUpdate { .. }
                    | K::BitWritePointer { .. }
            );
        let K::Call { callee, .. } = &expr.kind else {
            return Ok(());
        };
        let (declaration, arguments) = match &callee.kind {
            K::Function(declaration) => (*declaration, &[][..]),
            K::FunctionInstance {
                declaration,
                arguments,
            } => (*declaration, arguments.as_slice()),
            _ => return Ok(()),
        };
        let (target, _) = match declarations.runtime_body_checked(declaration, arguments, fuel) {
            Ok(found) => found,
            Err(error) if crate::declarations::is_budget_error(error) => {
                return Err(error.into());
            }
            Err(_) => {
                invalid_target = true;
                return Err("residual contract target is missing or ambiguous".into());
            }
        };
        required |= !target.preconditions.is_empty();
        Ok(())
    })
    .map_err(|_| Error {
        source: function.body.source,
        reason: if invalid_target {
            Reason::InvalidSignature
        } else {
            Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into())
        },
    })?;
    if required {
        analyze_impl(
            CallableProgram::function(function),
            &function.requirements,
            Some(package),
            None,
            None,
            Some(declarations),
            None,
            limits,
            false,
        )?;
    }
    Ok(())
}

/// Prove entry predicates imply the listed conclusions in the same parameter
/// state. No executable body, return value or exit snapshot is manufactured.
/// Preconditions and conclusions must already be checked program predicates.
pub fn prove_implication(
    declaration: &FunctionDeclaration,
    package: Option<&nir::program::Package>,
    limits: &mut Limits,
) -> Result<Report, Error> {
    if declaration.result_binding.is_some()
        || !declaration.entry_snapshots.is_empty()
        || !declaration.defaults.is_empty()
    {
        return Err(Error {
            source: declaration.source,
            reason: Reason::InvalidSignature,
        });
    }
    analyze_impl(
        CallableProgram::declaration(declaration),
        &declaration.requirements,
        package,
        None,
        None,
        None,
        None,
        limits,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn analyze_impl<'a, 'b>(
    program: CallableProgram<'b>,
    requirements: &'b [nir::program::TypePredicate],
    package: Option<&'a nir::program::Package>,
    cache: Option<&'b mut MachineOwnerCache<'a>>,
    imports: Option<&'a RegionDeclarations>,
    declarations: Option<std::rc::Rc<crate::declarations::Metadata<'a>>>,
    declaration_source_override: Option<::materialization::DeclarationSource<'a>>,
    limits: &mut Limits,
    collect_points: bool,
) -> Result<Report, Error>
where
    'a: 'b,
{
    let function = program.parts();
    let source = function.source;
    let error = |reason| Error { source, reason };
    let Term::Function { parameters, result } = program.signature().callable_signature() else {
        return Err(error(Reason::InvalidSignature));
    };
    if parameters.len() != function.parameters.len() {
        return Err(error(Reason::InvalidSignature));
    }
    let mut state = State {
        target: package.and_then(|package| package.target),
        frame: 0,
        facts: Facts::default(),
        domains: BTreeMap::new(),
        aggregates: BTreeMap::new(),
        paths: BTreeMap::new(),
        frozen: BTreeMap::new(),
        reads: BTreeMap::new(),
        read_aliases: BTreeMap::new(),
    };
    // Type premises determine scalar domains; value premises below determine
    // facts within those domains. Never send program predicates to PTC.
    let mut type_context = crate::ptc::Context::with_scope(vec![
        parameters.iter().map(|parameter| parameter.sort).collect(),
    ]);
    let mut contract_budget = 4096;
    for requirement in requirements {
        let formula = crate::ptc::Formula::from_predicate(requirement);
        let before = contract_budget;
        let admitted = crate::ptc::within_limits(&formula, 128, &mut contract_budget);
        limits
            .step(before - contract_budget)
            .map_err(|e| error(Reason::Unknown(e)))?;
        if !admitted {
            return Err(error(Reason::Unsupported));
        }
        type_context.assume(formula);
    }
    for (binding, ty) in function.parameters.iter().zip(parameters) {
        let mut view = None;
        if matches!(
            ty.ty,
            Term::Bound { .. }
                | Term::Rigid { .. }
                | Term::NormalForm { .. }
                | Term::AssociatedType { .. }
                | Term::AssociatedTypeCall(_)
                | Term::ComptimeCall(_)
                | Term::DeferredErrorResult { .. }
                | Term::FieldType { .. }
                | Term::VariantFieldType { .. }
                | Term::TupleAppend { .. }
                | Term::Hole { .. }
        ) {
            let (resolved, used) = type_context.structural_view_metered(
                &ty.ty,
                crate::ptc::Budget {
                    steps: limits.arithmetic.steps.min(4096),
                    ..Default::default()
                },
            );
            limits.step(used).map_err(|e| error(Reason::Unknown(e)))?;
            view = resolved
                .ok()
                .flatten()
                .map(|(ty, _)| ty)
                .filter(|ty| matches!(ty, Term::Primitive(_)));
        }
        bind(
            &mut state,
            *binding,
            view.as_ref().unwrap_or(&ty.ty),
            None,
            limits,
        )
        .map_err(|e| error(Reason::Unknown(e)))?;
    }
    for env in function.env_parameters {
        let mut view = None;
        if matches!(
            env.ty,
            Term::Bound { .. }
                | Term::Rigid { .. }
                | Term::NormalForm { .. }
                | Term::AssociatedType { .. }
                | Term::AssociatedTypeCall(_)
                | Term::ComptimeCall(_)
                | Term::DeferredErrorResult { .. }
                | Term::FieldType { .. }
                | Term::VariantFieldType { .. }
                | Term::TupleAppend { .. }
                | Term::Hole { .. }
        ) {
            let (resolved, used) = type_context.structural_view_metered(
                &env.ty,
                crate::ptc::Budget {
                    steps: limits.arithmetic.steps.min(4096),
                    ..Default::default()
                },
            );
            limits.step(used).map_err(|e| error(Reason::Unknown(e)))?;
            view = resolved
                .ok()
                .flatten()
                .map(|(ty, _)| ty)
                .filter(|ty| matches!(ty, Term::Primitive(_)));
        }
        bind(
            &mut state,
            env.binding,
            view.as_ref().unwrap_or(&env.ty),
            None,
            limits,
        )
        .map_err(|e| error(Reason::Unknown(e)))?;
    }
    // Only explicit address formation can expose a by-value local to pointer
    // aliases. Scan the complete checked function, including nested closures,
    // contracts and defaults; future address-taking is conservatively included.
    let mut addressed_locals = BTreeSet::new();
    let mut written_locals = BTreeSet::new();
    nir::visit::program_expressions(program, &mut limits.arithmetic.steps, |expr, fuel| {
        if let K::Assign { place, .. } | K::BitAssign { place, .. } | K::BitUpdate { place, .. } =
            &expr.kind
        {
            written_locals.insert(place.root);
        }
        if let K::EffectHandle { handlers, .. } = &expr.kind {
            for handler in handlers {
                for arm in &handler.arms {
                    addressed_locals.extend(patterns::handler_arm_writes(arm, fuel)?);
                }
            }
        }
        if let K::AddressOf(value) = &expr.kind {
            iir::visit::expression(value, fuel, |operand, _| {
                if let K::Local(binding) = operand.kind {
                    addressed_locals.insert(binding);
                }
                Ok(())
            })?;
        }
        Ok(())
    })
    .map_err(|_| {
        error(Reason::Unknown(
            comptime_runtime::Error::BudgetExhausted.into(),
        ))
    })?;
    // Erased inputs may be reconstructed as ordinary locals in runtime
    // instances. Preserve only inputs whose reconstruction neither changes
    // nor escapes; this does not freeze pointees or mutable runtime copies.
    if function.phase == nir::program::FunctionPhase::Runtime {
        for (binding, parameter) in function.parameters.iter().zip(parameters) {
            if parameter.sort != nir::Sort::Runtime
                && !addressed_locals.contains(binding)
                && !written_locals.contains(binding)
            {
                state.frozen.insert(place(*binding), parameter.ty.clone());
            }
        }
    }
    let (declaration_source, declarations, method_callees, memory_summaries) = match cache {
        Some(cache) => (
            Some(cache.source),
            cache.declarations.clone(),
            super::memory::MethodCalleesStorage::Borrowed(&mut cache.method_callees),
            SummaryCacheStorage::Borrowed(&mut cache.memory_summaries),
        ),
        None => (
            declaration_source_override,
            declarations
                .unwrap_or_else(|| std::rc::Rc::new(crate::declarations::Metadata::new(package))),
            Default::default(),
            Default::default(),
        ),
    };
    let mut site_indices = BTreeMap::new();
    if collect_points && let Some(body) = function.body {
        let mut next_site = 0usize;
        nir::visit::expression(body, &mut limits.arithmetic.steps, |expr, _| {
            site_indices
                .entry(expr as *const Expr as usize)
                .or_insert(ExprSite(next_site));
            next_site += 1;
            Ok(())
        })
        .map_err(|_| {
            error(Reason::Unknown(
                comptime_runtime::Error::BudgetExhausted.into(),
            ))
        })?;
    }
    let current_declaration = function.declaration();
    let current_decreases = package
        .zip(current_declaration)
        .map(|(pkg, decl)| pkg.safety_contracts.decreases_for(decl).to_vec())
        .unwrap_or_default();
    let mut walker = Walker {
        handler_unstable_locals: Some(addressed_locals.union(&written_locals).copied().collect()),
        addressed_locals,
        written_locals,
        type_context,
        input_frames: vec![parameters.iter().map(|p| p.sort).collect()],
        next_frame: 1,
        limits,
        package,
        declaration_source,
        method_callees,
        imports,
        associated_world: None,
        declarations,
        points: vec![],
        site_indices,
        collect_points,
        failure_source: None,
        closure_context: vec![],
        single_pass_exits: BTreeMap::new(),
        current_declaration,
        current_parameters: function.parameters.to_vec(),
        current_decreases,
        entry_decreases_places: Vec::new(),
        loop_contexts: BTreeMap::new(),
        next_field: 0,
        captured_values: BTreeMap::new(),
        associated_scalars: Vec::new(),
        assuming_postcondition: false,
        memory_summaries,
        failed_memory_summaries: std::collections::HashMap::new(),
        exit_contract: Some(ExitContract {
            conditions: function.postconditions,
            binding: function.result_binding,
            ty: if let Term::Computation { result, .. } = result.as_ref() {
                result.as_ref()
            } else {
                result.as_ref()
            },
        }),
    };
    // Publish aggregate field domains before preconditions and entry snapshots.
    // This is an analysis representation; declaration-side types stay intact.
    for (binding, parameter) in function.parameters.iter().zip(parameters) {
        let value = walker.unknown_value(&parameter.ty).map_err(&error)?;
        if value.fields.is_some() || value.nominal_type.is_some() {
            state.aggregates.insert(place(*binding), value);
        }
    }
    for condition in function.preconditions {
        let spec_only = match walker.package {
            Some(pkg) => nir::program::is_spec_only_predicate_in_package(
                condition,
                pkg,
                &mut walker.limits.arithmetic.steps,
            ),
            None => {
                nir::program::is_spec_only_predicate(condition, &mut walker.limits.arithmetic.steps)
            }
        }
        .unwrap_or(false);
        if spec_only {
            continue;
        }
        let checked = walker.eval(condition, &mut state, 0)?;
        let Some(condition) = checked.condition else {
            return Err(error(Reason::Unsupported));
        };
        state
            .facts
            .assume(&condition, true, walker.limits)
            .map_err(|e| error(Reason::Unknown(e)))?;
    }
    for snapshot in function.entry_snapshots {
        let index = function
            .parameters
            .iter()
            .position(|p| *p == snapshot.parameter)
            .ok_or_else(|| error(Reason::InvalidSignature))?;
        walker
            .materialize_entry_fields(&mut state, snapshot.parameter)
            .map_err(|reason| error(reason))?;
        let value = walker
            .local_value(&state, snapshot.parameter)
            .map_err(|reason| error(reason))?;
        walker
            .bind_related_value(&mut state, snapshot.binding, &parameters[index].ty, value)
            .map_err(|reason| error(reason))?;
        state
            .frozen
            .insert(place(snapshot.binding), parameters[index].ty.clone());
    }
    if !walker.current_decreases.is_empty() {
        let metrics = walker.current_decreases.clone();
        for metric in &metrics {
            let entry_val = walker.eval(metric, &mut state, 0)?;
            walker
                .require_non_negative(&entry_val, &state, metric.source)
                .map_err(|reason| Error {
                    source: walker.failure_source.unwrap_or(metric.source),
                    reason,
                })?;
            let snapped_place = walker
                .snapshot_entry_decreases(&mut state, metric, entry_val)
                .map_err(|reason| Error {
                    source: walker.failure_source.unwrap_or(metric.source),
                    reason,
                })?;
            walker.entry_decreases_places.push(snapped_place);
        }
    }
    match function.body {
        Some(body) if function.postconditions.is_empty() => {
            walker.eval(body, &mut state, 0)?;
        }
        Some(body) => {
            walker.tail(body, &mut state, 0).map_err(|reason| Error {
                source: walker.failure_source.unwrap_or(source),
                reason,
            })?;
        }
        None => {
            walker
                .check_conclusions(function.postconditions, &mut state, 0)
                .map_err(|reason| Error {
                    source: walker.failure_source.unwrap_or(source),
                    reason,
                })?;
        }
    }
    Ok(Report {
        points: walker.points,
        exit: state.facts,
    })
}
struct ExitContract<'a> {
    conditions: &'a [Expr],
    binding: Option<LocalId>,
    ty: &'a Term,
}

struct CallMemoryPlan {
    writes: Vec<(nir::program::Place, Term)>,
    returned: Option<Vec<nir::program::Place>>,
}

enum SummaryCacheStorage<'a> {
    Owned(super::memory::SummaryCache),
    Borrowed(&'a mut super::memory::SummaryCache),
}

impl Default for SummaryCacheStorage<'_> {
    fn default() -> Self {
        Self::Owned(Default::default())
    }
}

impl SummaryCacheStorage<'_> {
    fn as_ref(&self) -> &super::memory::SummaryCache {
        match self {
            Self::Owned(cache) => cache,
            Self::Borrowed(cache) => cache,
        }
    }

    fn as_mut(&mut self) -> &mut super::memory::SummaryCache {
        match self {
            Self::Owned(cache) => cache,
            Self::Borrowed(cache) => cache,
        }
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.as_ref().is_empty()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.as_ref().len()
    }
}

struct MachineOwnerCache<'a> {
    source: type_resolution::dispatch::DeclarationSource<'a>,
    declarations: std::rc::Rc<crate::declarations::Metadata<'a>>,
    method_callees: super::memory::MethodCallees,
    memory_summaries: super::memory::SummaryCache,
}

impl<'a> MachineOwnerCache<'a> {
    fn new(
        package: &'a nir::program::Package,
        source: type_resolution::dispatch::DeclarationSource<'a>,
    ) -> Self {
        let declarations = std::rc::Rc::new(crate::declarations::Metadata::new(Some(package)));
        let mut prep_fuel = package
            .functions
            .len()
            .saturating_mul(4)
            .saturating_add(package.quote_templates.len().saturating_mul(2))
            .saturating_add(package.runtime_instances.len().saturating_mul(2))
            .saturating_add(16_384);
        declarations.warm_indexes(&mut prep_fuel);
        Self {
            source,
            declarations,
            method_callees: super::memory::MethodCallees::default(),
            memory_summaries: super::memory::SummaryCache::default(),
        }
    }
}

struct LoopVerifyContext {
    header_obligations: BTreeSet<usize>,
    invariants: Vec<(Expr, SourceRange)>,
    decreases: Vec<(Expr, Expr, SourceRange)>,
    exits: Vec<State>,
}

struct Walker<'a> {
    addressed_locals: BTreeSet<LocalId>,
    // Handler arms can run at arbitrary request points, so preserve only
    // lexical scalars neither written nor address-exposed anywhere in the body.
    handler_unstable_locals: Option<BTreeSet<LocalId>>,
    written_locals: BTreeSet<LocalId>,
    type_context: crate::ptc::Context,
    // Type bindings are separate from symbolic program-state frames.
    input_frames: Vec<Vec<nir::Sort>>,
    next_frame: u64,
    memory_summaries: SummaryCacheStorage<'a>,
    failed_memory_summaries: std::collections::HashMap<iir::InstanceKey, usize>,
    exit_contract: Option<ExitContract<'a>>,
    assuming_postcondition: bool,
    next_field: u32,
    captured_values: BTreeMap<nir::DeclarationId, (Term, PlaceId)>,
    associated_scalars: Vec<(
        (nir::program::InterfaceInstance, nir::DeclarationId, Term),
        Term,
        PlaceId,
    )>,
    limits: &'a mut Limits,
    package: Option<&'a nir::program::Package>,
    declaration_source: Option<type_resolution::dispatch::DeclarationSource<'a>>,
    method_callees: super::memory::MethodCalleesStorage<'a>,
    imports: Option<&'a RegionDeclarations>,
    declarations: std::rc::Rc<crate::declarations::Metadata<'a>>,
    associated_world: Option<type_resolution::dispatch::DeclarationWorld<'a>>,
    points: Vec<Point>,
    site_indices: BTreeMap<usize, ExprSite>,
    // Final validation consumes only success/failure, not report snapshots.
    collect_points: bool,
    failure_source: Option<SourceRange>,
    closure_context: Vec<SourceRange>,
    single_pass_exits: BTreeMap<LocalId, Vec<State>>,
    current_declaration: Option<nir::DeclarationId>,
    current_parameters: Vec<LocalId>,
    current_decreases: Vec<Expr>,
    entry_decreases_places: Vec<PlaceId>,
    loop_contexts: BTreeMap<LocalId, LoopVerifyContext>,
}

impl Walker<'_> {
    fn target(&self) -> Option<nir::target::TargetData> {
        self.package.and_then(|package| package.target)
    }

    fn integer_layout(&self, primitive: nir::Primitive) -> Option<(bool, u32)> {
        self.target().map_or_else(
            || primitive.fixed_integer_layout(),
            |target| target.integer_layout(primitive),
        )
    }

    fn unknown_value(&mut self, ty: &Term) -> Result<Value, Reason> {
        self.unknown_value_at(ty, 0)
    }

    fn unknown_value_at(&mut self, ty: &Term, depth: usize) -> Result<Value, Reason> {
        self.limits.step(1)?;
        if depth >= 128 {
            return Err(Reason::DepthLimit);
        }
        if let Some(fields) = self.tuple_field_types(ty)? {
            let mut values = Vec::with_capacity(fields.len());
            for field in &fields {
                values.push(self.unknown_value_at(field, depth + 1)?);
            }
            return Ok(Value {
                nominal_type: Some(std::sync::Arc::new(ty.clone())),
                aggregate_kind: Some(AggregateKind::Tuple),
                fields: Some(values),
                ..Value::default()
            });
        }
        if let Term::Record(fields) = ty {
            let mut values = Vec::with_capacity(fields.len());
            for (_, field) in fields {
                values.push(self.unknown_value_at(field, depth + 1)?);
            }
            return Ok(Value {
                nominal_type: Some(std::sync::Arc::new(ty.clone())),
                aggregate_kind: Some(AggregateKind::AnonymousRecord),
                fields: Some(values),
                ..Value::default()
            });
        }
        let ty = self.scalar_type_view(ty)?;
        let mut value = Value::unknown(&ty, self.limits)?;
        value.range = domain_in(&ty, self.target(), self.limits)?;
        if let (Term::Nominal { declaration, .. }, Some(package)) = (&ty, self.package) {
            self.limits.step(package.enums.len())?;
            if package.enums.iter().any(|definition| {
                definition.declaration == *declaration && definition.variants.len() == 1
            }) {
                // The declaration determines the sole tag even when its
                // payload is unknown. Leave recursive fields lazy.
                value.aggregate_kind = Some(AggregateKind::Variant(*declaration, 0));
            }
        }
        Ok(value)
    }

    fn tuple_field_types(&mut self, ty: &Term) -> Result<Option<Vec<Term>>, Reason> {
        if !matches!(
            ty,
            Term::Tuple(_)
                | Term::NormalForm { .. }
                | Term::Bound { .. }
                | Term::Rigid { .. }
                | Term::AssociatedType { .. }
                | Term::AssociatedTypeCall(_)
                | Term::ComptimeCall(_)
                | Term::DeferredErrorResult { .. }
                | Term::FieldType { .. }
                | Term::VariantFieldType { .. }
                | Term::TupleAppend { .. }
                | Term::Hole { .. }
        ) {
            return Ok(None);
        }
        crate::associated::charge_projection_copy(ty, &mut self.limits.arithmetic.steps)
            .map_err(|_| Reason::Unsupported)?;
        if let Term::Tuple(fields) = ty {
            return Ok(Some(fields.clone()));
        }
        let Some(package) = self.package else {
            return Ok(None);
        };
        let is_tuple = |id| {
            package
                .normal_forms
                .iter()
                .any(|head| head.declaration == id && head.role == nir::normal_forms::Role::Tuple)
        };
        if let Term::NormalForm { head, .. } = ty {
            if let Some(fields) = package
                .normal_forms
                .iter()
                .find(|metadata| metadata.declaration == *head)
                .and_then(|metadata| metadata.tuple_elements(ty))
            {
                return Ok(Some(fields.to_vec()));
            }
        }
        let (view, used) = self.type_context.structural_view_with_heads_metered(
            ty,
            crate::ptc::Budget {
                steps: self.limits.arithmetic.steps.min(4096),
                ..Default::default()
            },
            is_tuple,
        );
        self.limits.step(used)?;
        let Some((view, _)) = view.ok().flatten() else {
            return Ok(None);
        };
        crate::associated::charge_projection_copy(&view, &mut self.limits.arithmetic.steps)
            .map_err(|_| Reason::Unsupported)?;
        if let Term::Tuple(fields) = view {
            return Ok(Some(fields));
        }
        let Term::NormalForm { head, .. } = &view else {
            return Ok(None);
        };
        let Some(fields) = package
            .normal_forms
            .iter()
            .find(|metadata| metadata.declaration == *head)
            .and_then(|metadata| metadata.tuple_elements(&view))
        else {
            return Ok(None);
        };
        Ok(Some(fields.to_vec()))
    }

    fn scalar_type_view(&mut self, ty: &Term) -> Result<Term, Reason> {
        if !matches!(
            ty,
            Term::Bound { .. }
                | Term::Rigid { .. }
                | Term::NormalForm { .. }
                | Term::AssociatedType { .. }
                | Term::AssociatedTypeCall(_)
                | Term::ComptimeCall(_)
                | Term::DeferredErrorResult { .. }
                | Term::FieldType { .. }
                | Term::VariantFieldType { .. }
                | Term::TupleAppend { .. }
                | Term::Hole { .. }
        ) {
            return Ok(ty.clone());
        }
        // A query limit is not its cost. Charge the metered work, including
        // failed lookups, so repeated generic scalar observations do not
        // consume the entire allowance when no structural view is available.
        let (view, used) = self.type_context.structural_view_metered(
            ty,
            crate::ptc::Budget {
                steps: self.limits.arithmetic.steps.min(4096),
                ..Default::default()
            },
        );
        self.limits.step(used)?;
        Ok(view
            .ok()
            .flatten()
            .map(|(view, _)| view)
            .filter(|view| matches!(view, Term::Primitive(_)))
            .unwrap_or_else(|| ty.clone()))
    }

    fn external_read_path(&mut self, pointer: &Expr) -> Result<Option<FieldPath>, Reason> {
        Ok(external_read_path(pointer, self.limits)?)
    }

    fn aliased_read_path(
        &mut self,
        pointer: &Expr,
        state: &State,
    ) -> Result<Option<FieldPath>, Reason> {
        let Some(path) = self.external_read_path(pointer)? else {
            return Ok(None);
        };
        self.canonical_read_path(path, state).map(Some)
    }

    fn canonical_read_path(
        &mut self,
        mut path: FieldPath,
        state: &State,
    ) -> Result<FieldPath, Reason> {
        if let Some((original, source_version, alias_version)) = state.read_aliases.get(&path.root)
        {
            self.limits.step(
                original
                    .fields
                    .len()
                    .saturating_add(path.fields.len())
                    .saturating_add(1),
            )?;
            if state.facts.value(path.root) == Some(*alias_version)
                && state.facts.value(original.root) == Some(*source_version)
            {
                let mut fields = original.fields.clone();
                fields.extend(path.fields);
                path = FieldPath {
                    root: original.root,
                    fields,
                };
            }
        }
        Ok(path)
    }

    fn pointer_value_origins(
        &mut self,
        value: &Value,
        state: &State,
    ) -> Result<Option<Vec<PointerOrigin>>, Reason> {
        if let Some((frame, targets)) = &value.pointer_origins {
            if *frame != state.frame {
                return Ok(None);
            }
            for target in targets {
                self.limits.step(target.path_len().saturating_add(1))?;
                if !target.current(state) {
                    return Ok(None);
                }
            }
            return Ok(Some(targets.clone()));
        }
        if let Some((frame, targets)) = value.copy_pointer_target(self.limits)? {
            return Ok((frame == state.frame)
                .then(|| targets.into_iter().map(PointerOrigin::Local).collect()));
        }
        let Some(projection) = &value.projection else {
            return Ok(None);
        };
        if state.facts.value(projection.path.root) != Some(projection.root_version) {
            return Ok(None);
        }
        self.limits
            .step(projection.path.fields.len().saturating_add(1))?;
        let path = self.canonical_read_path(projection.path.clone(), state)?;
        Ok(state
            .facts
            .value(path.root)
            .map(|root_version| vec![PointerOrigin::External(Projection { root_version, path })]))
    }

    fn pointer_input_origins(
        &mut self,
        value: &Value,
        fields: &[usize],
        state: &State,
    ) -> Result<Option<Vec<PointerOrigin>>, Reason> {
        if fields.is_empty() {
            return self.pointer_value_origins(value, state);
        }
        // Formal nominal inputs may have no materialized payload yet. Obtain
        // their owned layout from declarations, without unfolding type heads.
        let mut expanded = value.snapshot(self.limits, 0)?;
        if let Some(source) = &value.projection {
            self.limits
                .step(source.path.fields.len().saturating_add(1))?;
            expanded.projection = Some(source.clone());
        }
        self.expand_owned_shape(&mut expanded, 0)?;
        let mut value = &expanded;
        let mut projection = None;
        for index in fields {
            self.limits.step(1)?;
            if let Some(source) = &value.projection {
                self.limits
                    .step(source.path.fields.len().saturating_add(1))?;
                projection = Some(source.clone());
            }
            let Some(kind) = value.aggregate_kind else {
                return Ok(None);
            };
            let Some(field) = value.fields.as_ref().and_then(|fields| fields.get(*index)) else {
                return Ok(None);
            };
            if let Some(path) = &mut projection {
                path.path.fields.push((kind, *index));
            }
            value = field;
        }
        // Explicit leaf origins override its container's structural projection.
        if value.pointer_origins.is_some() || value.projection.is_some() || fields.is_empty() {
            return self.pointer_value_origins(value, state);
        }
        self.pointer_value_origins(
            &Value {
                projection,
                ..Value::default()
            },
            state,
        )
    }

    fn pointer_value_path(
        &mut self,
        value: &Value,
        state: &State,
    ) -> Result<Option<FieldPath>, Reason> {
        Ok(self
            .pointer_value_origins(value, state)?
            .filter(|targets| targets.len() == 1)
            .and_then(|mut targets| targets.pop())
            .and_then(|target| match target {
                PointerOrigin::External(p) => Some(p.path),
                PointerOrigin::Local(_) => None,
            }))
    }

    fn observe_external_read(
        &mut self,
        pointer: &Expr,
        ty: &Term,
        state: &mut State,
    ) -> Result<Value, Reason> {
        let Some(address) = self.aliased_read_path(pointer, state)? else {
            return self.unknown_value(ty);
        };
        self.observe_external_path(address, ty, state)
    }

    fn observe_external_path(
        &mut self,
        address: FieldPath,
        ty: &Term,
        state: &mut State,
    ) -> Result<Value, Reason> {
        let view = self.scalar_type_view(ty)?;
        let pointer_slot = matches!(view, Term::Pointer(_));
        if !pointer_slot
            && !matches!(view, Term::Primitive(p) if p == nir::Primitive::Bool || self.integer_layout(p).is_some())
        {
            return self.unknown_value(ty);
        }
        self.limits.step(1)?;
        if let Some((previous, root)) = state.reads.get(&address) {
            if previous == &view {
                return self.local_value_at(state, *root);
            }
        }
        let root = if pointer_slot {
            // Each observed load gets an independent pointer identity. A later
            // store retires the read cache; reloading must allocate a new root.
            let local = self.next_field;
            self.next_field = local.checked_add(1).ok_or(Unknown::VersionExhausted)?;
            PlaceId {
                owner: u64::MAX - 1,
                local,
            }
        } else {
            self.result_root(&view)?.ok_or(Reason::Unsupported)?
        };
        let value = self.unknown_value(&view)?;
        bind_value_place(state, root, &view, value, self.limits)?;
        state.reads.insert(address, (view, root));
        self.local_value_at(state, root)
    }

    fn contract_pointer_origins(
        &mut self,
        pointer: &Expr,
        bindings: &[LocalId],
        arguments: &BTreeMap<(usize, Vec<usize>), Vec<PointerOrigin>>,
        state: &mut State,
        depth: usize,
    ) -> Result<Option<Vec<PointerOrigin>>, Reason> {
        self.limits.step(1)?;
        if depth >= 128 {
            return Err(Reason::DepthLimit);
        }
        if let Some(path) = self.external_read_path(pointer)? {
            self.limits.step(bindings.len())?;
            let Some(parameter) = bindings
                .iter()
                .position(|binding| place(*binding) == path.root)
            else {
                return Ok(None);
            };
            let owned = owned_pointer_input_path(pointer, self.limits)?;
            let Some(inputs) = arguments.get(&(parameter, owned.clone())) else {
                return Ok(None);
            };
            let mut fields = Vec::new();
            for (kind, index) in &path.fields[owned.len()..] {
                let owner = match kind {
                    AggregateKind::Record(id) => nir::program::FieldOwner::Nominal(*id),
                    AggregateKind::AnonymousRecord => nir::program::FieldOwner::Anonymous,
                    _ => return Ok(None),
                };
                fields.push((owner, *index));
            }
            let mut origins = Vec::new();
            for input in inputs {
                self.limits.step(
                    input
                        .path_len()
                        .saturating_add(fields.len())
                        .saturating_add(1),
                )?;
                if !input.current(state) {
                    return Ok(None);
                }
                let mut origin = input.clone();
                origin.project(&fields);
                insert_pointer_origin(&mut origins, origin, self.limits)?;
            }
            return Ok(Some(origins));
        }
        match &pointer.kind {
            K::ReadPointer(base) => {
                let Some(inputs) =
                    self.contract_pointer_origins(base, bindings, arguments, state, depth + 1)?
                else {
                    return Ok(None);
                };
                let mut origins = Vec::new();
                for input in inputs {
                    let value = self.read_pointer_origin(input, &pointer.ty, state)?;
                    let Some(loaded) = self.pointer_value_origins(&value, state)? else {
                        return Ok(None);
                    };
                    for origin in loaded {
                        insert_pointer_origin(&mut origins, origin, self.limits)?;
                    }
                }
                Ok(Some(origins))
            }
            K::PointerField {
                pointer: base,
                declaration,
                index,
            } => {
                let Some(mut origins) =
                    self.contract_pointer_origins(base, bindings, arguments, state, depth + 1)?
                else {
                    return Ok(None);
                };
                for origin in &mut origins {
                    self.limits.step(1)?;
                    origin.project(&[(nir::program::FieldOwner::Nominal(*declaration), *index)]);
                }
                Ok(Some(origins))
            }
            K::PointerAnonymousField {
                pointer: base,
                index,
                ..
            } => {
                let Some(mut origins) =
                    self.contract_pointer_origins(base, bindings, arguments, state, depth + 1)?
                else {
                    return Ok(None);
                };
                for origin in &mut origins {
                    self.limits.step(1)?;
                    origin.project(&[(nir::program::FieldOwner::Anonymous, *index)]);
                }
                Ok(Some(origins))
            }
            _ => Ok(None),
        }
    }

    fn load_pointer_origins(
        &mut self,
        inputs: &[PointerOrigin],
        through: &[Vec<(nir::program::FieldOwner, usize)>],
        loaded_types: &[Term],
        state: &mut State,
    ) -> Result<Option<Vec<PointerOrigin>>, Reason> {
        for input in inputs {
            self.limits.step(input.path_len().saturating_add(1))?;
        }
        let mut current = inputs.to_vec();
        if loaded_types.len() != through.len() {
            return Ok(None);
        }
        for (fields, ty) in through.iter().zip(loaded_types) {
            self.limits.step(fields.len().saturating_add(1))?;
            let mut loaded = Vec::new();
            for mut origin in current {
                self.limits.step(
                    origin
                        .path_len()
                        .saturating_add(fields.len())
                        .saturating_add(1),
                )?;
                if !origin.current(state) {
                    return Ok(None);
                }
                origin.project(fields);
                // The summary supplies the actual loaded pointer type. An
                // external slot load obtains a fresh/reused observation identity,
                // never the address identity of the slot itself.
                let value = self.read_pointer_origin(origin, ty, state)?;
                let Some(targets) = self.pointer_value_origins(&value, state)? else {
                    return Ok(None);
                };
                for target in targets {
                    insert_pointer_origin(&mut loaded, target, self.limits)?;
                }
            }
            if loaded.is_empty() {
                return Ok(None);
            }
            current = loaded;
        }
        Ok(Some(current))
    }

    // Conditional payloads are resolved only from complete local snapshots.
    // An external observation or an unknown tag must not select a convenient
    // payload layout. The caller excludes writes that could replace tags or
    // pointer storage before consulting these snapshots.
    fn conditional_pointer_origins(
        &mut self,
        target: &super::memory::ParameterPlace,
        inputs: &[PointerOrigin],
        state: &State,
    ) -> Result<Option<Vec<PointerOrigin>>, Reason> {
        if target
            .conditions
            .keys()
            .any(|stage| *stage > target.through.len())
        {
            return Ok(None);
        }
        for input in inputs {
            self.limits.step(input.path_len().saturating_add(1))?;
        }
        let mut current = inputs.to_vec();
        for stage in 0..=target.through.len() {
            let mut next = Vec::new();
            for mut origin in current {
                self.limits.step(origin.path_len().saturating_add(1))?;
                if !origin.current(state) {
                    return Ok(None);
                }
                if stage == target.through.len() && !target.conditions.contains_key(&stage) {
                    self.limits.step(target.fields.len())?;
                    origin.project(&target.fields);
                    insert_pointer_origin(&mut next, origin, self.limits)?;
                    continue;
                }
                let PointerOrigin::Local(base) = &origin else {
                    return Ok(None);
                };
                let Some(root) = state.aggregates.get(&place(base.root)) else {
                    return Ok(None);
                };
                let Some(value) = snapshot_fields(root, &base.fields, self.limits)? else {
                    return Ok(None);
                };
                let mut active = true;
                if let Some(guards) = target.conditions.get(&stage) {
                    for (fields, expected) in guards {
                        self.limits.step(1)?;
                        let Some(actual) = snapshot_indices(value, fields, self.limits)? else {
                            return Ok(None);
                        };
                        match actual.aggregate_kind {
                            Some(AggregateKind::Variant(_, tag)) if tag == *expected => {}
                            Some(AggregateKind::Variant(_, _)) => {
                                active = false;
                                break;
                            }
                            _ => return Ok(None),
                        }
                    }
                }
                if !active {
                    continue;
                }
                if stage == target.through.len() {
                    self.limits.step(target.fields.len())?;
                    origin.project(&target.fields);
                    insert_pointer_origin(&mut next, origin, self.limits)?;
                } else {
                    let Some(loaded) = snapshot_fields(value, &target.through[stage], self.limits)?
                    else {
                        return Ok(None);
                    };
                    let Some(origins) = self.pointer_value_origins(loaded, state)? else {
                        return Ok(None);
                    };
                    for origin in origins {
                        insert_pointer_origin(&mut next, origin, self.limits)?;
                    }
                }
            }
            current = next;
        }
        Ok(Some(current))
    }

    fn summary_pointer_origins(
        &mut self,
        accesses: &[super::memory::Access],
        may_run_cleanup: bool,
        preserves_pointer_storage: bool,
        targets: Option<&BTreeSet<super::memory::ParameterPlace>>,
        arguments: &BTreeMap<(usize, Vec<usize>), Vec<PointerOrigin>>,
        state: &mut State,
    ) -> Result<Option<Vec<PointerOrigin>>, Reason> {
        if may_run_cleanup {
            return Ok(None);
        }
        self.limits.step(accesses.len())?;
        let readonly = accesses.iter().all(|access| !access.write);
        let Some(targets) = targets else {
            return Ok(None);
        };
        let mut result = Vec::new();
        for target in targets {
            if !target.conditions.is_empty() && !readonly && !preserves_pointer_storage {
                return Ok(None);
            }
            // Direct input addresses survive value writes. Stored-pointer
            // loads still require a readonly body: entry and exit contents
            // cannot be substituted for an unknown intermediate load.
            if !readonly && !preserves_pointer_storage && !target.through.is_empty() {
                return Ok(None);
            }

            if target.is_external_raw() {
                return Ok(None);
            }
            self.limits
                .step(target.input_fields.len().saturating_add(1))?;
            let Some(inputs) = arguments.get(&(target.parameter, target.input_fields.clone()))
            else {
                return Ok(None);
            };
            if !target.conditions.is_empty() {
                let Some(origins) = self.conditional_pointer_origins(target, inputs, state)? else {
                    return Ok(None);
                };
                for origin in origins {
                    insert_pointer_origin(&mut result, origin, self.limits)?;
                }
                continue;
            }
            let mut types = Vec::new();
            for (index, fields) in target.through.iter().enumerate() {
                let mut loaded = None;
                for access in accesses {
                    let cost = access.target.through.iter().fold(
                        access
                            .target
                            .input_fields
                            .len()
                            .saturating_add(access.target.fields.len())
                            .saturating_add(1),
                        |cost, fields| cost.saturating_add(fields.len()).saturating_add(1),
                    );
                    self.limits.step(cost)?;
                    if access.read_value
                        && access.target.conditions.is_empty()
                        && access.target.parameter == target.parameter
                        && access.target.input_fields == target.input_fields
                        && access.target.through.as_slice() == &target.through[..index]
                        && access.target.fields == *fields
                        && matches!(access.ty, Term::Pointer(_))
                    {
                        super::memory::bound_type(&access.ty, &mut self.limits.arithmetic.steps)
                            .map_err(|_| {
                                Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into())
                            })?;
                        loaded = Some(access.ty.clone());
                        break;
                    }
                }
                let Some(ty) = loaded else {
                    return Ok(None);
                };
                types.push(ty);
            }
            let Some(origins) =
                self.load_pointer_origins(inputs, &target.through, &types, state)?
            else {
                return Ok(None);
            };
            for mut origin in origins {
                self.limits.step(
                    origin
                        .path_len()
                        .saturating_add(target.fields.len())
                        .saturating_add(1),
                )?;
                if !origin.current(state) {
                    return Ok(None);
                }
                origin.project(&target.fields);
                insert_pointer_origin(&mut result, origin, self.limits)?;
            }
        }
        Ok((!result.is_empty()).then_some(result))
    }

    fn indirect_scalar_write_plan(
        &mut self,
        callee: &Expr,
        inputs: &BTreeMap<(usize, Vec<usize>), Vec<PointerOrigin>>,
        state: &mut State,
    ) -> Result<Option<CallMemoryPlan>, Reason> {
        if !self.call_preserves_pointer_bindings(callee)? {
            return Ok(None);
        }
        let Some(summary) = self.call_summary(callee) else {
            return Ok(None);
        };
        if summary.may_run_cleanup {
            return Ok(None);
        }
        let mut writes = Vec::new();
        for access in &summary.accesses {
            self.limits.step(1)?;
            if !access.write {
                continue;
            }
            // Scalar-only writes cannot replace the pointer slots used by this
            // path. Resolve all destinations before invalidating caller facts.
            self.limits.step(
                access.target.through.iter().fold(
                    access
                        .target
                        .input_fields
                        .len()
                        .saturating_add(access.target.fields.len())
                        .saturating_add(1),
                    |cost, fields| cost.saturating_add(fields.len()).saturating_add(1),
                ),
            )?;
            let targets = BTreeSet::from([access.target.clone()]);
            let Some(origins) = self.summary_pointer_origins(
                &summary.accesses,
                summary.may_run_cleanup,
                true,
                Some(&targets),
                inputs,
                state,
            )?
            else {
                return Ok(None);
            };
            for origin in origins {
                let PointerOrigin::Local(target) = origin else {
                    return Ok(None);
                };
                super::memory::bound_type(&access.ty, &mut self.limits.arithmetic.steps).map_err(
                    |_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()),
                )?;
                writes.push((target, access.ty.clone()));
            }
        }
        Ok(Some(CallMemoryPlan {
            writes,
            returned: None,
        }))
    }

    fn read_pointer_origin(
        &mut self,
        origin: PointerOrigin,
        ty: &Term,
        state: &mut State,
    ) -> Result<Value, Reason> {
        match origin {
            PointerOrigin::Local(place) => self.read_pointer_place(state, &place),
            PointerOrigin::External(projection) => {
                self.observe_external_path(projection.path, ty, state)
            }
        }
    }

    fn read_pointer_place(
        &mut self,
        state: &mut State,
        target: &nir::program::Place,
    ) -> Result<Value, Reason> {
        let mut current = self.local_value(state, target.root)?;
        for (declaration, index) in &target.fields {
            let ty = current
                .nominal_type
                .clone()
                .ok_or(Reason::InvalidSignature)?;
            current = match declaration {
                nir::program::FieldOwner::Nominal(id) => {
                    self.read_record_field(current, &ty, *id, *index, state)?
                }
                nir::program::FieldOwner::Anonymous => {
                    self.read_anonymous_field(current, &ty, *index, state)?
                }
            };
        }
        Ok(current)
    }

    fn fresh_frame(&mut self) -> Result<u64, Unknown> {
        let frame = self.next_frame;
        self.next_frame = frame.checked_add(1).ok_or(Unknown::VersionExhausted)?;
        Ok(frame)
    }

    fn call_preserves_memory(
        &mut self,
        callee: &Expr,
        arguments: &[nir::program::CallArgument],
        bindings: &[LocalId],
    ) -> bool {
        if !self.readonly_call(callee) {
            return false;
        }
        self.defaults_preserve_memory(callee, arguments, bindings, false)
    }

    // Input observations also require the prepared parameter bindings to retain
    // their identities. A memory-readonly default may still rebind a parameter.
    fn defaults_preserve_memory(
        &mut self,
        callee: &Expr,
        arguments: &[nir::program::CallArgument],
        bindings: &[LocalId],
        stable_bindings: bool,
    ) -> bool {
        if !arguments.iter().any(|argument| argument.is_default) {
            return true;
        }
        let Some(package) = self.package else {
            return false;
        };
        let Term::Function { parameters, .. } = callee.ty.callable_signature() else {
            return false;
        };
        if super::memory::validate_argument_plan(arguments, bindings, parameters.len()).is_err() {
            return false;
        }
        let allowance = (self.limits.arithmetic.steps / 4).min(20_000);
        let mut fuel = allowance;
        let result = (|| {
            let mut prepared = Vec::new();
            for argument in arguments {
                fuel = fuel.checked_sub(1)?;
                if argument.is_default {
                    if stable_bindings {
                        let mut stable = true;
                        iir::visit::expression(&argument.value, &mut fuel, |expr, fuel| {
                            match &expr.kind {
                                K::Assign { place, .. }
                                | K::BitAssign { place, .. }
                                | K::BitUpdate { place, .. } => {
                                    *fuel = fuel
                                        .checked_sub(bindings.len())
                                        .ok_or("default frame budget exhausted")?;
                                    if bindings.contains(&place.root) {
                                        stable = false;
                                    }
                                }
                                K::AddressOf(_) => stable = false,
                                _ => {}
                            }
                            Ok(())
                        })
                        .ok()?;
                        if !stable {
                            return None;
                        }
                    }
                    let summary = super::memory::infer_argument(
                        package,
                        &argument.value,
                        &prepared,
                        &mut fuel,
                    )
                    .ok()?;
                    if summary.may_run_cleanup || summary.accesses.iter().any(|access| access.write)
                    {
                        return None;
                    }
                }
                super::memory::bound_type(&argument.value.ty, &mut fuel).ok()?;
                prepared.push((
                    *bindings.get(argument.parameter)?,
                    argument.value.ty.clone(),
                    argument.parameter,
                ));
            }
            Some(())
        })();
        self.limits.arithmetic.steps -= allowance - fuel;
        result.is_some()
    }

    /// Only completed fixed-point summaries enter the local cache.
    fn call_summary(&mut self, callee: &Expr) -> Option<std::sync::Arc<super::memory::Summary>> {
        let package = self.package?;
        let (declaration, arguments) = match &callee.kind {
            K::Function(declaration) => (*declaration, &[][..]),
            K::FunctionInstance {
                declaration,
                arguments,
            } => (*declaration, arguments.as_slice()),
            _ => return None,
        };
        if !self.declarations.domains_prepared() && self.limits.arithmetic.steps >= 1_000 {
            let domain_allowance = (self.limits.arithmetic.steps / 2).min(100_000);
            let mut domain_fuel = domain_allowance;
            let warmed = self.declarations.domains(&mut domain_fuel).is_ok();
            self.limits.arithmetic.steps -= domain_allowance - domain_fuel;
            if !warmed {
                return None;
            }
        }
        let allowance = (self.limits.arithmetic.steps / 4).min(20_000);
        let mut fuel = allowance;
        let result = (|| {
            super::memory::bound_type(&callee.ty, &mut fuel).ok()?;
            for argument in arguments {
                super::memory::bound_type(argument, &mut fuel).ok()?;
            }
            let key = iir::InstanceKey {
                declaration,
                arguments: arguments.to_vec().into(),
            };
            let summary = if let Some(cached) = self
                .memory_summaries
                .as_ref()
                .get(super::memory::TextProvenance::Unchecked, &key)
            {
                cached.clone()
            } else {
                let infer_allowance = fuel;
                if self
                    .failed_memory_summaries
                    .get(&key)
                    .is_some_and(|&failed_at| infer_allowance <= failed_at)
                {
                    return None;
                }
                // A failed attempt is not a property of the instance: resource
                // exhaustion must not become permanent negative evidence.
                // However, retrying the same instance within this walker when
                // no larger inference allowance is available would only burn
                // budget repeatedly for the same outcome.
                let summary = match super::memory::infer_in_package_with_full_context(
                    package,
                    declaration,
                    arguments,
                    super::memory::TextProvenance::Unchecked,
                    self.declaration_source,
                    Some(self.method_callees.as_mut()),
                    Some(self.declarations.as_ref()),
                    self.memory_summaries.as_mut(),
                    None,
                    &mut fuel,
                ) {
                    Ok(inferred) => {
                        self.failed_memory_summaries.remove(&key);
                        if let Some(cached) = self
                            .memory_summaries
                            .as_ref()
                            .get(super::memory::TextProvenance::Unchecked, &key)
                        {
                            cached.clone()
                        } else {
                            let summary = std::sync::Arc::new(inferred);
                            self.memory_summaries.as_mut().insert(
                                super::memory::TextProvenance::Unchecked,
                                key,
                                summary.clone(),
                            );
                            summary
                        }
                    }
                    Err(_) => {
                        self.failed_memory_summaries
                            .entry(key)
                            .and_modify(|prev| *prev = (*prev).max(infer_allowance))
                            .or_insert(infer_allowance);
                        return None;
                    }
                };
                summary
            };
            if summary.may_run_cleanup || summary.signature != *callee.ty.callable_signature() {
                return None;
            }
            Some(summary)
        })();
        self.limits.arithmetic.steps -= allowance - fuel;
        result
    }

    fn readonly_call(&mut self, callee: &Expr) -> bool {
        let Some(summary) = self.call_summary(callee) else {
            return false;
        };
        self.limits.step(summary.accesses.len()).is_ok()
            && summary.accesses.iter().all(|access| !access.write)
    }

    /// Map the complete write set before changing caller state. Any opaque
    /// destination rejects selective invalidation for the entire call.
    fn call_memory_plan(
        &mut self,
        callee: &Expr,
        arguments: &[nir::program::CallArgument],
        env_arguments: &[Expr],
        bindings: &[LocalId],
        evaluated: Option<&BTreeMap<usize, Option<Vec<nir::program::Place>>>>,
        input_fields: Option<&InputPointerPlaces>,
        invariant_loads: InvariantLoads<'_>,
        result_field: Option<&[usize]>,
    ) -> Option<CallMemoryPlan> {
        type Targets = BTreeMap<usize, Option<Vec<nir::program::Place>>>;
        fn rebase(
            target: &super::memory::ParameterPlace,
            targets: &Targets,
            input_fields: Option<&InputPointerPlaces>,
            invariant_loads: InvariantLoads<'_>,
            fuel: &mut usize,
        ) -> Option<Vec<nir::program::Place>> {
            let bases = if target.input_fields.is_empty() {
                targets.get(&target.parameter)?.as_ref()?
            } else {
                *fuel = fuel.checked_sub(target.input_fields.len().saturating_add(1))?;
                input_fields?.get(&(target.parameter, target.input_fields.clone()))?
            };
            if !target.conditions.is_empty() {
                let (state, changed) = invariant_loads?;
                return invariant_conditional_targets(target, bases, state, changed, fuel);
            }
            let mut current = Vec::new();
            for base in bases {
                *fuel = fuel.checked_sub(base.fields.len().saturating_add(1))?;
                current.push(base.clone());
            }
            for fields in &target.through {
                let (state, changed) = invariant_loads?;
                let mut loaded = Vec::new();
                for mut slot in current {
                    *fuel = fuel.checked_sub(fields.len().saturating_add(1))?;
                    slot.fields.extend_from_slice(fields);
                    for target in invariant_slot_targets(&slot, state, changed, fuel)? {
                        insert_pointer_target(&mut loaded, target, fuel).ok()?;
                    }
                }
                if loaded.is_empty() {
                    return None;
                }
                current = loaded;
            }
            let mut resolved = Vec::new();
            for base in &current {
                *fuel = fuel.checked_sub(
                    base.fields
                        .len()
                        .saturating_add(target.fields.len())
                        .saturating_add(1),
                )?;
                let mut place = base.clone();
                place.fields.extend_from_slice(&target.fields);
                resolved.push(place);
            }
            Some(resolved)
        }
        fn collect(
            accesses: &[super::memory::Access],
            targets: &Targets,
            input_fields: Option<&InputPointerPlaces>,
            invariant_loads: InvariantLoads<'_>,
            fuel: &mut usize,
            writes: &mut Vec<(nir::program::Place, Term)>,
        ) -> Option<()> {
            for access in accesses {
                *fuel = fuel.checked_sub(1)?;
                if access.write {
                    for target in
                        rebase(&access.target, targets, input_fields, invariant_loads, fuel)?
                    {
                        super::memory::bound_type(&access.ty, fuel).ok()?;
                        writes.push((target, access.ty.clone()));
                    }
                }
            }
            Some(())
        }
        let summary = self.call_summary(callee)?;
        // Loading a slot across a call requires proof that the callee cannot
        // replace pointer storage. Defaults below must be readonly as well.
        let invariant_loads = if invariant_loads.is_some()
            && matches!(self.call_preserves_pointer_bindings(callee), Ok(true))
        {
            invariant_loads
        } else {
            None
        };
        let package = self.package?;
        let Term::Function { parameters, .. } = callee.ty.callable_signature() else {
            return None;
        };
        super::memory::validate_argument_plan(arguments, bindings, parameters.len()).ok()?;
        let allowance = (self.limits.arithmetic.steps / 4).min(20_000);
        let mut fuel = allowance;
        let result = (|| {
            let mut owned_inputs = BTreeMap::new();
            if let Some(inputs) = input_fields {
                for ((parameter, fields), places) in inputs {
                    fuel = fuel.checked_sub(fields.len().saturating_add(1))?;
                    for place in places {
                        fuel = fuel.checked_sub(place.fields.len().saturating_add(1))?;
                    }
                    owned_inputs.insert((*parameter, fields.clone()), places.clone());
                }
            }
            let mut writes = Vec::new();
            let mut targets = Targets::new();
            let mut prepared = Vec::new();
            for argument in arguments {
                fuel = fuel.checked_sub(1)?;
                let actual = if argument.is_default {
                    // ArgumentSummary describes reads/writes and the result,
                    // not rebinding of the prepared frame for later defaults.
                    let mut stable_frame = true;
                    iir::visit::expression(&argument.value, &mut fuel, |expression, fuel| {
                        match &expression.kind {
                            K::Assign { place, .. }
                            | K::BitAssign { place, .. }
                            | K::BitUpdate { place, .. } => {
                                *fuel = fuel
                                    .checked_sub(prepared.len())
                                    .ok_or("default frame budget exhausted")?;
                                if prepared
                                    .iter()
                                    .any(|(binding, _, _)| *binding == place.root)
                                {
                                    stable_frame = false;
                                }
                            }
                            K::AddressOf(_) => stable_frame = false,
                            _ => {}
                        }
                        Ok(())
                    })
                    .ok()?;
                    if !stable_frame {
                        return None;
                    }
                    let default = super::memory::infer_argument(
                        package,
                        &argument.value,
                        &prepared,
                        &mut fuel,
                    )
                    .ok()?;
                    if default.may_run_cleanup
                        || (invariant_loads.is_some() && default.accesses.iter().any(|a| a.write))
                    {
                        return None;
                    }
                    collect(
                        &default.accesses,
                        &targets,
                        Some(&owned_inputs),
                        invariant_loads,
                        &mut fuel,
                        &mut writes,
                    )?;
                    // Each prepared aggregate contributes its own pointer
                    // fields to later defaults and the callee write footprint.
                    // Resolve all sources against the earlier prepared inputs.
                    let mut fields = Vec::new();
                    for (path, relative) in &default.pointer_fields {
                        fuel = fuel.checked_sub(path.len().saturating_add(1))?;
                        let resolved = (|| {
                            let mut places = Vec::new();
                            for target in relative.as_ref()? {
                                for place in rebase(
                                    target,
                                    &targets,
                                    Some(&owned_inputs),
                                    invariant_loads,
                                    &mut fuel,
                                )? {
                                    insert_pointer_target(&mut places, place, &mut fuel).ok()?;
                                }
                            }
                            (!places.is_empty()).then_some(places)
                        })();
                        fields.push((path.clone(), resolved));
                    }
                    for (path, places) in fields {
                        let key = (argument.parameter, path);
                        owned_inputs.remove(&key);
                        if let Some(places) = places {
                            owned_inputs.insert(key, places);
                        }
                    }
                    match default.result_targets {
                        Some(relative) => {
                            let mut actual = Vec::new();
                            for target in relative {
                                actual.extend(rebase(
                                    &target,
                                    &targets,
                                    Some(&owned_inputs),
                                    invariant_loads,
                                    &mut fuel,
                                )?);
                            }
                            Some(actual)
                        }
                        None => None,
                    }
                } else if let Some(evaluated) = evaluated {
                    let target = evaluated.get(&argument.parameter)?;
                    if let Some(targets) = target {
                        for target in targets {
                            fuel = fuel.checked_sub(target.fields.len().saturating_add(1))?;
                        }
                        Some(targets.clone())
                    } else {
                        None
                    }
                } else {
                    direct_pointer_place(&argument.value, &mut fuel)
                        .ok()?
                        .map(|target| vec![target])
                };
                targets.insert(argument.parameter, actual);
                if let Some(binding) = bindings.get(argument.parameter) {
                    super::memory::bound_type(&argument.value.ty, &mut fuel).ok()?;
                    prepared.push((*binding, argument.value.ty.clone(), argument.parameter));
                }
            }
            for (offset, env_arg) in env_arguments.iter().enumerate() {
                fuel = fuel.checked_sub(1)?;
                let slot = parameters.len() + offset;
                let actual = if let Some(evaluated) = evaluated {
                    let target = evaluated.get(&slot)?;
                    if let Some(targets) = target {
                        for target in targets {
                            fuel = fuel.checked_sub(target.fields.len().saturating_add(1))?;
                        }
                        Some(targets.clone())
                    } else {
                        None
                    }
                } else {
                    direct_pointer_place(env_arg, &mut fuel)
                        .ok()?
                        .map(|target| vec![target])
                };
                targets.insert(slot, actual);
            }
            collect(
                &summary.accesses,
                &targets,
                Some(&owned_inputs),
                invariant_loads,
                &mut fuel,
                &mut writes,
            )?;
            let returned = (|| {
                let mut result = Vec::new();
                let relative_targets = match result_field {
                    Some(path) => summary.pointer_fields.get(path)?.as_ref()?,
                    None => summary.result_targets.as_ref()?,
                };
                for relative in relative_targets {
                    for target in rebase(
                        relative,
                        &targets,
                        Some(&owned_inputs),
                        invariant_loads,
                        &mut fuel,
                    )? {
                        insert_pointer_target(&mut result, target, &mut fuel).ok()?;
                    }
                }
                if result.is_empty() {
                    None
                } else {
                    Some(result)
                }
            })();
            Some(CallMemoryPlan { writes, returned })
        })();
        self.limits.arithmetic.steps -= allowance - fuel;
        result.or_else(|| {
            // A writing default may still have a complete direct footprint;
            // preserve that path without importing any stored-pointer loads.
            invariant_loads?;
            self.call_memory_plan(
                callee,
                arguments,
                env_arguments,
                bindings,
                evaluated,
                input_fields,
                None,
                result_field,
            )
        })
    }

    fn invariant_scalar_write_plan(
        &mut self,
        callee: &Expr,
        arguments: &[nir::program::CallArgument],
        state: &State,
        changed: &BTreeSet<(LocalId, Vec<(nir::program::FieldOwner, usize)>)>,
    ) -> Result<Option<CallMemoryPlan>, Unknown> {
        self.limits.step(arguments.len())?;
        if arguments.iter().any(|argument| argument.is_default)
            || !matches!(self.call_preserves_pointer_bindings(callee), Ok(true))
        {
            return Ok(None);
        }
        let Some(summary) = self.call_summary(callee) else {
            return Ok(None);
        };
        if summary.may_run_cleanup {
            return Ok(None);
        }
        let mut writes = Vec::new();
        for access in &summary.accesses {
            self.limits.step(1)?;
            if !access.write {
                continue;
            }
            let target = &access.target;
            self.limits.step(
                arguments
                    .len()
                    .saturating_add(target.input_fields.len())
                    .saturating_add(1),
            )?;
            let Some(argument) = arguments
                .iter()
                .find(|argument| argument.parameter == target.parameter)
            else {
                return Ok(None);
            };
            let Some(mut current) = self.invariant_input_pointer_targets(
                &argument.value,
                &target.input_fields,
                state,
                changed,
                0,
            )?
            else {
                return Ok(None);
            };
            if !target.conditions.is_empty() {
                let Some(resolved) = invariant_conditional_targets(
                    target,
                    &current,
                    state,
                    changed,
                    &mut self.limits.arithmetic.steps,
                ) else {
                    return Ok(None);
                };
                for place in resolved {
                    super::memory::bound_type(&access.ty, &mut self.limits.arithmetic.steps)
                        .map_err(|_| Unknown::from(comptime_runtime::Error::BudgetExhausted))?;
                    writes.push((place, access.ty.clone()));
                }
                continue;
            }
            for fields in &target.through {
                for place in &mut current {
                    self.limits.step(fields.len().saturating_add(1))?;
                    place.fields.extend_from_slice(fields);
                }
                let Some(loaded) = self.invariant_load_pointer_targets(current, state, changed)?
                else {
                    return Ok(None);
                };
                current = loaded;
            }
            if current.is_empty() {
                return Ok(None);
            }
            for mut place in current {
                self.limits.step(target.fields.len().saturating_add(1))?;
                place.fields.extend_from_slice(&target.fields);
                super::memory::bound_type(&access.ty, &mut self.limits.arithmetic.steps)
                    .map_err(|_| Unknown::from(comptime_runtime::Error::BudgetExhausted))?;
                writes.push((place, access.ty.clone()));
            }
        }
        Ok(Some(CallMemoryPlan {
            writes,
            returned: None,
        }))
    }

    fn invariant_input_pointer_targets(
        &mut self,
        expr: &Expr,
        input: &[usize],
        state: &State,
        changed: &BTreeSet<(LocalId, Vec<(nir::program::FieldOwner, usize)>)>,
        depth: usize,
    ) -> Result<Option<Vec<nir::program::Place>>, Unknown> {
        self.limits.step(1)?;
        if depth >= 128 {
            return Ok(None);
        }
        let Some((index, rest)) = input.split_first() else {
            return self.invariant_pointer_targets(expr, state, changed, depth + 1);
        };
        match &expr.kind {
            K::Tuple(fields)
            | K::Array(fields)
            | K::AnonymousRecord { fields }
            | K::Record { fields, .. } => match fields.get(*index) {
                Some(field) => {
                    self.invariant_input_pointer_targets(field, rest, state, changed, depth + 1)
                }
                None => Ok(None),
            },
            K::Block {
                result: Some(result),
                ..
            } => self.invariant_input_pointer_targets(result, input, state, changed, depth + 1),
            K::If {
                then_branch,
                else_branch: Some(other),
                ..
            } => {
                let mut targets = Vec::new();
                for branch in [then_branch.as_ref(), other.as_ref()] {
                    let Some(origins) = self.invariant_input_pointer_targets(
                        branch,
                        input,
                        state,
                        changed,
                        depth + 1,
                    )?
                    else {
                        return Ok(None);
                    };
                    for target in origins {
                        insert_pointer_target(
                            &mut targets,
                            target,
                            &mut self.limits.arithmetic.steps,
                        )?;
                    }
                }
                Ok(Some(targets))
            }
            K::Match { arms, .. } => {
                let mut targets = Vec::new();
                for arm in arms {
                    let Some(origins) = self.invariant_input_pointer_targets(
                        &arm.body,
                        input,
                        state,
                        changed,
                        depth + 1,
                    )?
                    else {
                        return Ok(None);
                    };
                    for target in origins {
                        insert_pointer_target(
                            &mut targets,
                            target,
                            &mut self.limits.arithmetic.steps,
                        )?;
                    }
                }
                Ok(if targets.is_empty() {
                    None
                } else {
                    Some(targets)
                })
            }
            K::Call {
                callee,
                arguments,
                parameter_bindings,
                env_arguments,
            } => {
                if !env_arguments.is_empty()
                    || !matches!(self.call_preserves_pointer_bindings(callee), Ok(true))
                {
                    return Ok(None);
                }
                let mut origins = BTreeMap::new();
                for argument in arguments.iter().filter(|argument| !argument.is_default) {
                    let targets =
                        self.invariant_pointer_targets(&argument.value, state, changed, depth + 1)?;
                    origins.insert(argument.parameter, targets);
                }
                let inputs = self.invariant_input_places(
                    callee,
                    arguments,
                    parameter_bindings,
                    state,
                    changed,
                    depth + 1,
                )?;
                // Use the same preparation and rebase rules as scalar pointer
                // results, but select the requested owned result field. Defaults
                // are callee-frame expressions, not caller-local bindings.
                Ok(self
                    .call_memory_plan(
                        callee,
                        arguments,
                        env_arguments,
                        parameter_bindings,
                        Some(&origins),
                        Some(&inputs),
                        Some((state, changed)),
                        Some(input),
                    )
                    .and_then(|plan| plan.returned))
            }
            K::Local(_) | K::Field { .. } | K::AnonymousField { .. } => {
                let Some(mut source) =
                    syntactic_place(expr, &mut self.limits.arithmetic.steps, false)
                        .map_err(|_| Unknown::from(comptime_runtime::Error::BudgetExhausted))?
                else {
                    if let K::Field { value, index, .. } | K::AnonymousField { value, index, .. } =
                        &expr.kind
                    {
                        self.limits.step(input.len().saturating_add(1))?;
                        let mut path = vec![*index];
                        path.extend_from_slice(input);
                        return self.invariant_input_pointer_targets(
                            value,
                            &path,
                            state,
                            changed,
                            depth + 1,
                        );
                    }
                    return Ok(None);
                };
                let Some(mut value) = state.aggregates.get(&place(source.root)) else {
                    return Ok(None);
                };
                for (owner, index) in &source.fields {
                    self.limits.step(1)?;
                    if !storage_owner_matches(value, *owner) {
                        return Ok(None);
                    }
                    let Some(field) = value.fields.as_ref().and_then(|fields| fields.get(*index))
                    else {
                        return Ok(None);
                    };
                    value = field;
                }
                let mut tuple_projection = false;
                for index in input {
                    self.limits.step(1)?;
                    let owner = match value.aggregate_kind {
                        Some(AggregateKind::Record(declaration)) => {
                            Some(nir::program::FieldOwner::Nominal(declaration))
                        }
                        Some(AggregateKind::AnonymousRecord) => {
                            Some(nir::program::FieldOwner::Anonymous)
                        }
                        Some(AggregateKind::Tuple) => {
                            // Program places have no tuple-element owner. Keep
                            // the enclosing storage prefix for invalidation;
                            // do not invent a record identity for Tuple.
                            tuple_projection = true;
                            None
                        }
                        _ => return Ok(None),
                    };
                    let Some(field) = value.fields.as_ref().and_then(|fields| fields.get(*index))
                    else {
                        return Ok(None);
                    };
                    if !tuple_projection {
                        if let Some(owner) = owner {
                            source.fields.push((owner, *index));
                        }
                    }
                    value = field;
                }
                for (root, fields) in changed {
                    self.limits.step(
                        fields
                            .len()
                            .saturating_add(source.fields.len())
                            .saturating_add(1),
                    )?;
                    if *root == source.root
                        && (fields.starts_with(&source.fields) || source.fields.starts_with(fields))
                    {
                        return Ok(None);
                    }
                }
                Ok(value
                    .copy_pointer_target(self.limits)?
                    .filter(|(frame, _)| *frame == state.frame)
                    .map(|(_, targets)| targets))
            }
            _ => Ok(None),
        }
    }

    fn invariant_input_places(
        &mut self,
        callee: &Expr,
        arguments: &[nir::program::CallArgument],
        bindings: &[LocalId],
        state: &State,
        changed: &BTreeSet<(LocalId, Vec<(nir::program::FieldOwner, usize)>)>,
        depth: usize,
    ) -> Result<InputPointerPlaces, Unknown> {
        let mut inputs = InputPointerPlaces::new();
        let Some(summary) = self.call_summary(callee) else {
            return Ok(inputs);
        };
        // Defaults can consume an owned pointer field that the callee never
        // mentions: its body sees only the prepared default result. Collect
        // dependencies from both summaries before resolving explicit inputs.
        let mut needed = BTreeSet::new();
        let mut collect = |target: &super::memory::ParameterPlace, fuel: &mut usize| {
            *fuel = fuel
                .checked_sub(target.input_fields.len().saturating_add(1))
                .ok_or_else(|| Unknown::from(comptime_runtime::Error::BudgetExhausted))?;
            if !target.input_fields.is_empty() {
                needed.insert((target.parameter, target.input_fields.clone()));
            }
            Ok::<_, Unknown>(())
        };
        for target in summary
            .accesses
            .iter()
            .map(|access| &access.target)
            .chain(summary.result_targets.iter().flatten())
            .chain(summary.pointer_fields.values().flatten().flatten())
        {
            collect(target, &mut self.limits.arithmetic.steps)?;
        }
        if arguments.iter().any(|argument| argument.is_default) {
            let mut prepared = Vec::new();
            for argument in arguments {
                self.limits.step(1)?;
                if argument.is_default
                    && let Some(package) = self.package
                {
                    let allowance = (self.limits.arithmetic.steps / 4).min(20_000);
                    let mut fuel = allowance;
                    let default = super::memory::infer_argument(
                        package,
                        &argument.value,
                        &prepared,
                        &mut fuel,
                    );
                    self.limits.arithmetic.steps -= allowance - fuel;
                    if let Ok(default) = default {
                        for target in default
                            .accesses
                            .iter()
                            .map(|access| &access.target)
                            .chain(default.result_targets.iter().flatten())
                            .chain(default.pointer_fields.values().flatten().flatten())
                        {
                            collect(target, &mut self.limits.arithmetic.steps)?;
                        }
                    }
                }
                let Some(binding) = bindings.get(argument.parameter) else {
                    return Ok(inputs);
                };
                super::memory::bound_type(&argument.value.ty, &mut self.limits.arithmetic.steps)
                    .map_err(|_| Unknown::from(comptime_runtime::Error::BudgetExhausted))?;
                prepared.push((*binding, argument.value.ty.clone(), argument.parameter));
            }
        }
        for (parameter, fields) in needed {
            self.limits.step(arguments.len().saturating_add(1))?;
            let Some(argument) = arguments
                .iter()
                .find(|argument| argument.parameter == parameter && !argument.is_default)
            else {
                continue;
            };
            if let Some(places) = self.invariant_input_pointer_targets(
                &argument.value,
                &fields,
                state,
                changed,
                depth + 1,
            )? {
                inputs.insert((parameter, fields), places);
            }
        }
        Ok(inputs)
    }

    fn invariant_place_pointer_targets(
        &mut self,
        source: &nir::program::Place,
        state: &State,
        changed: &BTreeSet<(LocalId, Vec<(nir::program::FieldOwner, usize)>)>,
    ) -> Result<Option<Vec<nir::program::Place>>, Unknown> {
        Ok(invariant_slot_targets(
            source,
            state,
            changed,
            &mut self.limits.arithmetic.steps,
        ))
    }

    fn invariant_load_pointer_targets(
        &mut self,
        slots: Vec<nir::program::Place>,
        state: &State,
        changed: &BTreeSet<(LocalId, Vec<(nir::program::FieldOwner, usize)>)>,
    ) -> Result<Option<Vec<nir::program::Place>>, Unknown> {
        let mut loaded = Vec::new();
        for slot in slots {
            self.limits.step(slot.fields.len().saturating_add(1))?;
            let Some(targets) = self.invariant_place_pointer_targets(&slot, state, changed)? else {
                return Ok(None);
            };
            for target in targets {
                insert_pointer_target(&mut loaded, target, &mut self.limits.arithmetic.steps)?;
            }
        }
        Ok((!loaded.is_empty()).then_some(loaded))
    }

    fn invariant_pointer_targets(
        &mut self,
        expr: &Expr,
        state: &State,
        changed: &BTreeSet<(LocalId, Vec<(nir::program::FieldOwner, usize)>)>,
        depth: usize,
    ) -> Result<Option<Vec<nir::program::Place>>, Unknown> {
        self.limits.step(1)?;
        if depth >= 128 {
            return Ok(None);
        }
        match &expr.kind {
            K::AddressOf(_) => Ok(
                direct_pointer_place(expr, &mut self.limits.arithmetic.steps)
                    .map_err(|_| Unknown::from(comptime_runtime::Error::BudgetExhausted))?
                    .map(|target| vec![target]),
            ),
            K::PointerField {
                pointer,
                declaration,
                index,
            } => {
                let Some(targets) =
                    self.invariant_pointer_targets(pointer, state, changed, depth + 1)?
                else {
                    return Ok(None);
                };
                let mut projected = Vec::new();
                for mut target in targets {
                    self.limits.step(1)?;
                    target
                        .fields
                        .push((nir::program::FieldOwner::Nominal(*declaration), *index));
                    insert_pointer_target(
                        &mut projected,
                        target,
                        &mut self.limits.arithmetic.steps,
                    )?;
                }
                Ok(Some(projected))
            }
            K::PointerAnonymousField { pointer, index, .. } => {
                let Some(targets) =
                    self.invariant_pointer_targets(pointer, state, changed, depth + 1)?
                else {
                    return Ok(None);
                };
                let mut projected = Vec::new();
                for mut target in targets {
                    self.limits.step(1)?;
                    target
                        .fields
                        .push((nir::program::FieldOwner::Anonymous, *index));
                    insert_pointer_target(
                        &mut projected,
                        target,
                        &mut self.limits.arithmetic.steps,
                    )?;
                }
                Ok(Some(projected))
            }
            K::Local(_) | K::AnonymousField { .. } | K::Field { .. } => {
                let Some(source) = syntactic_place(expr, &mut self.limits.arithmetic.steps, false)
                    .map_err(|_| Unknown::from(comptime_runtime::Error::BudgetExhausted))?
                else {
                    if let K::Field { value, index, .. } | K::AnonymousField { value, index, .. } =
                        &expr.kind
                    {
                        return self.invariant_input_pointer_targets(
                            value,
                            &[*index],
                            state,
                            changed,
                            depth + 1,
                        );
                    }
                    return Ok(None);
                };
                self.invariant_place_pointer_targets(&source, state, changed)
            }
            K::ReadPointer(pointer) => {
                let Some(slots) =
                    self.invariant_pointer_targets(pointer, state, changed, depth + 1)?
                else {
                    return Ok(None);
                };
                self.invariant_load_pointer_targets(slots, state, changed)
            }
            K::Block {
                result: Some(result),
                ..
            } => {
                // The enclosing footprint traversal separately observes every
                // statement effect; this query only describes result origins.
                self.invariant_pointer_targets(result, state, changed, depth + 1)
            }
            K::If {
                then_branch,
                else_branch: Some(other),
                ..
            } => {
                let mut targets = Vec::new();
                for branch in [then_branch.as_ref(), other.as_ref()] {
                    let Some(origins) =
                        self.invariant_pointer_targets(branch, state, changed, depth + 1)?
                    else {
                        return Ok(None);
                    };
                    for target in origins {
                        insert_pointer_target(
                            &mut targets,
                            target,
                            &mut self.limits.arithmetic.steps,
                        )?;
                    }
                }
                Ok(Some(targets))
            }
            K::Match { arms, .. } => {
                let mut targets = Vec::new();
                for arm in arms {
                    let Some(origins) =
                        self.invariant_pointer_targets(&arm.body, state, changed, depth + 1)?
                    else {
                        return Ok(None);
                    };
                    for target in origins {
                        insert_pointer_target(
                            &mut targets,
                            target,
                            &mut self.limits.arithmetic.steps,
                        )?;
                    }
                }
                Ok(if targets.is_empty() {
                    None
                } else {
                    Some(targets)
                })
            }
            K::Call {
                callee,
                arguments,
                parameter_bindings,
                env_arguments,
            } => {
                if !env_arguments.is_empty() {
                    return Ok(None);
                }
                let mut origins = BTreeMap::new();
                for argument in arguments.iter().filter(|argument| !argument.is_default) {
                    let targets =
                        self.invariant_pointer_targets(&argument.value, state, changed, depth + 1)?;
                    origins.insert(argument.parameter, targets);
                }
                let inputs = self.invariant_input_places(
                    callee,
                    arguments,
                    parameter_bindings,
                    state,
                    changed,
                    depth + 1,
                )?;
                if let Some(returned) = self
                    .call_memory_plan(
                        callee,
                        arguments,
                        env_arguments,
                        parameter_bindings,
                        Some(&origins),
                        Some(&inputs),
                        Some((state, changed)),
                        None,
                    )
                    .and_then(|plan| plan.returned)
                {
                    return Ok(Some(returned));
                }
                let Some(summary) = self.call_summary(callee) else {
                    return Ok(None);
                };
                self.limits.step(summary.accesses.len())?;
                if summary.may_run_cleanup
                    || !matches!(self.call_preserves_pointer_bindings(callee), Ok(true))
                {
                    return Ok(None);
                }
                let Some(targets) = &summary.result_targets else {
                    return Ok(None);
                };
                let mut returned = Vec::new();
                for target in targets {
                    if !target.conditions.is_empty() {
                        return Ok(None);
                    }
                    self.limits
                        .step(target.input_fields.len().saturating_add(1))?;
                    let base = if target.input_fields.is_empty() {
                        origins
                            .get(&target.parameter)
                            .and_then(|value| value.as_ref())
                    } else {
                        inputs.get(&(target.parameter, target.input_fields.clone()))
                    };
                    let Some(base) = base else {
                        return Ok(None);
                    };
                    for place in base {
                        self.limits.step(place.fields.len().saturating_add(1))?;
                    }
                    let mut current = base.clone();
                    for fields in &target.through {
                        for place in &mut current {
                            self.limits.step(fields.len().saturating_add(1))?;
                            place.fields.extend_from_slice(fields);
                        }
                        let Some(loaded) =
                            self.invariant_load_pointer_targets(current, state, changed)?
                        else {
                            return Ok(None);
                        };
                        current = loaded;
                    }
                    for mut place in current {
                        self.limits.step(target.fields.len().saturating_add(1))?;
                        place.fields.extend_from_slice(&target.fields);
                        insert_pointer_target(
                            &mut returned,
                            place,
                            &mut self.limits.arithmetic.steps,
                        )?;
                    }
                }
                Ok((!returned.is_empty()).then_some(returned))
            }
            _ => Ok(None),
        }
    }

    fn forget_loop_writes(&mut self, body: &Expr, state: &mut State) -> Result<(), Reason> {
        let mut changed = BTreeSet::new();
        let mut invalidates_external_reads = false;
        // A later alias write can invalidate an origin used earlier in the
        // scan. Repeat the monotonically growing footprint until stable.
        loop {
            let previous = changed.len();
            let mut unknown_write = false;
            let mut fuel = self.limits.arithmetic.steps;
            let scanned = iir::visit::expression(body, &mut fuel, |expression, fuel| {
                self.limits.arithmetic.steps = *fuel;
                if unknown_write {
                    return Ok(());
                }
                let scanned = (|| -> Result<(), String> {
                    match &expression.kind {
                        K::EffectHandle { .. } | K::EffectRequest { .. } | K::EffectRun { .. } => {
                            unknown_write = true
                        }
                        K::Assign { place: target, .. }
                        | K::BitAssign { place: target, .. }
                        | K::BitUpdate { place: target, .. } => {
                            self.limits
                                .step(target.fields.len())
                                .map_err(|_| "loop path budget exhausted")?;
                            invalidates_external_reads |=
                                self.addressed_locals.contains(&target.root);
                            if state.domains.contains_key(&place(target.root)) {
                                changed.insert((target.root, target.fields.clone()));
                            }
                        }
                        K::Call {
                            callee,
                            arguments,
                            parameter_bindings,
                            env_arguments,
                        } => {
                            if self.call_summary(callee).is_none() {
                                invalidates_external_reads = true;
                                unknown_write = true;
                            } else if !self.call_preserves_memory(
                                callee,
                                arguments,
                                parameter_bindings,
                            ) {
                                invalidates_external_reads = true;
                                let mut origins = BTreeMap::new();
                                for argument in
                                    arguments.iter().filter(|argument| !argument.is_default)
                                {
                                    let targets = self
                                        .invariant_pointer_targets(
                                            &argument.value,
                                            state,
                                            &changed,
                                            0,
                                        )
                                        .map_err(|_| "loop origin budget exhausted")?;
                                    origins.insert(argument.parameter, targets);
                                }
                                let ordinary_count = match callee.ty.callable_signature() {
                                    Term::Function { parameters, .. } => parameters.len(),
                                    _ => parameter_bindings.len(),
                                };
                                for (offset, env_arg) in env_arguments.iter().enumerate() {
                                    let targets = self
                                        .invariant_pointer_targets(env_arg, state, &changed, 0)
                                        .map_err(|_| "loop origin budget exhausted")?;
                                    origins.insert(ordinary_count + offset, targets);
                                }
                                let inputs = self
                                    .invariant_input_places(
                                        callee,
                                        arguments,
                                        parameter_bindings,
                                        state,
                                        &changed,
                                        0,
                                    )
                                    .map_err(|_| "loop input origin budget exhausted")?;
                                let mut plan = self.call_memory_plan(
                                    callee,
                                    arguments,
                                    env_arguments,
                                    parameter_bindings,
                                    Some(&origins),
                                    Some(&inputs),
                                    Some((state, &changed)),
                                    None,
                                );
                                if plan.is_none() {
                                    plan = self
                                        .invariant_scalar_write_plan(
                                            callee, arguments, state, &changed,
                                        )
                                        .map_err(|_| "loop indirect write budget exhausted")?;
                                }
                                if let Some(plan) = plan {
                                    for (target, _) in plan.writes {
                                        if state.domains.contains_key(&place(target.root)) {
                                            changed.insert((target.root, target.fields));
                                        }
                                    }
                                } else {
                                    unknown_write = true;
                                }
                            }
                        }
                        K::WritePointer { pointer, .. } | K::BitWritePointer { pointer, .. } => {
                            invalidates_external_reads = true;
                            if let Some(targets) = self
                                .invariant_pointer_targets(pointer, state, &changed, 0)
                                .map_err(|_| "loop origin budget exhausted")?
                            {
                                for target in targets {
                                    if state.domains.contains_key(&place(target.root)) {
                                        changed.insert((target.root, target.fields));
                                    }
                                }
                            } else {
                                unknown_write = true;
                            }
                        }
                        _ => {}
                    }
                    Ok(())
                })();
                *fuel = self.limits.arithmetic.steps;
                scanned
            });
            self.limits.arithmetic.steps = fuel;
            scanned
                .map_err(|_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()))?;
            if unknown_write {
                state.havoc(self.limits)?;
                return Ok(());
            }
            if changed.len() == previous {
                break;
            }
        }
        if invalidates_external_reads {
            state.forget_reads(self.limits)?;
        } else {
            // Memory is unchanged, but a reassigned pointer name no longer
            // denotes its entry address, including at the loop header.
            self.limits
                .step(changed.len().saturating_add(state.reads.len()))?;
            let roots: BTreeSet<_> = changed.iter().map(|(binding, _)| place(*binding)).collect();
            state.reads.retain(|path, _| !roots.contains(&path.root));
        }
        for (binding, fields) in changed {
            let root = place(binding);
            if state.frozen.contains_key(&root) {
                continue;
            }
            if fields.is_empty() {
                state.invalidate_paths(Some(root), &[], self.limits)?;
                if let Some(value) = state.aggregates.get_mut(&root) {
                    if !value.forget_observations(self.limits)? {
                        state.aggregates.remove(&root);
                    }
                }
                match state.domains.get(&root).and_then(Option::as_ref) {
                    Some(domain) => {
                        state.facts.assign(root, domain.copy(self.limits)?)?;
                    }
                    None => {
                        state.facts.invalidate(root)?;
                    }
                }
            } else {
                let mut ty = state
                    .aggregates
                    .get(&root)
                    .and_then(|value| value.nominal_type.as_ref())
                    .ok_or(Reason::Unsupported)?
                    .as_ref()
                    .clone();
                for (declaration, index) in &fields {
                    ty = self
                        .place_fields(&ty, *declaration)?
                        .get(*index)
                        .cloned()
                        .ok_or(Reason::InvalidSignature)?;
                }
                let unknown = self.unknown_value(&ty)?;
                self.write_field(
                    state,
                    &nir::program::Place {
                        root: binding,
                        fields,
                    },
                    unknown,
                )?;
            }
        }
        Ok(())
    }

    // Tail alternatives are distinct completion paths. Check their guarantees
    // before joining facts, so branch-dependent contracts are not erased by a
    // lossy interval/relational join.
    fn tail(&mut self, expr: &Expr, state: &mut State, depth: usize) -> Result<(), Reason> {
        self.limits.step(1)?;
        if depth >= 128 {
            return Err(Reason::DepthLimit);
        }
        if !state.facts.is_reachable() {
            return Ok(());
        }
        match &expr.kind {
            K::UnsafeScope(body)
            | K::AssertReachability { value: body, .. }
            | K::EffectComputation { body, .. } => self.tail(body, state, depth + 1)?,
            K::Block { statements, result } | K::CallPreparation { statements, result } => {
                for statement in statements {
                    self.child(statement, state, depth + 1)?;
                }
                if let Some(result) = result {
                    self.tail(result, state, depth + 1)?;
                } else {
                    self.check_exit(Value::default(), None, state, depth + 1)?;
                }
            }
            K::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let condition = self.child(condition, state, depth + 1)?.condition;
                let mut yes = state.fork(self.limits)?;
                let mut no = state.fork(self.limits)?;
                if let Some(condition) = condition {
                    yes.facts.assume(&condition, true, self.limits)?;
                    no.facts.assume(&condition, false, self.limits)?;
                }
                self.tail(then_branch, &mut yes, depth + 1)?;
                if let Some(otherwise) = else_branch {
                    self.tail(otherwise, &mut no, depth + 1)?;
                } else {
                    self.check_exit(Value::default(), None, &mut no, depth + 1)?;
                }
                *state = yes.merge(no, self.limits)?;
            }
            K::Match { value, arms } => {
                self.match_expression(value, arms, &expr.ty, state, depth + 1, true)?;
            }
            _ => {
                let value = self.child(expr, state, depth + 1)?;
                self.check_exit(value, Some(expr), state, depth + 1)?;
            }
        }
        Ok(())
    }

    fn check_exit(
        &mut self,
        value: Value,
        expression: Option<&Expr>,
        state: &mut State,
        depth: usize,
    ) -> Result<(), Reason> {
        if !state.facts.is_reachable() {
            return Ok(());
        }
        let Some((conditions, binding, ty)) = self
            .exit_contract
            .as_ref()
            .map(|c| (c.conditions, c.binding, c.ty))
        else {
            return Ok(());
        };
        if conditions.is_empty() {
            return Ok(());
        }
        if let Some(binding) = binding {
            // A direct returned pointer path denotes the same storage in the
            // exit contract. Keep version checks so rebinding cannot reuse an
            // obsolete memory observation through the result name.
            let alias = if matches!(ty, Term::Pointer(_)) {
                let path = if let Some(expression) = expression {
                    self.aliased_read_path(expression, state)?
                } else {
                    None
                };
                let path = match path {
                    Some(path) => Some(path),
                    None => self.pointer_value_path(&value, state)?,
                };
                path.and_then(|path| state.facts.value(path.root).map(|version| (path, version)))
            } else {
                None
            };
            self.bind_related_value(state, binding, ty, value)?;
            state.read_aliases.remove(&place(binding));
            if let Some((path, source_version)) = alias {
                if let Some(alias_version) = state.facts.value(place(binding)) {
                    state
                        .read_aliases
                        .insert(place(binding), (path, source_version, alias_version));
                }
            }
        }
        self.check_conclusions(conditions, state, depth)
    }

    fn check_conclusions(
        &mut self,
        conditions: &[Expr],
        state: &mut State,
        depth: usize,
    ) -> Result<(), Reason> {
        if !state.facts.is_reachable() {
            return Ok(());
        }
        for predicate in conditions {
            self.failure_source = Some(predicate.source);
            let checked = self.child(predicate, state, depth)?;
            let condition = checked.condition.ok_or(Reason::MissingPostconditionProof)?;
            state
                .facts
                .check_condition(&condition, true, self.limits)
                .map_err(|error| match error {
                    Unknown::Arithmetic(comptime_runtime::Error::BudgetExhausted) => {
                        Reason::Unknown(error)
                    }
                    _ => Reason::MissingPostconditionProof,
                })?;
            state.facts.assume(&condition, true, self.limits)?;
            self.record(predicate, state, PointKind::Postcondition, None)?;
        }
        self.failure_source = None;
        Ok(())
    }

    fn enforce_machine_overflow(&self) -> bool {
        match (self.package, self.current_declaration) {
            (Some(package), Some(decl)) => matches!(
                package.safety_contracts.level(decl),
                nir::program::SafetyLevel::Verified | nir::program::SafetyLevel::Spec
            ),
            // Associated constant initializers (no enclosing function declaration)
            // and standalone `flow::analyze` unit calls enforce full arithmetic proofs.
            (Some(_), None) | (None, _) => true,
        }
    }

    fn check_machine(
        &mut self,
        expr: &Expr,
        state: &State,
        range: Option<&Interval>,
    ) -> Result<Option<Interval>, Reason> {
        if !state.facts.is_reachable() || self.assuming_postcondition {
            return Ok(None);
        }
        if let Some(primitive) = nir::program::machine_integer_type_in(expr, self.target()) {
            let (signed, width) = self
                .integer_layout(primitive)
                .ok_or(Reason::InvalidSignature)?;
            let target = Interval::machine(width as u16, signed, self.limits)?;
            let proven = range
                .map(|range| range.within(&target, self.limits))
                .transpose()?
                .unwrap_or(false);
            if !proven {
                if self.enforce_machine_overflow() {
                    return Err(Reason::MissingMachineProof);
                }
                return Ok(Some(match range {
                    Some(range) => {
                        let lower = if self.limits.compare(range.lower(), target.lower())?.is_gt() {
                            range.lower()
                        } else {
                            target.lower()
                        };
                        let upper = if self.limits.compare(range.upper(), target.upper())?.is_lt() {
                            range.upper()
                        } else {
                            target.upper()
                        };
                        if !self.limits.compare(lower, upper)?.is_gt() {
                            Interval::new(
                                self.limits.integer(lower)?,
                                self.limits.integer(upper)?,
                                self.limits,
                            )?
                        } else {
                            target
                        }
                    }
                    None => target,
                }));
            }
        }
        Ok(None)
    }

    fn eval(&mut self, expr: &Expr, state: &mut State, depth: usize) -> Result<Value, Error> {
        let result = self.child(expr, state, depth);
        result.map_err(|reason| Error {
            source: self.failure_source.unwrap_or(expr.source),
            reason,
        })
    }

    fn child(&mut self, expr: &Expr, state: &mut State, depth: usize) -> Result<Value, Reason> {
        let result = self.inner(expr, state, depth).and_then(|mut value| {
            if matches!(expr.ty, Term::Pointer(_)) && value.pointer_origins.is_none() {
                value.pointer_origins = self
                    .pointer_value_origins(&value, state)?
                    .map(|origins| (state.frame, origins));
            }
            Ok(value)
        });
        result.map_err(|reason| {
            self.failure_source.get_or_insert(expr.source);
            reason
        })
    }

    fn record(
        &mut self,
        expr: &Expr,
        state: &State,
        kind: PointKind,
        range: Option<&Interval>,
    ) -> Result<(), Unknown> {
        self.limits.step(1)?;
        if !self.collect_points {
            return Ok(());
        }
        self.points.push(Point {
            source: expr.source,
            kind,
            closure_context: self.closure_context.clone(),
            range: range.map(|b| b.copy(self.limits)).transpose()?,
            facts: state.facts.fork(self.limits)?,
            check_input: None,
            aggregate_snapshots: copy_aggregates(&state.aggregates, self.limits)?,
            field_paths: paths::copy_paths(&state.paths, self.limits)?,
        });
        Ok(())
    }

    #[inline(never)]
    fn inner(&mut self, expr: &Expr, state: &mut State, depth: usize) -> Result<Value, Reason> {
        self.limits.step(1)?;
        if depth >= 128 {
            return Err(Reason::DepthLimit);
        }
        if !state.facts.is_reachable() {
            return Ok(Value::default());
        }
        let depth = depth + 1;
        let mut result = match &expr.kind {
            K::Literal(_)
            | K::Local(_)
            | K::Unit
            | K::ComptimeValue(_)
            | K::StagedValue(_)
            | K::TypeValue(_)
            | K::Function(_)
            | K::FunctionInstance { .. }
            | K::TraitMethod { .. } => self.binding_expression(expr, state, depth),
            K::Block { .. } | K::CallPreparation { .. } | K::Let { .. } => {
                self.scope_expression(expr, state, depth)
            }
            K::IntegerBinary { .. } | K::IntegerNegate(_) => {
                self.integer_expression(expr, state, depth)
            }
            K::Not(_)
            | K::And(..)
            | K::Or(..)
            | K::TemplateEqual(..)
            | K::ScalarEqual(..)
            | K::ScalarLess(..)
            | K::ScalarLessEqual(..)
            | K::ScalarGreater(..)
            | K::ScalarGreaterEqual(..) => self.logical_expression(expr, state, depth),
            K::Snapshot(_)
            | K::EffectResume(_)
            | K::EffectHandle { .. }
            | K::EffectComputation { .. }
            | K::EffectRun { .. }
            | K::EffectRequest { .. }
            | K::LetPattern { .. }
            | K::Match { .. }
            | K::RequirePredicate(_)
            | K::EnsurePredicate(_)
            | K::CheckPredicate(_)
            | K::If { .. }
            | K::Return(_)
            | K::Loop { .. }
            | K::Break(_)
            | K::Continue(_)
            | K::Call { .. } => self.control_expression(expr, state, depth),
            _ => self.general_expression(expr, state, depth),
        }?;
        self.finish_expression(expr, &mut result, state)?;
        Ok(result)
    }

    #[inline(never)]
    fn finish_expression(
        &mut self,
        expr: &Expr,
        result: &mut Value,
        state: &mut State,
    ) -> Result<(), Reason> {
        let invalidates_external_reads = match &expr.kind {
            K::Assign { place, .. } | K::BitAssign { place, .. } | K::BitUpdate { place, .. } => {
                self.limits.step(1)?;
                self.addressed_locals.contains(&place.root)
            }
            K::BitWritePointer { .. }
            | K::EffectRequest { .. }
            | K::EffectRun { .. }
            | K::EffectHandle { .. } => true,
            _ => false,
        };
        if invalidates_external_reads {
            state.forget_reads(self.limits)?;
        }
        if expr.ty == Term::Primitive(nir::Primitive::Bool) && result.condition.is_none() {
            if let Some(Scalar::Local(value)) = result.scalar {
                result.condition = Some(Condition::Compare {
                    value,
                    relation: C::Equal,
                    constant: Integer::from_u128(1),
                });
            }
        }
        // Branch joins and operand effects can retire identities referenced by
        // an evaluated Boolean. Its value range survives, but the old relation
        // must not be assumed against the new memory state.
        if let Some(condition) = &result.condition {
            if !condition.is_current(&state.facts, self.limits, 0)? {
                result.condition = None;
            }
        }
        if let Some(condition) = &result.condition {
            let truth = match state.facts.known_condition(condition, self.limits)? {
                Some(truth) => Some(truth),
                None => match condition.truth_by_enclosure(&state.facts, self.limits, 0) {
                    Ok(truth) => truth,
                    Err(Unknown::StaleValue(_) | Unknown::MissingBound(_)) => None,
                    Err(reason) => return Err(reason.into()),
                },
            };
            if let Some(truth) = truth {
                result.range = Some(Interval::singleton(
                    &Integer::from_u128(u128::from(truth)),
                    self.limits,
                )?);
                result.condition = Some(Condition::Bool(truth));
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn call_expression(
        &mut self,
        expr: &Expr,
        callee: &Expr,
        arguments: &[nir::program::CallArgument],
        env_arguments: &[Expr],
        parameter_bindings: &[nir::program::LocalId],
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        let mut result;
        self.child(callee, state, depth)?;
        let method_summary = if let K::TraitMethod {
            method_arguments,
            interface,
            interface_arguments,
            member,
            subject,
        } = &callee.kind
        {
            let definition = self
                .package
                .and_then(|p| p.traits.iter().find(|t| t.declaration == *interface))
                .ok_or(Reason::InvalidSignature)?;
            let method = definition
                .methods
                .iter()
                .find(|m| m.declaration == *member)
                .ok_or(Reason::InvalidSignature)?;
            let parameters: Vec<_> = definition
                .parameters_with_self()
                .into_iter()
                .chain(method.type_parameters.iter().copied())
                .collect();
            let domains = self
                .declarations
                .parameter_domains(&parameters, &mut self.limits.arithmetic.steps)
                .map_err(declaration_failure)?;
            let arguments: Vec<_> = std::iter::once(subject.clone())
                .chain(interface_arguments.clone())
                .chain(method_arguments.clone())
                .collect();
            Some(
                method
                    .program_summary_declaration_inputs(
                        &parameters,
                        &domains,
                        &arguments,
                        &self.input_frames,
                        &mut self.limits.arithmetic.steps,
                    )
                    .map_err(|error| match error {
                        nir::type_computations::Error::Budget => {
                            Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into())
                        }
                        _ => Reason::InvalidSignature,
                    })?,
            )
        } else {
            None
        };
        let direct = match &callee.kind {
            K::Function(id) => Some((*id, &[][..])),
            K::FunctionInstance {
                declaration,
                arguments,
            } => Some((*declaration, arguments.as_slice())),
            _ => None,
        };
        let (program, target_arguments) = match (direct, self.package.is_some()) {
            (Some((id, arguments)), true) => {
                let lookup_error = |error: &str| {
                    if crate::declarations::is_budget_error(error) {
                        Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into())
                    } else {
                        Reason::InvalidSignature
                    }
                };
                let selected =
                    if let Some(declaration) = self.imports.and_then(|imports| imports.get(&id)) {
                        match self
                            .declarations
                            .runtime_instance_body_checked(
                                id,
                                arguments,
                                &mut self.limits.arithmetic.steps,
                            )
                            .map_err(lookup_error)?
                        {
                            Some(code) => (CallableProgram::function(code), &[][..]),
                            None if declaration.type_parameters.len() == arguments.len() => {
                                (CallableProgram::declaration(declaration), arguments)
                            }
                            None => return Err(Reason::InvalidSignature),
                        }
                    } else {
                        let (code, arguments) = self
                            .declarations
                            .runtime_body_checked(id, arguments, &mut self.limits.arithmetic.steps)
                            .map_err(lookup_error)?;
                        (CallableProgram::function(code), arguments)
                    };
                (Some(selected.0), selected.1)
            }
            _ => (
                method_summary.as_ref().map(CallableProgram::declaration),
                &[][..],
            ),
        };
        let target = program.as_ref().map(CallableProgram::parts);
        let mut preconditions = Vec::new();
        let mut postconditions = Vec::new();
        let result_binding = target.and_then(|f| f.result_binding);
        let snapshots = target.map(|f| f.entry_snapshots).unwrap_or_default();
        let is_self_recursive_decreases = direct
            .is_some_and(|(id, _)| Some(id) == self.current_declaration)
            && !self.current_decreases.is_empty();
        let needs_arguments = target
            .is_some_and(|f| !f.preconditions.is_empty() || !f.entry_snapshots.is_empty())
            || is_self_recursive_decreases;
        let mut recursive_call_args: Vec<(usize, Term, Option<Value>)> = Vec::new();
        if let Some(target) = target {
            if needs_arguments && parameter_bindings != target.parameters {
                return Err(Reason::InvalidSignature);
            }
            if !target.preconditions.is_empty() || !target.postconditions.is_empty() {
                if target.type_parameters.is_empty() && target_arguments.is_empty() {
                    let mut copy_conditions = |conditions: &[Expr]| {
                        conditions
                            .iter()
                            .map(|condition| {
                                let mut steps = self.limits.arithmetic.steps as u64;
                                let charged =
                                    nir::copy_budget::charge_expression(condition, &mut steps);
                                self.limits.arithmetic.steps = steps as usize;
                                charged.map_err(|error| {
                                    declaration_failure(nir::type_computations::Error::from(error))
                                })?;
                                Ok(condition.clone())
                            })
                            .collect::<Result<Vec<_>, Reason>>()
                    };
                    preconditions = copy_conditions(target.preconditions)?;
                    postconditions = copy_conditions(target.postconditions)?;
                } else {
                    let domains = self
                        .declarations
                        .parameter_domains(
                            target.type_parameters,
                            &mut self.limits.arithmetic.steps,
                        )
                        .map_err(declaration_failure)?;
                    // The completed declaration domain, not the argument's shape,
                    // permits a value binder to become Type. All inputs belong to
                    // this caller's explicit scope; failed scope checking is never
                    // a request to retry under a more permissive environment.
                    let substitution = nir::DeclarationSubstitution::bounded(
                        target.type_parameters,
                        &domains,
                        target_arguments,
                        &self.input_frames,
                        &mut self.limits.arithmetic.steps,
                    )
                    .map_err(declaration_failure)?;
                    let mut prepare = |conditions: &[Expr]| {
                        conditions
                            .iter()
                            .map(|condition| {
                                substitution
                                    .instantiate_expression_bounded(
                                        condition,
                                        &mut self.limits.arithmetic.steps,
                                    )
                                    .map_err(|error| declaration_failure(error.into()))
                            })
                            .collect::<Result<Vec<_>, Reason>>()
                    };
                    preconditions = prepare(target.preconditions)?;
                    postconditions = prepare(target.postconditions)?;
                }
            }
        }
        // Reserve immutable contract observations in the caller before making
        // the invocation frame. A constant first mentioned by a postcondition
        // still needs a caller identity for exporting result/bound relations.
        // This introduces only its unknown domain, not its initializer value.
        let mut associated_inputs = Vec::new();
        for predicate in preconditions.iter().chain(&postconditions) {
            iir::visit::expression(predicate, &mut self.limits.arithmetic.steps, |expr, _| {
                if matches!(expr.kind, K::AssociatedValue { .. }) {
                    associated_inputs.push(expr);
                }
                Ok(())
            })
            .map_err(|_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()))?;
        }
        for input in associated_inputs {
            self.child(input, state, depth)?;
        }
        let mut transfers = Vec::new();
        let mut pointer_postconditions = false;
        for predicate in &postconditions {
            iir::visit::expression(predicate, &mut self.limits.arithmetic.steps, |expr, _| {
                pointer_postconditions |= matches!(expr.kind, K::ReadPointer(_));
                Ok(())
            })
            .map_err(|_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()))?;
        }
        let mut stable_postcondition_parameters = pointer_postconditions;
        if stable_postcondition_parameters {
            if let Some((target, body)) = target.and_then(|parts| Some((parts, parts.body?))) {
                iir::visit::expression(body, &mut self.limits.arithmetic.steps, |expr, fuel| {
                    *fuel = fuel
                        .checked_sub(target.parameters.len())
                        .ok_or("parameter stability budget exhausted")?;
                    match &expr.kind {
                        K::Assign { place, .. }
                        | K::BitAssign { place, .. }
                        | K::BitUpdate { place, .. }
                            if target.parameters.contains(&place.root) =>
                        {
                            stable_postcondition_parameters = false
                        }
                        K::AddressOf(_) => stable_postcondition_parameters = false,
                        _ => {}
                    }
                    Ok(())
                })
                .map_err(|_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()))?;
            } else {
                // Public interface inputs belong to this invocation frame,
                // not the implementation's mutable locals. Pointee stability
                // still requires the independent memory summary below.
                stable_postcondition_parameters = method_summary.is_some();
            }
        }
        let readonly_postconditions = stable_postcondition_parameters
            && self.call_preserves_memory(callee, arguments, parameter_bindings);
        let mut reads = Vec::new();
        for predicate in preconditions
            .iter()
            .chain(postconditions.iter().filter(|_| readonly_postconditions))
        {
            iir::visit::expression(predicate, &mut self.limits.arithmetic.steps, |expr, _| {
                if let K::ReadPointer(pointer) = &expr.kind {
                    reads.push((pointer.as_ref(), &expr.ty));
                }
                Ok(())
            })
            .map_err(|_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()))?;
        }
        // Contract inputs are required even when the body has no usable
        // memory summary (for example, because it stores a new pointer).
        let mut contract_inputs = BTreeSet::new();
        let mut input_pointers: Vec<_> = reads.iter().map(|(pointer, _)| *pointer).collect();
        for argument in arguments.iter().filter(|argument| argument.is_default) {
            iir::visit::expression(
                &argument.value,
                &mut self.limits.arithmetic.steps,
                |expr, _| {
                    if matches!(expr.ty, Term::Pointer(_)) {
                        input_pointers.push(expr);
                    }
                    Ok(())
                },
            )
            .map_err(|_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()))?;
        }
        for pointer in input_pointers {
            let Some(path) = self.external_read_path(pointer)? else {
                continue;
            };
            self.limits.step(parameter_bindings.len())?;
            if let Some(parameter) = parameter_bindings
                .iter()
                .position(|binding| place(*binding) == path.root)
            {
                contract_inputs
                    .insert((parameter, owned_pointer_input_path(pointer, self.limits)?));
            }
        }
        let mut default_summaries = BTreeMap::new();
        self.limits.step(arguments.len())?;
        if let Some(package) = self
            .package
            .filter(|_| arguments.iter().any(|argument| argument.is_default))
        {
            let mut prepared = Vec::new();
            for argument in arguments {
                self.limits.step(1)?;
                if argument.is_default {
                    let allowance = (self.limits.arithmetic.steps / 4).min(20_000);
                    let mut fuel = allowance;
                    let summary = super::memory::infer_argument(
                        package,
                        &argument.value,
                        &prepared,
                        &mut fuel,
                    );
                    self.limits.arithmetic.steps -= allowance - fuel;
                    if let Ok(summary) = summary {
                        if !summary.may_run_cleanup
                            && !summary.accesses.iter().any(|access| access.write)
                        {
                            for target in summary.result_targets.iter().flatten().chain(
                                summary
                                    .pointer_fields
                                    .values()
                                    .filter_map(|targets| targets.as_ref())
                                    .flatten(),
                            ) {
                                self.limits
                                    .step(target.input_fields.len().saturating_add(1))?;
                                contract_inputs
                                    .insert((target.parameter, target.input_fields.clone()));
                            }
                            default_summaries.insert(argument.parameter, summary);
                        }
                    }
                }
                let Some(binding) = parameter_bindings.get(argument.parameter) else {
                    return Err(Reason::InvalidSignature);
                };
                super::memory::bound_type(&argument.value.ty, &mut self.limits.arithmetic.steps)
                    .map_err(|_| {
                        Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into())
                    })?;
                prepared.push((*binding, argument.value.ty.clone(), argument.parameter));
            }
        }
        let mut evaluated_targets = BTreeMap::new();
        let mut observed_inputs = BTreeMap::new();
        let mut evaluated_addresses = BTreeMap::new();
        let mut returned_addresses = BTreeMap::new();
        let mut returned_places = BTreeMap::new();
        let mut defaults = State {
            target: self.target(),
            frame: self.fresh_frame()?,
            facts: Facts::default(),
            domains: BTreeMap::new(),
            aggregates: BTreeMap::new(),
            paths: BTreeMap::new(),
            frozen: BTreeMap::new(),
            reads: BTreeMap::new(),
            read_aliases: BTreeMap::new(),
        };
        if !postconditions.is_empty() {
            transfers = self.copy_frozen_frame(state, &mut defaults)?;
        }
        // Declaration captures are immutable across the call. Transport their
        // symbolic facts alongside evaluated arguments, using the same copy
        // evidence so relations such as value <= maximum survive the frame.
        self.limits
            .step(self.captured_values.len() + self.associated_scalars.len())?;
        let captures = self
            .captured_values
            .values()
            .cloned()
            .chain(
                self.associated_scalars
                    .iter()
                    .map(|(_, ty, root)| (ty.clone(), *root)),
            )
            .collect::<Vec<_>>();
        for (ty, root) in captures {
            if state.facts.value(root).is_some() {
                let value = self.local_value_at(state, root)?;
                let transfer = self.prepare_copy(&value, state)?;
                bind_value_place(&mut defaults, root, &ty, value, self.limits)?;
                if let Some(transfer) = transfer {
                    transfers.extend(self.install_copy_at(&mut defaults, root, &[], transfer)?);
                }
            }
        }
        self.limits.step(arguments.len())?;
        let has_defaults = arguments.iter().any(|argument| argument.is_default);
        let stable_defaults = !has_defaults
            || ((!preconditions.is_empty()
                || stable_postcondition_parameters
                || !state.reads.is_empty())
                && self.defaults_preserve_memory(callee, arguments, parameter_bindings, true));
        for argument in arguments {
            if !state.facts.is_reachable() {
                break;
            }
            // Argument evaluation alternates caller/default frames;
            // neither frame's cached reads can survive effects in the other.
            defaults.forget_reads(self.limits)?;
            if argument.is_default && !stable_defaults {
                state.forget_reads(self.limits)?;
            }
            let mut value = if argument.is_default {
                self.child(&argument.value, &mut defaults, depth)?
            } else {
                self.child(&argument.value, state, depth)?
            };
            if argument.is_default
                && stable_defaults
                && matches!(argument.value.ty, Term::Pointer(_))
            {
                let origins = if let Some(summary) = default_summaries.get(&argument.parameter) {
                    self.summary_pointer_origins(
                        &summary.accesses,
                        summary.may_run_cleanup,
                        false,
                        summary.result_targets.as_ref(),
                        &returned_addresses,
                        state,
                    )?
                } else {
                    self.contract_pointer_origins(
                        &argument.value,
                        parameter_bindings,
                        &returned_addresses,
                        state,
                        0,
                    )?
                };
                if let Some(origins) = origins {
                    // Fixed loads in a readonly default use caller storage.
                    // The ordinary default-frame evaluation above still checks
                    // the expression; only explicit pointer provenance crosses.
                    value.set_pointer_origins(state.frame, origins, self.limits)?;
                }
            }
            if argument.is_default && stable_defaults {
                if let Some(summary) = default_summaries.get(&argument.parameter) {
                    for (fields, targets) in &summary.pointer_fields {
                        self.limits.step(fields.len().saturating_add(1))?;
                        if let Some(origins) = self.summary_pointer_origins(
                            &summary.accesses,
                            summary.may_run_cleanup,
                            false,
                            targets.as_ref(),
                            &returned_addresses,
                            state,
                        )? {
                            // Keep aggregate field provenance beside the prepared
                            // values: an opaque nominal result need not materialize
                            // caller storage into the private default frame.
                            returned_addresses
                                .insert((argument.parameter, fields.clone()), origins);
                        }
                    }
                }
            }
            if !argument.is_default || stable_defaults {
                for (parameter, fields) in &contract_inputs {
                    self.limits.step(fields.len().saturating_add(1))?;
                    if *parameter == argument.parameter {
                        let origins = if argument.is_default {
                            // Prepared values may carry caller-owned provenance,
                            // but their scalar projections belong to the default
                            // frame. Never reinterpret those local IDs in caller
                            // storage when explicit provenance is unavailable.
                            let mut leaf = Some(&value);
                            for index in fields {
                                leaf = leaf.and_then(|value| value.fields.as_ref()?.get(*index));
                            }
                            match leaf {
                                Some(leaf) => leaf
                                    .copy_pointer_origins(self.limits)?
                                    .filter(|(frame, _)| *frame == state.frame)
                                    .map(|(_, origins)| origins),
                                None => None,
                            }
                        } else {
                            self.pointer_input_origins(&value, fields, state)?
                        };
                        if let Some(origins) = origins {
                            returned_addresses.insert((*parameter, fields.clone()), origins);
                        }
                    }
                }
            }
            if !argument.is_default {
                if let Some(summary) = self.call_summary(callee) {
                    {
                        for target in summary
                            .accesses
                            .iter()
                            .map(|access| &access.target)
                            .chain(summary.result_targets.iter().flatten())
                            .chain(
                                summary
                                    .pointer_fields
                                    .values()
                                    .filter_map(|targets| targets.as_ref())
                                    .flatten(),
                            )
                        {
                            self.limits.step(1)?;
                            if target.parameter != argument.parameter {
                                continue;
                            }
                            self.limits
                                .step(target.input_fields.len().saturating_add(1))?;
                            let mut leaf = Some(&value);
                            for index in &target.input_fields {
                                self.limits.step(1)?;
                                leaf = leaf.and_then(|value| value.fields.as_ref()?.get(*index));
                            }
                            if let Some(leaf) = leaf {
                                if let Some((_, places)) = leaf
                                    .copy_pointer_target(self.limits)?
                                    .filter(|(frame, _)| *frame == state.frame)
                                {
                                    returned_places.insert(
                                        (argument.parameter, target.input_fields.clone()),
                                        places,
                                    );
                                }
                            }
                            if let Some(paths) =
                                self.pointer_input_origins(&value, &target.input_fields, state)?
                            {
                                returned_addresses.insert(
                                    (argument.parameter, target.input_fields.clone()),
                                    paths,
                                );
                            }
                        }
                    }
                }
            }
            {
                let target = value
                    .copy_pointer_target(self.limits)?
                    .filter(|(frame, _)| *frame == state.frame)
                    .map(|(_, target)| target);
                evaluated_targets.insert(argument.parameter, target);
                if !argument.is_default {
                    if let Some(address) = self.external_read_path(&argument.value)? {
                        if stable_postcondition_parameters {
                            if let Some(version) = state.facts.value(address.root) {
                                self.limits.step(address.fields.len().saturating_add(1))?;
                                evaluated_addresses
                                    .insert(argument.parameter, (address.clone(), version));
                            }
                        }
                        let mut observations = Vec::new();
                        for (path, observation) in &state.reads {
                            self.limits.step(path.fields.len().saturating_add(1))?;
                            if path.root == address.root && path.fields.starts_with(&address.fields)
                            {
                                observations.push((
                                    path.fields[address.fields.len()..].to_vec(),
                                    path.clone(),
                                    observation.clone(),
                                ));
                            }
                        }
                        observed_inputs.insert(argument.parameter, observations);
                    }
                } else if stable_defaults {
                    if let K::Local(address) = argument.value.kind {
                        self.limits.step(parameter_bindings.len())?;
                        if let Some(index) = parameter_bindings
                            .iter()
                            .position(|binding| *binding == address)
                        {
                            if let Some((path, version)) = evaluated_addresses.get(&index) {
                                self.limits.step(path.fields.len().saturating_add(1))?;
                                evaluated_addresses
                                    .insert(argument.parameter, (path.clone(), *version));
                            }
                            if let Some(observations) = observed_inputs.get(&index) {
                                for (fields, path, _) in observations {
                                    self.limits.step(
                                        fields
                                            .len()
                                            .saturating_add(path.fields.len())
                                            .saturating_add(1),
                                    )?;
                                }
                                observed_inputs.insert(argument.parameter, observations.clone());
                            }
                        }
                    }
                }
            }
            if needs_arguments
                && argument.value.ty == Term::Primitive(nir::Primitive::Bool)
                && value.range.is_none()
            {
                if let Some(condition) = &value.condition {
                    let source = if argument.is_default {
                        &defaults.facts
                    } else {
                        &state.facts
                    };
                    if let Some(truth) = condition.truth_by_enclosure(source, self.limits, 0)? {
                        let bit = Integer::from_u128(u128::from(truth));
                        value.range = Some(Interval::new(bit.clone(), bit.clone(), self.limits)?);
                        value.scalar = Some(Scalar::Constant(bit));
                    }
                }
            }
            let transfer = if !needs_arguments {
                None
            } else {
                self.prepare_copy(
                    &value,
                    if argument.is_default {
                        &defaults
                    } else {
                        state
                    },
                )?
            };
            let dec_arg_value = if is_self_recursive_decreases && !argument.is_default {
                Some(self.copy_numeric_value(&value)?)
            } else {
                None
            };
            if is_self_recursive_decreases {
                recursive_call_args.push((
                    argument.parameter,
                    argument.value.ty.clone(),
                    dec_arg_value,
                ));
            }
            if let Some(binding) = parameter_bindings.get(argument.parameter) {
                bind_value(
                    &mut defaults,
                    *binding,
                    &argument.value.ty,
                    value,
                    self.limits,
                )?;
                if let Some(transfer) = transfer {
                    transfers.extend(self.install_copy(&mut defaults, *binding, transfer)?);
                    self.finish_copy_batch(&mut defaults, &transfers)?;
                }
            } else if has_defaults || needs_arguments {
                return Err(Reason::InvalidSignature);
            }
        }
        let ordinary_count = match callee.ty.callable_signature() {
            Term::Function { parameters, .. } => parameters.len(),
            _ => parameter_bindings.len(),
        };
        for (offset, env_arg) in env_arguments.iter().enumerate() {
            if !state.facts.is_reachable() {
                break;
            }
            let slot = ordinary_count + offset;
            let value = self.child(env_arg, state, depth)?;
            if let Some(summary) = self.call_summary(callee) {
                for target in summary
                    .accesses
                    .iter()
                    .map(|access| &access.target)
                    .chain(summary.result_targets.iter().flatten())
                    .chain(
                        summary
                            .pointer_fields
                            .values()
                            .filter_map(|targets| targets.as_ref())
                            .flatten(),
                    )
                {
                    self.limits.step(1)?;
                    if target.parameter != slot {
                        continue;
                    }
                    self.limits
                        .step(target.input_fields.len().saturating_add(1))?;
                    let mut leaf = Some(&value);
                    for index in &target.input_fields {
                        self.limits.step(1)?;
                        leaf = leaf.and_then(|value| value.fields.as_ref()?.get(*index));
                    }
                    if let Some(leaf) = leaf {
                        if let Some((_, places)) = leaf
                            .copy_pointer_target(self.limits)?
                            .filter(|(frame, _)| *frame == state.frame)
                        {
                            returned_places.insert((slot, target.input_fields.clone()), places);
                        }
                    }
                    if let Some(paths) =
                        self.pointer_input_origins(&value, &target.input_fields, state)?
                    {
                        returned_addresses.insert((slot, target.input_fields.clone()), paths);
                    }
                }
            }
            let target = value
                .copy_pointer_target(self.limits)?
                .filter(|(frame, _)| *frame == state.frame)
                .map(|(_, target)| target);
            evaluated_targets.insert(slot, target);
            if let Some(address) = self.external_read_path(env_arg)? {
                if stable_postcondition_parameters {
                    if let Some(version) = state.facts.value(address.root) {
                        self.limits.step(address.fields.len().saturating_add(1))?;
                        evaluated_addresses.insert(slot, (address.clone(), version));
                    }
                }
                let mut observations = Vec::new();
                for (path, observation) in &state.reads {
                    self.limits.step(path.fields.len().saturating_add(1))?;
                    if path.root == address.root && path.fields.starts_with(&address.fields) {
                        observations.push((
                            path.fields[address.fields.len()..].to_vec(),
                            path.clone(),
                            observation.clone(),
                        ));
                    }
                }
                observed_inputs.insert(slot, observations);
            }
        }
        if state.facts.is_reachable()
            && stable_defaults
            && (!preconditions.is_empty() || readonly_postconditions)
        {
            // Import pointee observations only after every actual argument
            // has run. Captured targets preserve address evaluation order;
            // unknown-pointer evidence must still be current in the caller.
            let mut ordered = Vec::new();
            for (pointer, ty) in reads {
                if let Some(load_depth) = fixed_pointer_load_depth(pointer, self.limits)? {
                    ordered.push((load_depth, pointer, ty));
                }
            }
            self.limits.step(
                ordered
                    .len()
                    .saturating_mul(ordered.len().max(1).ilog2() as usize + 1),
            )?;
            ordered.sort_by_key(|(depth, _, _)| *depth);
            for (load_depth, pointer, ty) in ordered {
                if load_depth > 0 || matches!(ty, Term::Pointer(_)) {
                    let Some(origins) = self.contract_pointer_origins(
                        pointer,
                        parameter_bindings,
                        &returned_addresses,
                        state,
                        0,
                    )?
                    else {
                        continue;
                    };
                    let mut observed: Option<Value> = None;
                    for origin in origins {
                        let value = self.read_pointer_origin(origin, ty, state)?;
                        observed = Some(match observed {
                            Some(previous) => previous.join(&value, self.limits, 0)?,
                            None => value,
                        });
                    }
                    let Some(value) = observed else {
                        continue;
                    };
                    let path = if let Some(path) = self.external_read_path(pointer)? {
                        path
                    } else {
                        // Inner pointer observations have already been installed.
                        // Evaluate only the structurally fixed pointer chain in
                        // the private contract frame, never a source call.
                        let pointer_value = self.child(pointer, &mut defaults, depth)?;
                        let Some(path) = self.pointer_value_path(&pointer_value, &defaults)? else {
                            continue;
                        };
                        path
                    };
                    if matches!(ty, Term::Pointer(_)) {
                        // Keep caller origins outside the callee frame. This
                        // ghost identifies the corresponding loaded pointer.
                        self.observe_external_path(path, ty, &mut defaults)?;
                    } else {
                        let view = self.scalar_type_view(ty)?;
                        let Some(root) = self.result_root(&view)? else {
                            continue;
                        };
                        let transfer = self.prepare_copy(&value, state)?;
                        bind_value_place(&mut defaults, root, &view, value, self.limits)?;
                        if let Some(transfer) = transfer {
                            transfers.extend(self.install_copy_at(
                                &mut defaults,
                                root,
                                &[],
                                transfer,
                            )?);
                        }
                        defaults.reads.insert(path, (view, root));
                    }
                    continue;
                }
                let Some(path) = self.external_read_path(pointer)? else {
                    continue;
                };
                self.limits.step(parameter_bindings.len())?;
                let Some(parameter) = parameter_bindings
                    .iter()
                    .position(|binding| place(*binding) == path.root)
                else {
                    continue;
                };
                if defaults.reads.contains_key(&path) {
                    continue;
                }
                let view = self.scalar_type_view(ty)?;
                if !matches!(view, Term::Primitive(p) if p == nir::Primitive::Bool || self.integer_layout(p).is_some())
                {
                    continue;
                }
                let input_fields = owned_pointer_input_path(pointer, self.limits)?;
                let pointee_fields = &path.fields[input_fields.len()..];
                let local_targets = if input_fields.is_empty() {
                    evaluated_targets
                        .get(&parameter)
                        .and_then(|targets| targets.as_ref())
                } else {
                    returned_places.get(&(parameter, input_fields.clone()))
                };
                let observed = if let Some(targets) = local_targets {
                    let mut joined: Option<Value> = None;
                    for target in targets {
                        self.limits.step(
                            target
                                .fields
                                .len()
                                .saturating_add(pointee_fields.len())
                                .saturating_add(1),
                        )?;
                        let mut target = target.clone();
                        for (owner, index) in pointee_fields {
                            let owner = match owner {
                                AggregateKind::Record(id) => nir::program::FieldOwner::Nominal(*id),
                                AggregateKind::AnonymousRecord => {
                                    nir::program::FieldOwner::Anonymous
                                }
                                _ => return Err(Reason::InvalidSignature),
                            };
                            target.fields.push((owner, *index));
                        }
                        let value = self.read_pointer_place(state, &target)?;
                        joined = Some(match joined {
                            Some(old) => old.join(&value, self.limits, 0)?,
                            None => value,
                        });
                    }
                    joined
                } else if let Some(addresses) = returned_addresses.get(&(parameter, input_fields)) {
                    let mut joined: Option<Value> = None;
                    {
                        for address in addresses {
                            self.limits.step(
                                address
                                    .path_len()
                                    .saturating_add(pointee_fields.len())
                                    .saturating_add(1),
                            )?;
                            if !address.current(state) {
                                joined = None;
                                break;
                            }
                            let mut address = address.clone();
                            let mut fields = Vec::new();
                            for (kind, index) in pointee_fields {
                                let owner = match kind {
                                    AggregateKind::Record(id) => {
                                        nir::program::FieldOwner::Nominal(*id)
                                    }
                                    AggregateKind::AnonymousRecord => {
                                        nir::program::FieldOwner::Anonymous
                                    }
                                    _ => return Err(Reason::InvalidSignature),
                                };
                                fields.push((owner, *index));
                            }
                            address.project(&fields);
                            let current = self.read_pointer_origin(address, ty, state)?;
                            joined = Some(match joined {
                                Some(previous) => previous.join(&current, self.limits, 0)?,
                                None => current,
                            });
                        }
                    }
                    joined
                } else if let Some(observations) = observed_inputs.get(&parameter) {
                    let mut value = None;
                    for (fields, address, observation) in observations {
                        self.limits.step(fields.len().saturating_add(1))?;
                        if fields == &path.fields
                            && observation.0 == view
                            && state.reads.get(address) == Some(observation)
                        {
                            value = Some(self.local_value_at(state, observation.1)?);
                            break;
                        }
                    }
                    value
                } else {
                    None
                };
                let Some(value) = observed else {
                    continue;
                };
                let root = self.result_root(&view)?.ok_or(Reason::Unsupported)?;
                let transfer = self.prepare_copy(&value, state)?;
                bind_value_place(&mut defaults, root, &view, value, self.limits)?;
                if let Some(transfer) = transfer {
                    transfers.extend(self.install_copy_at(&mut defaults, root, &[], transfer)?);
                }
                defaults.reads.insert(path, (view, root));
            }
            self.finish_copy_batch(&mut defaults, &transfers)?;
        }
        if state.facts.is_reachable() {
            for predicate in &preconditions {
                let spec_only = match self.package {
                    Some(pkg) => nir::program::is_spec_only_predicate_in_package(
                        predicate,
                        pkg,
                        &mut self.limits.arithmetic.steps,
                    ),
                    None => nir::program::is_spec_only_predicate(
                        predicate,
                        &mut self.limits.arithmetic.steps,
                    ),
                }
                .unwrap_or(false);
                if spec_only {
                    continue;
                }
                let checked = self.child(predicate, &mut defaults, depth)?;
                let condition = checked.condition.ok_or(Reason::MissingPreconditionProof)?;
                defaults
                    .facts
                    .check_condition(&condition, true, self.limits)
                    .map_err(|_| Reason::MissingPreconditionProof)?;
                defaults.facts.assume(&condition, true, self.limits)?;
            }
        }
        if is_self_recursive_decreases && state.facts.is_reachable() {
            let mut dec_state = state.fork(self.limits)?;
            let mut param_remap = BTreeMap::new();
            let mut default_param_remap = BTreeMap::new();
            for (slot, ty, maybe_val) in recursive_call_args {
                let Some(binding) = self.current_parameters.get(slot).copied() else {
                    return Err(Reason::InvalidSignature);
                };
                let arg_val = match maybe_val {
                    Some(value) => value,
                    None => {
                        let arg = arguments
                            .iter()
                            .find(|arg| arg.parameter == slot)
                            .ok_or(Reason::InvalidSignature)?;
                        if !arg.is_default {
                            return Err(Reason::InvalidSignature);
                        }
                        iir::visit::expression(
                            &arg.value,
                            &mut self.limits.arithmetic.steps,
                            |node, _| {
                                if let K::Local(local) = node.kind
                                    && parameter_bindings.contains(&local)
                                    && !default_param_remap.contains_key(&local)
                                {
                                    return Err("unmapped parameter in default argument".into());
                                }
                                Ok(())
                            },
                        )
                        .map_err(|_| Reason::Unsupported)?;
                        let mut remapped_default = arg.value.clone();
                        let mut default_remap_budget = self.limits.arithmetic.steps.min(50_000);
                        nir::contracts::remap_predicate_metered(
                            &mut remapped_default,
                            &default_param_remap,
                            &mut default_remap_budget,
                        )
                        .map_err(|_| Reason::Unsupported)?;
                        self.child(&remapped_default, &mut dec_state, depth)?
                    }
                };
                let fresh = LocalId {
                    owner: u32::MAX - 2,
                    index: u32::try_from(slot).map_err(|_| Reason::InvalidSignature)?,
                };
                param_remap.insert(binding, fresh);
                if let Some(&callee_binding) = parameter_bindings.get(slot) {
                    default_param_remap.insert(callee_binding, fresh);
                }
                self.bind_related_value(&mut dec_state, fresh, &ty, arg_val)?;
            }
            let metrics = self.current_decreases.clone();
            let entry_places = self.entry_decreases_places.clone();
            let entry_values = entry_places
                .iter()
                .map(|entry_place| self.local_value_at(&dec_state, *entry_place))
                .collect::<Result<Vec<_>, _>>()?;
            let mut call_metrics = Vec::with_capacity(metrics.len());
            let mut remap_budget = self.limits.arithmetic.steps.min(50_000);
            for metric in &metrics {
                let mut remapped = metric.clone();
                nir::contracts::remap_predicate_metered(
                    &mut remapped,
                    &param_remap,
                    &mut remap_budget,
                )
                .map_err(|_| Reason::Unsupported)?;
                call_metrics.push(self.child(&remapped, &mut dec_state, depth)?);
            }
            self.require_lexicographic_decrease(
                &entry_values,
                &call_metrics,
                &dec_state,
                expr.source,
            )?;
        }
        for snapshot in snapshots {
            let index = parameter_bindings
                .iter()
                .position(|p| *p == snapshot.parameter)
                .ok_or(Reason::InvalidSignature)?;
            let argument = arguments
                .iter()
                .find(|a| a.parameter == index)
                .ok_or(Reason::InvalidSignature)?;
            self.materialize_entry_fields(&mut defaults, snapshot.parameter)?;
            let value = self.local_value(&defaults, snapshot.parameter)?;
            self.bind_related_value(&mut defaults, snapshot.binding, &argument.value.ty, value)?;
            defaults
                .frozen
                .insert(place(snapshot.binding), argument.value.ty.clone());
        }
        // Recheck after all argument evaluation, before call havoc retires
        // scalar facts. Only a complete scalar-write footprint guarantees
        // that the call cannot replace these pointer-valued bindings.
        let mut stable_addresses = BTreeMap::new();
        if stable_postcondition_parameters
            && stable_defaults
            && self.call_preserves_pointer_bindings(callee)?
        {
            for (parameter, (path, version)) in evaluated_addresses {
                self.limits.step(path.fields.len().saturating_add(1))?;
                if state.facts.value(path.root) == Some(version) {
                    stable_addresses.insert(parameter, path);
                }
            }
        }
        // Include selected defaults and map both writes and returned
        // aliases using argument values captured before later effects.
        let mut returned_pointer = None;
        if state.facts.is_reachable() {
            let mut plan = self.call_memory_plan(
                callee,
                arguments,
                env_arguments,
                parameter_bindings,
                Some(&evaluated_targets),
                Some(&returned_places),
                None,
                None,
            );
            if plan.is_none() && stable_defaults {
                plan = self.indirect_scalar_write_plan(callee, &returned_addresses, state)?;
            }
            if let Some(plan) = plan {
                returned_pointer = plan.returned;
                // Known destinations do not imply disjointness from an
                // external pointer. Any write invalidates its cached
                // reads; a proved empty write set preserves them.
                if !plan.writes.is_empty() {
                    state.forget_reads(self.limits)?;
                }
                for (target, ty) in plan.writes {
                    let unknown = self.unknown_value(&ty)?;
                    if target.is_root() {
                        bind_value(state, target.root, &ty, unknown, self.limits)?;
                    } else {
                        self.write_field(state, &target, unknown)?;
                    }
                }
            } else if !self.call_preserves_memory(callee, arguments, parameter_bindings) {
                // Even an opaque callee cannot replace a scalar local
                // whose address is never exposed. Pointer identities,
                // pointee reads and addressed storage are still havoced;
                // this is a storage fact, not a purity assumption.
                state.havoc_with_private_scalars(Some(&self.addressed_locals), self.limits)?;
            }
        }
        let delivered = if let Term::Computation { result, .. } = &expr.ty {
            result.as_ref()
        } else {
            &expr.ty
        };
        let result_ty = self.scalar_type_view(delivered)?;
        let memory_result =
            if stable_postcondition_parameters && stable_defaults && state.facts.is_reachable() {
                self.apply_memory_postconditions(
                    state,
                    &defaults,
                    &postconditions,
                    snapshots,
                    parameter_bindings,
                    &evaluated_targets,
                    &stable_addresses,
                    if readonly_postconditions {
                        None
                    } else {
                        result_binding
                    },
                    &result_ty,
                    // Include ordinary argument copies, not only frozen
                    // entry ghosts. Export validates their caller versions
                    // after all argument evaluation and memory invalidation.
                    &transfers,
                    depth,
                )?
            } else {
                None
            };
        let has_memory_result = memory_result.is_some();
        result = match memory_result {
            Some(value) => value,
            None => self.unknown_value(&result_ty)?,
        };
        if matches!(expr.ty, Term::Pointer(_)) {
            result.pointer_target = returned_pointer.map(|target| (state.frame, target));
        }
        if let Some(binding) = result_binding.filter(|_| !has_memory_result) {
            if state.facts.is_reachable()
                && !postconditions.is_empty()
                && let Some(root) = self.result_root(&result_ty)?
            {
                let mut returned = defaults;
                bind_value(&mut returned, binding, &result_ty, result, self.limits)?;
                for predicate in &postconditions {
                    if !exportable_postcondition(
                        predicate,
                        Some(binding),
                        snapshots,
                        (readonly_postconditions && stable_defaults).then_some(&returned.reads),
                        self.limits,
                    )? {
                        continue;
                    }
                    // These predicates were proved on every callee return.
                    // The caller observes their mathematical consequence;
                    // it does not re-execute predicate arithmetic here.
                    let old = std::mem::replace(&mut self.assuming_postcondition, true);
                    let checked = self.child(predicate, &mut returned, depth);
                    self.assuming_postcondition = old;
                    if let Some(condition) = checked?.condition {
                        returned.facts.assume(&condition, true, self.limits)?;
                    }
                }
                if !returned.facts.is_reachable() {
                    state
                        .facts
                        .assume(&Condition::Bool(false), true, self.limits)?;
                    result = Value::default();
                } else {
                    result = self.local_value(&returned, binding)?;
                    result.evidence = self.prepare_copy(&result, &returned)?;
                    self.bind_call_result(
                        state,
                        root,
                        &result_ty,
                        result,
                        &returned,
                        // Current caller versions decide which input
                        // relations survive, independently of writes to
                        // other storage or the presence of pointer posts.
                        &transfers,
                        &[],
                    )?;
                    result = self.local_value_at(state, root)?;
                }
            }
        }
        if matches!(expr.ty, Term::Pointer(_)) && result.pointer_target.is_none() {
            if let Some(summary) = self.call_summary(callee) {
                let stable_storage = self.call_preserves_pointer_bindings(callee)?;
                if let Some(origins) = self.summary_pointer_origins(
                    &summary.accesses,
                    summary.may_run_cleanup,
                    stable_storage,
                    summary.result_targets.as_ref(),
                    &returned_addresses,
                    state,
                )? {
                    result.set_pointer_origins(state.frame, origins, self.limits)?;
                }
            }
        }
        if stable_defaults
            && state.facts.is_reachable()
            && !matches!(
                delivered,
                Term::Primitive(_)
                    | Term::Function { .. }
                    | Term::UnsafeFunction(_)
                    | Term::PureFunction(_)
            )
        {
            let probe_allowance = (self.limits.arithmetic.steps / 16).min(1024);
            let mut probe_fuel = probe_allowance;
            let pure_data =
                super::memory::data_representation(self.package, delivered, &mut probe_fuel)
                    .unwrap_or(false);
            self.limits.arithmetic.steps -= probe_allowance - probe_fuel;
            if !pure_data && let Some(summary) = self.call_summary(callee) {
                if !summary.pointer_fields.is_empty() && !summary.may_run_cleanup {
                    let stable_storage = self.call_preserves_pointer_bindings(callee)?;
                    self.expand_owned_shape(&mut result, 0)?;
                    for (fields, targets) in &summary.pointer_fields {
                        self.limits.step(fields.len().saturating_add(1))?;
                        let Some(origins) = self.summary_pointer_origins(
                            &summary.accesses,
                            summary.may_run_cleanup,
                            stable_storage,
                            targets.as_ref(),
                            &returned_addresses,
                            state,
                        )?
                        else {
                            continue;
                        };
                        let mut leaf = Some(&mut result);
                        for index in fields {
                            leaf = leaf.and_then(|value| value.fields.as_mut()?.get_mut(*index));
                        }
                        if let Some(leaf) = leaf {
                            // Preserve field-specific caller provenance without
                            // identifying the returned aggregate with an input.
                            leaf.set_pointer_origins(state.frame, origins, self.limits)?;
                        }
                    }
                }
            }
        }
        Ok(result)
    }

    #[inline(never)]
    fn closure_expression(
        &mut self,
        expr: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        let result = Value::default();
        match &expr.kind {
            K::Closure {
                parameters,
                captures,
                body,
            } => {
                let Term::Function {
                    parameters: types, ..
                } = expr.ty.callable_signature()
                else {
                    return Err(Reason::InvalidSignature);
                };
                if parameters.len() != types.len() {
                    return Err(Reason::InvalidSignature);
                }
                let mut invocation = State {
                    target: self.target(),
                    frame: self.fresh_frame()?,
                    facts: Facts::default(),
                    domains: BTreeMap::new(),
                    aggregates: BTreeMap::new(),
                    paths: BTreeMap::new(),
                    frozen: BTreeMap::new(),
                    reads: BTreeMap::new(),
                    read_aliases: BTreeMap::new(),
                };
                self.limits.step(captures.len())?;
                let immutable_captures = captures
                    .iter()
                    .filter(|capture| {
                        capture.value.is_none()
                            && state.frozen.contains_key(&place(capture.binding))
                    })
                    .map(|capture| capture.binding)
                    .collect::<BTreeSet<_>>();
                let mutable_captures =
                    mutable_capture_paths(body, captures, &immutable_captures, self.limits)?;
                let mut copied_relations = Vec::new();
                for capture in captures {
                    if parameters.contains(&capture.binding)
                        || invocation.domains.contains_key(&place(capture.binding))
                    {
                        return Err(Reason::InvalidSignature);
                    }
                    let captured = if let Some(value) = &capture.value {
                        self.child(value, state, depth)?
                    } else {
                        self.local_value(state, capture.binding)?
                    };
                    if !state.facts.is_reachable() {
                        return Ok(Value::default());
                    }
                    let transfer = self.prepare_copy(&captured, state)?;
                    bind_value(
                        &mut invocation,
                        capture.binding,
                        &capture.ty,
                        captured,
                        self.limits,
                    )?;
                    if let Some(transfer) = transfer {
                        copied_relations.extend(self.install_copy(
                            &mut invocation,
                            capture.binding,
                            transfer,
                        )?);
                    }
                }
                for capture in captures {
                    if immutable_captures.contains(&capture.binding)
                        && !mutable_captures.contains_key(&capture.binding)
                    {
                        invocation
                            .frozen
                            .insert(place(capture.binding), capture.ty.clone());
                    }
                }
                self.finish_copies(&mut invocation, copied_relations)?;
                // Publish copies first, then invalidate the written paths using
                // the same versioning as real assignments. This also removes
                // relations that depended on the old mutable field values.
                for capture in captures {
                    let Some(paths) = mutable_captures.get(&capture.binding) else {
                        continue;
                    };
                    for path in paths {
                        self.limits.step(path.len().saturating_add(1))?;
                        if path.is_empty() {
                            bind_value(
                                &mut invocation,
                                capture.binding,
                                &capture.ty,
                                self.unknown_value(&capture.ty)?,
                                self.limits,
                            )?;
                            break; // The whole capture subsumes every subpath.
                        }
                        let mut ty = capture.ty.clone();
                        for (declaration, index) in path {
                            ty = self
                                .place_fields(&ty, *declaration)?
                                .get(*index)
                                .cloned()
                                .ok_or(Reason::InvalidSignature)?;
                        }
                        let unknown = self.unknown_value(&ty)?;
                        self.write_field(
                            &mut invocation,
                            &nir::program::Place {
                                root: capture.binding,
                                fields: path.clone(),
                            },
                            unknown,
                        )?;
                    }
                }
                for (binding, parameter) in parameters.iter().zip(types) {
                    if invocation.domains.contains_key(&place(*binding)) {
                        return Err(Reason::InvalidSignature);
                    }
                    // Closure signatures introduce a callable binder; their
                    // body annotations stay in the enclosing type-input scope.
                    // Lambda parameters are runtime values, not type binders.
                    let ty = parameter
                        .ty
                        .substitute_partial(&[])
                        .map_err(|_| Reason::InvalidSignature)?;
                    let ty = self.scalar_type_view(&ty)?;
                    bind(&mut invocation, *binding, &ty, None, self.limits)?;
                }
                // The body is validated for a future invocation. Its returns,
                // writes, calls and checks must not change the creator's state.
                self.closure_context.push(expr.source);
                let outer_exit = self.exit_contract.take();
                let checked = self.child(body, &mut invocation, depth);
                self.exit_contract = outer_exit;
                self.closure_context.pop();
                checked?;
            }
            _ => unreachable!(),
        }
        Ok(result)
    }

    fn known_branch(
        &mut self,
        condition: Option<&Condition>,
        state: &State,
    ) -> Result<Option<bool>, Reason> {
        let Some(condition) = condition else {
            return Ok(None);
        };
        if let Some(truth) = state.facts.known_condition(condition, self.limits)? {
            return Ok(Some(truth));
        }
        match condition.truth_by_enclosure(&state.facts, self.limits, 0) {
            Ok(truth) => Ok(truth),
            Err(Unknown::MissingBound(_)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    #[inline(never)]
    fn branch_expression(
        &mut self,
        expr: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        let mut result = Value::default();
        match &expr.kind {
            K::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let condition = self.child(condition, state, depth)?.condition;
                // The condition has already executed. A proved branch needs
                // neither a duplicate state nor an impossible-branch merge.
                if let Some(cond) = condition.as_ref()
                    && let Some(truth) = self.known_branch(Some(cond), state)?
                {
                    state.facts.assume(cond, truth, self.limits)?;
                    return if truth {
                        self.child(then_branch, state, depth)
                    } else if let Some(branch) = else_branch {
                        self.child(branch, state, depth)
                    } else {
                        Ok(Value::default())
                    };
                }
                let mut yes = state.fork(self.limits)?;
                let mut no = state.fork(self.limits)?;
                if let Some(condition) = &condition {
                    yes.facts.assume(condition, true, self.limits)?;
                    no.facts.assume(condition, false, self.limits)?;
                }
                let a = self.child(then_branch, &mut yes, depth)?;
                let b = if let Some(branch) = else_branch {
                    self.child(branch, &mut no, depth)?
                } else {
                    Value::default()
                };
                if let Some(root) = self.result_root(&expr.ty)? {
                    self.bind_result(&mut yes, root, &expr.ty, a)?;
                    self.bind_result(&mut no, root, &expr.ty, b)?;
                    *state = yes.merge(no, self.limits)?;
                    if state.facts.is_reachable() {
                        result = self.local_value_at(state, root)?;
                    }
                } else {
                    result = if !yes.facts.is_reachable() {
                        b
                    } else if !no.facts.is_reachable() {
                        a
                    } else {
                        a.join(&b, self.limits, 0)?
                    };
                    *state = yes.merge(no, self.limits)?;
                }
            }
            _ => unreachable!(),
        }
        Ok(result)
    }

    #[inline(never)]
    fn loop_expression(
        &mut self,
        identity: LocalId,
        body: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<(), Reason> {
        let mut tail = body;
        loop {
            self.limits.step(1)?;
            match &tail.kind {
                K::Block {
                    result: Some(result),
                    ..
                }
                | K::CallPreparation {
                    result: Some(result),
                    ..
                } => tail = result,
                K::Block {
                    statements,
                    result: None,
                }
                | K::CallPreparation {
                    statements,
                    result: None,
                } => match statements.last() {
                    Some(last) => tail = last,
                    None => break,
                },
                _ => break,
            }
        }
        let mut single = matches!(tail.kind,K::Break(target) if target==identity);
        if single {
            nir::visit::expression(body, &mut self.limits.arithmetic.steps, |expr, _| {
                if matches!(expr.kind,K::Continue(target) if target==identity) {
                    single = false;
                }
                Ok(())
            })
            .map_err(|_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()))?;
        }
        if single {
            if self.single_pass_exits.insert(identity, vec![]).is_some() {
                return Err(Reason::InvalidSignature);
            }
            let existing: BTreeSet<_> = state.domains.keys().copied().collect();
            let mut iteration = state.fork(self.limits)?;
            let checked = self.child(body, &mut iteration, depth);
            let exits = self
                .single_pass_exits
                .remove(&identity)
                .ok_or(Reason::InvalidSignature)?;
            checked?;
            let mut merged: Option<State> = None;
            for exit in exits {
                merged = Some(if let Some(previous) = merged {
                    previous.merge(exit, self.limits)?
                } else {
                    exit
                });
            }
            if let Some(mut exit) = merged {
                let mut retained = existing;
                retained.extend(self.captured_values.values().map(|(_, root)| *root));
                retained.extend(self.associated_scalars.iter().map(|(_, _, root)| *root));
                retained.extend(exit.frozen.keys().copied());
                if let Some(binding) = self.exit_contract.as_ref().and_then(|c| c.binding) {
                    retained.insert(place(binding));
                }
                exit.keep(&retained, self.limits)?;
                *state = exit;
            } else {
                state
                    .facts
                    .assume(&Condition::Bool(false), true, self.limits)?;
            }
        } else {
            let (header_obligations, header_invariants, header_decreases) =
                self.collect_loop_header_obligations(identity, body);
            if header_invariants.is_empty() && header_decreases.is_empty() {
                self.forget_loop_writes(body, state)?;
                let mut iteration = state.fork(self.limits)?;
                self.child(body, &mut iteration, depth)?;
                self.forget_loop_writes(body, state)?;
            } else {
                if state.facts.is_reachable() {
                    for (inv, inv_source) in &header_invariants {
                        self.verify_predicate_expr(
                            inv,
                            state,
                            depth,
                            *inv_source,
                            Reason::MissingInvariantProof,
                            true,
                        )?;
                    }
                    for (metric, metric_source) in &header_decreases {
                        let val = self.child(metric, state, depth)?;
                        self.require_non_negative(&val, state, *metric_source)?;
                    }
                }
                let existing: BTreeSet<_> = state.domains.keys().copied().collect();
                self.forget_loop_writes(body, state)?;
                let mut iteration = state.fork(self.limits)?;
                if iteration.facts.is_reachable() {
                    for (inv, inv_source) in &header_invariants {
                        let checked = self.child(inv, &mut iteration, depth)?;
                        let Some(cond) = checked.condition else {
                            self.record_failure(*inv_source);
                            return Err(Reason::MissingInvariantProof);
                        };
                        iteration.facts.assume(&cond, true, self.limits)?;
                    }
                }
                let mut decreases_entries = Vec::with_capacity(header_decreases.len());
                if iteration.facts.is_reachable() && !header_decreases.is_empty() {
                    let mut metric_locals = BTreeMap::new();
                    for (metric, _) in &header_decreases {
                        nir::visit::expression(
                            metric,
                            &mut self.limits.arithmetic.steps,
                            |node, _| {
                                if let K::Local(id) = node.kind {
                                    metric_locals.entry(id).or_insert_with(|| node.ty.clone());
                                }
                                Ok(())
                            },
                        )
                        .map_err(|_| {
                            Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into())
                        })?;
                    }
                    let mut header_remap = BTreeMap::new();
                    for (loc, ty) in metric_locals {
                        if iteration.facts.value(place(loc)).is_some() {
                            let val = self.local_value_at(&iteration, place(loc))?;
                            let snap_index = self.next_field;
                            self.next_field =
                                snap_index.checked_add(1).ok_or(Unknown::VersionExhausted)?;
                            let snap_local = LocalId {
                                owner: u32::MAX - 3,
                                index: snap_index,
                            };
                            self.bind_related_value(&mut iteration, snap_local, &ty, val)?;
                            header_remap.insert(loc, snap_local);
                        }
                    }
                    let mut remap_budget = self.limits.arithmetic.steps.min(50_000);
                    for (metric, metric_source) in &header_decreases {
                        let entry_val = self.child(metric, &mut iteration, depth)?;
                        self.require_non_negative(&entry_val, &iteration, *metric_source)?;
                        let mut entry_metric = metric.clone();
                        nir::contracts::remap_predicate_metered(
                            &mut entry_metric,
                            &header_remap,
                            &mut remap_budget,
                        )
                        .map_err(|_| Reason::Unsupported)?;
                        decreases_entries.push((entry_metric, metric.clone(), *metric_source));
                    }
                }
                if self
                    .loop_contexts
                    .insert(
                        identity,
                        LoopVerifyContext {
                            header_obligations,
                            invariants: header_invariants,
                            decreases: decreases_entries,
                            exits: Vec::new(),
                        },
                    )
                    .is_some()
                {
                    return Err(Reason::InvalidSignature);
                }
                let checked = self.child(body, &mut iteration, depth);
                let ctx = self
                    .loop_contexts
                    .remove(&identity)
                    .ok_or(Reason::InvalidSignature)?;
                checked?;
                if iteration.facts.is_reachable() {
                    for (inv, inv_source) in &ctx.invariants {
                        self.verify_predicate_expr(
                            inv,
                            &mut iteration,
                            depth,
                            *inv_source,
                            Reason::MissingInvariantProof,
                            false,
                        )?;
                    }
                    if !ctx.decreases.is_empty() {
                        let mut new_vals = Vec::with_capacity(ctx.decreases.len());
                        let mut old_vals = Vec::with_capacity(ctx.decreases.len());
                        let mut dec_source = body.source;
                        for (entry_metric, metric, metric_source) in &ctx.decreases {
                            dec_source = *metric_source;
                            old_vals.push(self.child(entry_metric, &mut iteration, depth)?);
                            new_vals.push(self.child(metric, &mut iteration, depth)?);
                        }
                        self.require_lexicographic_decrease(
                            &old_vals, &new_vals, &iteration, dec_source,
                        )?;
                    }
                }
                let mut merged: Option<State> = None;
                for exit in ctx.exits {
                    merged = Some(if let Some(previous) = merged {
                        previous.merge(exit, self.limits)?
                    } else {
                        exit
                    });
                }
                if let Some(mut exit) = merged {
                    let mut retained = existing;
                    retained.extend(self.captured_values.values().map(|(_, root)| *root));
                    retained.extend(self.associated_scalars.iter().map(|(_, _, root)| *root));
                    retained.extend(exit.frozen.keys().copied());
                    if let Some(binding) = self.exit_contract.as_ref().and_then(|c| c.binding) {
                        retained.insert(place(binding));
                    }
                    exit.keep(&retained, self.limits)?;
                    *state = exit;
                } else {
                    state
                        .facts
                        .assume(&Condition::Bool(false), true, self.limits)?;
                }
            }
        }
        Ok(())
    }

    fn integer_spelling(&mut self, text: &str) -> Result<Integer, Reason> {
        // NIR constants and patterns can carry a materialized sign even though
        // lexical integer tokens are unsigned. Both consumers share the same
        // parsing and arithmetic budget, including the cost of negation.
        let (negative, digits) = text
            .strip_prefix('-')
            .map_or((false, text), |digits| (true, digits));
        let value =
            Integer::parse_literal(digits, &mut self.limits.arithmetic).map_err(Unknown::from)?;
        if negative {
            Ok(value
                .negate(&mut self.limits.arithmetic)
                .map_err(Unknown::from)?)
        } else {
            Ok(value)
        }
    }

    #[inline(never)]
    fn binding_expression(
        &mut self,
        expr: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        let mut result = Value::default();
        match &expr.kind {
            K::ComptimeValue(Term::Rigid {
                declaration,
                sort: nir::Sort::ComptimeValue,
            }) => {
                self.limits.step(1)?;
                let view = self.scalar_type_view(&expr.ty)?;
                if !matches!(view, Term::Primitive(p) if self.integer_layout(p).is_some() || matches!(p, nir::Primitive::Bool | nir::Primitive::Integer))
                    && !matches!(
                        view,
                        Term::Tuple(_) | Term::Record(_) | Term::Nominal { .. }
                    )
                    && self.tuple_field_types(&view)?.is_none()
                {
                    return Ok(result);
                }
                let root = if let Some((domain, root)) = self.captured_values.get(declaration) {
                    if domain != &view {
                        return Err(Reason::InvalidSignature);
                    }
                    *root
                } else {
                    if self.package.is_none() {
                        return Ok(result);
                    }
                    let domains = self
                        .declarations
                        .domains(&mut self.limits.arithmetic.steps)
                        .map_err(declaration_failure)?
                        .clone();
                    let domain = domains.get(declaration).ok_or(Reason::InvalidSignature)?;
                    if self.scalar_type_view(domain)? != view {
                        return Err(Reason::InvalidSignature);
                    }
                    let root = self.result_root(&view)?.ok_or(Reason::Unsupported)?;
                    self.captured_values
                        .insert(*declaration, (view.clone(), root));
                    root
                };
                if state.facts.value(root).is_none() {
                    let unknown = self.unknown_value(&view)?;
                    bind_value_place(state, root, &view, unknown, self.limits)?;
                }
                // This root describes the immutable staged input, not a
                // runtime reconstruction or memory reachable through pointers.
                // Opaque runtime calls cannot change its field observations.
                state.frozen.insert(root, view.clone());
                return self.local_value_at(state, root);
            }
            K::ComptimeValue(
                value @ (Term::TupleValue(_) | Term::RecordValue(_) | Term::NominalValue { .. }),
            ) => {
                return self.completed_aggregate_value(value, &expr.ty, expr.source, state, depth);
            }
            K::ComptimeValue(value @ (Term::Bool(_) | Term::Char(_))) => {
                // Completed source scalars and literals observe the same
                // domain. This does not select a runtime Splice conversion.
                let literal = nir::scalar_construction::expression(
                    value,
                    &expr.ty,
                    self.target(),
                    expr.source,
                    &mut self.limits.arithmetic.steps,
                )
                .map_err(|error| match error {
                    nir::scalar_construction::Error::Budget => {
                        Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into())
                    }
                    nir::scalar_construction::Error::SizeLimit => {
                        Reason::Unknown(comptime_runtime::Error::SizeLimit.into())
                    }
                    nir::scalar_construction::Error::Invalid(_) => Reason::InvalidSignature,
                })?;
                return self.binding_expression(&literal, state, depth);
            }
            K::ComptimeValue(Term::Integer(value)) => {
                // Capture identity is not a type proposition. Only a completed
                // integer with checked domain evidence supplies a program fact.
                let number = self.limits.integer(value)?;
                let Term::Primitive(primitive) = &expr.ty else {
                    return Err(Reason::InvalidSignature);
                };
                if let Some((signed, width)) = self.integer_layout(*primitive) {
                    if signed {
                        number.to_signed(width).map_err(Unknown::from)?;
                    } else {
                        number.to_unsigned(width).map_err(Unknown::from)?;
                    }
                } else if *primitive != nir::Primitive::Integer {
                    return Err(Reason::InvalidSignature);
                }
                result.range = Some(Interval::singleton(&number, self.limits)?);
                result.scalar = Some(Scalar::Constant(number));
            }
            K::Literal(literal) => {
                let number = match literal {
                    Literal::SignedInteger(n) => Some(Integer::from_i128(*n)),
                    Literal::UnsignedInteger(n) => Some(Integer::from_u128(*n)),
                    Literal::Integer(text) => Some(self.integer_spelling(text)?),
                    Literal::Char(value) => Some(Integer::from_u128(u128::from(u32::from(*value)))),
                    Literal::PendingInteger { spelling, negative } => {
                        if let Term::Primitive(domain) = expr.ty {
                            let target = self.target();
                            let formed = nir::integer_formation::form(
                                spelling,
                                *negative,
                                domain,
                                target,
                                &mut self.limits.arithmetic,
                            )
                            .map_err(|cause| {
                                Reason::IntegerFormation(
                                    nir::integer_formation::FormationError {
                                        source: expr.source,
                                        target: expr.ty.clone(),
                                        layout: target,
                                        cause,
                                    }
                                    .to_string(),
                                )
                            })?;
                            Some(match formed {
                                Literal::SignedInteger(value) => Integer::from_i128(value),
                                Literal::UnsignedInteger(value) => Integer::from_u128(value),
                                Literal::Integer(text) => self.integer_spelling(&text)?,
                                _ => return Err(Reason::InvalidSignature),
                            })
                        } else {
                            // The caller has not selected a concrete domain;
                            // do not turn a pending proxy into value evidence.
                            None
                        }
                    }
                    Literal::Bool(value) => {
                        result.condition = Some(Condition::Bool(*value));
                        let encoded = Integer::from_u128(u128::from(*value));
                        result.range = Some(Interval::new(
                            encoded.clone(),
                            encoded.clone(),
                            self.limits,
                        )?);
                        result.scalar = Some(Scalar::Constant(encoded));
                        None
                    }
                    _ => None,
                };
                if let Some(number) = number {
                    result.range = Some(Interval::singleton(&number, self.limits)?);
                    result.scalar = Some(Scalar::Constant(number));
                }
            }
            K::Local(local) => {
                result = self.local_value_with_type(state, *local, Some(&expr.ty))?;
            }
            K::StagedValue(_) => {
                result = self.unknown_value(&expr.ty)?;
            }
            K::Unit
            | K::Function(_)
            | K::FunctionInstance { .. }
            | K::TraitMethod { .. }
            | K::ComptimeValue(_)
            | K::TypeValue(_) => {}
            _ => unreachable!(),
        }
        Ok(result)
    }

    // Recursive scopes must not reserve all completed-value decoding scratch
    // space at every nesting level in unoptimized compiler builds.
    #[inline(never)]
    fn scope_expression(
        &mut self,
        expr: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        match &expr.kind {
            K::Block {
                statements,
                result: tail,
            }
            | K::CallPreparation {
                statements,
                result: tail,
            } => {
                for statement in statements {
                    self.child(statement, state, depth)?;
                }
                if let Some(tail) = tail {
                    self.child(tail, state, depth)
                } else {
                    Ok(Value::default())
                }
            }
            K::Let { binding, value } => self.let_expression(*binding, value, state, depth),
            _ => unreachable!(),
        }
    }

    #[inline(never)]
    fn let_expression(
        &mut self,
        binding: nir::program::LocalId,
        value: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        let value_result = self.child(value, state, depth)?;
        if state.facts.is_reachable() {
            let alias = if matches!(value.ty, Term::Pointer(_)) {
                let path = match self.aliased_read_path(value, state)? {
                    Some(path) => Some(path),
                    None => self.pointer_value_path(&value_result, state)?,
                };
                path.and_then(|path| state.facts.value(path.root).map(|version| (path, version)))
            } else {
                None
            };
            self.bind_related_value(state, binding, &value.ty, value_result)?;
            state.read_aliases.remove(&place(binding));
            if let Some((path, source_version)) = alias {
                if let Some(alias_version) = state.facts.value(place(binding)) {
                    state
                        .read_aliases
                        .insert(place(binding), (path, source_version, alias_version));
                }
            }
        }
        Ok(Value::default())
    }

    fn completed_aggregate_value(
        &mut self,
        value: &Term,
        ty: &Term,
        source: SourceRange,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        self.limits.step(1)?;
        if depth >= 128 {
            return Err(Reason::DepthLimit);
        }
        let (kind, values, types): (AggregateKind, Vec<&Term>, Vec<Term>) = match value {
            Term::TupleValue(values) => {
                let Some(types) = self.tuple_field_types(ty)? else {
                    return self.unknown_value(ty);
                };
                self.limits.step(values.len())?;
                (AggregateKind::Tuple, values.iter().collect(), types)
            }
            Term::RecordValue(values) => {
                let Term::Record(types) = ty else {
                    return self.unknown_value(ty);
                };
                self.limits.step(values.len().saturating_add(types.len()))?;
                if values.len() != types.len()
                    || values
                        .iter()
                        .zip(types)
                        .any(|((name, _), (expected, _))| name != expected)
                {
                    return Err(Reason::InvalidSignature);
                }
                crate::associated::charge_projection_copy(ty, &mut self.limits.arithmetic.steps)
                    .map_err(|_| {
                        Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into())
                    })?;
                (
                    AggregateKind::AnonymousRecord,
                    values.iter().map(|(_, v)| v).collect(),
                    types.iter().map(|(_, t)| t.clone()).collect(),
                )
            }
            Term::NominalValue {
                ty: actual,
                variant,
                fields,
            } => {
                super::memory::bound_type(actual, &mut self.limits.arithmetic.steps).map_err(
                    |_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()),
                )?;
                if actual.as_ref() != ty {
                    return self.unknown_value(ty);
                }
                let Term::Nominal { declaration, .. } = ty else {
                    return self.unknown_value(ty);
                };
                let variant = variant.map(|index| index as usize);
                let types = self.nominal_fields(ty, *declaration, variant)?;
                self.limits.step(fields.len())?;
                (
                    variant.map_or(AggregateKind::Record(*declaration), |index| {
                        AggregateKind::Variant(*declaration, index)
                    }),
                    fields.iter().collect(),
                    types,
                )
            }
            _ => return Err(Reason::InvalidSignature),
        };
        if values.len() != types.len() {
            return Err(Reason::InvalidSignature);
        }
        let mut fields = Vec::new();
        for (value, domain) in values.into_iter().zip(types) {
            // Types and type lists may be legitimate fields of a comptime
            // aggregate. They supply no scalar program fact; their formation
            // remains the staging/type layer's responsibility.
            if value.sort() != nir::Sort::ComptimeValue
                || domain == Term::Primitive(nir::Primitive::Type)
            {
                super::memory::bound_type(value, &mut self.limits.arithmetic.steps).map_err(
                    |_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()),
                )?;
                fields.push(self.unknown_value(&domain)?);
                continue;
            }
            nir::comptime_values::validate(value, &domain, &mut self.limits.arithmetic.steps)
                .map_err(|error| match error {
                    nir::comptime_values::Error::Budget => {
                        Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into())
                    }
                    _ => Reason::InvalidSignature,
                })?;
            let expression = Expr {
                source,
                ty: domain,
                kind: K::ComptimeValue(value.clone()),
            };
            fields.push(self.binding_expression(&expression, state, depth + 1)?);
        }
        super::memory::bound_type(ty, &mut self.limits.arithmetic.steps)
            .map_err(|_| Reason::Unknown(comptime_runtime::Error::BudgetExhausted.into()))?;
        Ok(Value {
            aggregate_kind: Some(kind),
            nominal_type: Some(std::sync::Arc::new(ty.clone())),
            fields: Some(fields),
            ..Value::default()
        })
    }

    fn completed_effect_result(
        &mut self,
        mut value: Value,
        ty: &Term,
        state: &mut State,
    ) -> Result<Value, Reason> {
        if !state.facts.is_reachable() {
            return Ok(value);
        }
        let ty = if let Term::Computation { result, .. } = ty {
            result.as_ref()
        } else {
            ty
        };
        // The returned value is already complete. Retain its immutable evidence
        // while invalidating mutable storage reachable by the handled effects.
        value.evidence = self.prepare_copy(&value, state)?;
        state.havoc_with_private_scalars(Some(&self.addressed_locals), self.limits)?;
        if let Some(root) = self.result_root(ty)? {
            self.bind_result(state, root, ty, value)?;
            self.local_value_at(state, root)
        } else {
            Ok(value)
        }
    }

    fn normal_input_value(
        &mut self,
        input: &nir::program::NormalFormArgument,
        domain: Option<&Term>,
        state: &mut State,
        depth: usize,
    ) -> Result<(Value, Term), Reason> {
        self.limits.step(1)?;
        if depth >= 128 {
            return Err(Reason::DepthLimit);
        }
        if let Some(expression) = input.expression() {
            return Ok((
                self.child(expression, state, depth + 1)?,
                expression.ty.clone(),
            ));
        }
        if !state.facts.is_reachable() {
            return Ok((
                Value::default(),
                domain
                    .cloned()
                    .unwrap_or(Term::Primitive(nir::Primitive::Never)),
            ));
        }
        use nir::program::{ContextualLiteral as L, NormalFormArgument as A};
        match input {
            A::Literal {
                value: L::Integer { spelling, negative },
                source,
            } if domain == Some(&Term::Primitive(nir::Primitive::Integer)) => {
                let ty = Term::Primitive(nir::Primitive::Integer);
                let literal = Expr {
                    source: *source,
                    ty: ty.clone(),
                    kind: K::Literal(Literal::Integer(spelling.clone())),
                };
                let expression = if *negative {
                    Expr {
                        source: *source,
                        ty: ty.clone(),
                        kind: K::IntegerNegate(Box::new(literal)),
                    }
                } else {
                    literal
                };
                Ok((self.child(&expression, state, depth + 1)?, ty))
            }
            A::Literal {
                value: L::Integer { spelling, negative },
                source,
            } if matches!(domain, Some(Term::Primitive(primitive)) if self.integer_layout(*primitive).is_some()) =>
            {
                let ty = domain.ok_or(Reason::InvalidSignature)?;
                let Term::Primitive(primitive) = ty else {
                    return Err(Reason::InvalidSignature);
                };
                let (signed, bits) = self
                    .integer_layout(*primitive)
                    .ok_or(Reason::InvalidSignature)?;
                let mut value = self.integer_spelling(spelling)?;
                if *negative {
                    value = value
                        .negate(&mut self.limits.arithmetic)
                        .map_err(Unknown::from)?;
                }
                // These intrinsic conversions preserve the mathematical value
                // only within the target domain. Do not model them as wrapping.
                let literal = if signed {
                    Literal::SignedInteger(value.to_signed(bits).map_err(Unknown::from)?)
                } else {
                    Literal::UnsignedInteger(value.to_unsigned(bits).map_err(Unknown::from)?)
                };
                let expression = Expr {
                    source: *source,
                    ty: ty.clone(),
                    kind: K::Literal(literal),
                };
                Ok((self.child(&expression, state, depth + 1)?, ty.clone()))
            }
            A::Literal {
                value: L::Integer { spelling, negative },
                ..
            } if matches!(domain, Some(Term::Primitive(nir::Primitive::BitVec(_)))) => {
                let ty = domain.ok_or(Reason::InvalidSignature)?;
                let Term::Primitive(nir::Primitive::BitVec(width)) = ty else {
                    return Err(Reason::InvalidSignature);
                };
                let mut value = self.integer_spelling(spelling)?;
                if *negative {
                    value = value
                        .negate(&mut self.limits.arithmetic)
                        .map_err(Unknown::from)?;
                }
                value
                    .to_bitvec(*width, &mut self.limits.arithmetic)
                    .map_err(|failure| {
                        Unknown::from(match failure {
                            comptime_runtime::bitvec::Error::Resource(resource) => resource,
                            _ => comptime_runtime::Error::OutOfRange,
                        })
                    })?;
                // Exact bit construction grants no storage/unsafe permission
                // and no integer-program fact about later bit operations.
                Ok((self.unknown_value(ty)?, ty.clone()))
            }
            A::Block {
                statements, result, ..
            } => {
                for statement in statements {
                    self.child(statement, state, depth + 1)?;
                }
                match result {
                    Some(result) => self.normal_input_value(result, domain, state, depth + 1),
                    None => Ok((Value::default(), Term::Primitive(nir::Primitive::Void))),
                }
            }
            A::If {
                condition,
                then_input,
                else_input,
                ..
            } => {
                let ty = domain.ok_or(Reason::Unsupported)?;
                let condition = self.child(condition, state, depth + 1)?.condition;
                let mut yes = state.fork(self.limits)?;
                let mut no = state.fork(self.limits)?;
                if let Some(condition) = condition {
                    yes.facts.assume(&condition, true, self.limits)?;
                    no.facts.assume(&condition, false, self.limits)?;
                }
                let (a, _) = self.normal_input_value(then_input, domain, &mut yes, depth + 1)?;
                let (b, _) = self.normal_input_value(else_input, domain, &mut no, depth + 1)?;
                let result = if let Some(root) = self.result_root(ty)? {
                    self.bind_result(&mut yes, root, ty, a)?;
                    self.bind_result(&mut no, root, ty, b)?;
                    *state = yes.merge(no, self.limits)?;
                    if state.facts.is_reachable() {
                        self.local_value_at(state, root)?
                    } else {
                        Value::default()
                    }
                } else {
                    let result = if !yes.facts.is_reachable() {
                        b
                    } else if !no.facts.is_reachable() {
                        a
                    } else {
                        a.join(&b, self.limits, 0)?
                    };
                    *state = yes.merge(no, self.limits)?;
                    result
                };
                Ok((result, ty.clone()))
            }
            A::Match { value, arms, .. } => {
                let ty = domain.ok_or(Reason::Unsupported)?;
                Ok((
                    self.normal_match_input(value, arms, ty, state, depth + 1)?,
                    ty.clone(),
                ))
            }
            A::Literal {
                value: L::Unit | L::Null,
                ..
            } if matches!(
                domain,
                Some(Term::Primitive(nir::Primitive::Void | nir::Primitive::Type))
            ) =>
            {
                Ok((
                    Value::default(),
                    domain.ok_or(Reason::InvalidSignature)?.clone(),
                ))
            }
            A::Tuple { items, .. } => {
                let ty = domain.ok_or(Reason::Unsupported)?;
                if *ty == Term::Primitive(nir::Primitive::Type) {
                    for item in items {
                        if !state.facts.is_reachable() {
                            break;
                        }
                        self.normal_input_value(item, Some(ty), state, depth + 1)?;
                    }
                    return Ok((Value::default(), ty.clone()));
                }
                let domains = self.tuple_field_types(ty)?.ok_or(Reason::Unsupported)?;
                if domains.len() != items.len() {
                    return Err(Reason::Unsupported);
                }
                let mut fields = Vec::new();
                for (item, domain) in items.iter().zip(&domains) {
                    if !state.facts.is_reachable() {
                        return Ok((Value::default(), ty.clone()));
                    }
                    let (mut value, _) =
                        self.normal_input_value(item, Some(domain), state, depth + 1)?;
                    if !state.facts.is_reachable() {
                        return Ok((Value::default(), ty.clone()));
                    }
                    value.evidence = self.prepare_copy(&value, state)?;
                    fields.push(value.snapshot(self.limits, 0)?);
                }
                let value = Value {
                    nominal_type: Some(std::sync::Arc::new(ty.clone())),
                    fields: Some(fields),
                    aggregate_kind: Some(AggregateKind::Tuple),
                    ..Value::default()
                };
                Ok((self.materialize_aggregate(value, ty, state)?, ty.clone()))
            }
            nir::program::NormalFormArgument::List { items, .. } => {
                for item in items {
                    if !state.facts.is_reachable() {
                        break;
                    }
                    self.normal_input_value(item, None, state, depth + 1)?;
                }
                // The collector stores Type descriptions, not program scalar
                // evidence. Keep its declared list domain and operand effects.
                Ok((Value::default(), domain.ok_or(Reason::Unsupported)?.clone()))
            }
            _ => Err(Reason::Unsupported),
        }
    }

    #[inline(never)]
    fn control_expression(
        &mut self,
        expr: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        match &expr.kind {
            K::EffectResume(value) => self.effect_resume_expression(value, state, depth),
            K::EffectHandle {
                computation,
                handlers,
                ..
            } => self.effect_handle_expression(expr, computation, handlers, state, depth),
            K::EffectComputation { body, .. } => self.child(body, state, depth),
            K::EffectRun { computation, .. } => {
                self.effect_run_expression(expr, computation, state, depth)
            }
            K::EffectRequest { arguments, .. } => {
                self.effect_request_expression(expr, arguments, state, depth)
            }
            K::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                self.let_pattern(
                    pattern,
                    value,
                    guard.as_deref(),
                    otherwise.as_deref(),
                    state,
                    depth,
                )?;
                Ok(Value::default())
            }
            K::Match { value, arms } => {
                self.match_expression(value, arms, &expr.ty, state, depth, false)
            }
            K::RequirePredicate(predicate) | K::EnsurePredicate(predicate) => {
                let spec_only = match self.package {
                    Some(pkg) => nir::program::is_spec_only_predicate_in_package(
                        predicate,
                        pkg,
                        &mut self.limits.arithmetic.steps,
                    ),
                    None => nir::program::is_spec_only_predicate(
                        predicate,
                        &mut self.limits.arithmetic.steps,
                    ),
                }
                .unwrap_or(false);
                if spec_only {
                    return Ok(Value::default());
                }
                self.predicate_obligation_expression(expr, predicate, state, depth)
            }
            K::CheckPredicate(condition) => {
                let spec_only = match self.package {
                    Some(pkg) => nir::program::is_spec_only_predicate_in_package(
                        condition,
                        pkg,
                        &mut self.limits.arithmetic.steps,
                    ),
                    None => nir::program::is_spec_only_predicate(
                        condition,
                        &mut self.limits.arithmetic.steps,
                    ),
                }
                .unwrap_or(false);
                if spec_only {
                    return Ok(Value::default());
                }
                self.check_predicate_expression(expr, condition, state, depth)
            }
            K::If { .. } => self.branch_expression(expr, state, depth),
            K::Return(value) => self.return_expression(value.as_deref(), state, depth),
            K::Loop { identity, body } => {
                self.loop_expression(*identity, body, state, depth)?;
                Ok(Value::default())
            }
            K::Break(identity) | K::Continue(identity) => {
                self.jump_expression(expr, *identity, state, depth)
            }
            K::Call {
                callee,
                arguments,
                parameter_bindings,
                env_arguments,
            } => self.call_expression(
                expr,
                callee,
                arguments,
                env_arguments,
                parameter_bindings,
                state,
                depth,
            ),
            K::Snapshot(value) => self.child(value, state, depth),
            _ => unreachable!(),
        }
    }

    #[inline(never)]
    fn effect_resume_expression(
        &mut self,
        value: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        self.child(value, state, depth)?;
        state
            .facts
            .assume(&Condition::Bool(false), true, self.limits)?;
        Ok(Value::default())
    }

    #[inline(never)]
    fn effect_handle_expression(
        &mut self,
        expr: &Expr,
        computation: &Expr,
        handlers: &[nir::program::EffectHandler],
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        for handler in handlers {
            self.effect_handler_arms(handler, state, depth)?;
        }
        // Installation-time providers can mutate captured storage even
        // when the subject never requests an operation. Entry facts
        // therefore cannot flow into that subject unchanged. Stable
        // by-value scalars remain valid: the full-function scan rules
        // out both writes and address exposure for those bindings.
        if handlers
            .iter()
            .any(|handler| handler.abi == nir::effects::Abi::DirectPassing)
        {
            state.havoc_with_private_scalars(self.handler_unstable_locals.as_ref(), self.limits)?;
        }
        let completed = self.child(computation, state, depth)?;
        self.completed_effect_result(completed, &expr.ty, state)
    }

    #[inline(never)]
    fn effect_run_expression(
        &mut self,
        expr: &Expr,
        computation: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        let completed = self.child(computation, state, depth)?;
        self.completed_effect_result(completed, &expr.ty, state)
    }

    #[inline(never)]
    fn effect_request_expression(
        &mut self,
        expr: &Expr,
        arguments: &[Expr],
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        for argument in arguments {
            self.child(argument, state, depth)?;
        }
        state.havoc_with_private_scalars(Some(&self.addressed_locals), self.limits)?;
        self.unknown_value(&expr.ty)
    }

    #[inline(never)]
    fn predicate_obligation_expression(
        &mut self,
        expr: &Expr,
        predicate: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        if self.loop_contexts.values().any(|ctx| {
            ctx.header_obligations
                .contains(&(expr as *const Expr as usize))
        }) {
            return Ok(Value::default());
        }
        if state.facts.is_reachable() {
            let role = self
                .package
                .and_then(|pkg| pkg.safety_contracts.role(expr.source));
            if matches!(role, Some(nir::program::PredicateRole::LoopDecreases)) {
                self.record_failure(expr.source);
                return Err(Reason::MissingTerminationProof);
            }
            let failure_reason = || match role {
                Some(nir::program::PredicateRole::Assert) => Reason::MissingAssertionProof,
                Some(nir::program::PredicateRole::Invariant) => Reason::MissingInvariantProof,
                Some(nir::program::PredicateRole::LoopDecreases) => Reason::MissingTerminationProof,
                Some(nir::program::PredicateRole::Assume) | None
                    if matches!(expr.kind, K::RequirePredicate(_)) =>
                {
                    Reason::MissingPreconditionProof
                }
                Some(nir::program::PredicateRole::Assume) | None => {
                    Reason::MissingPostconditionProof
                }
            };
            // Predicate-local pattern bindings and constructor ghosts
            // cannot escape a void proof obligation. Keep caller roots
            // and project surviving observations when leaving its scope.
            self.limits.step(state.domains.len())?;
            let existing = state.domains.keys().copied().collect();
            let checked = self.child(predicate, state, depth)?;
            let Some(condition) = checked.condition else {
                self.record_failure(expr.source);
                return Err(failure_reason());
            };
            state
                .facts
                .check_condition(&condition, true, self.limits)
                .map_err(|_| {
                    self.record_failure(expr.source);
                    failure_reason()
                })?;
            state.facts.assume(&condition, true, self.limits)?;
            state.keep(&existing, self.limits)?;
        }
        Ok(Value::default())
    }

    #[inline(never)]
    fn check_predicate_expression(
        &mut self,
        expr: &Expr,
        condition: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        let checked = self.child(condition, state, depth)?;
        let check_input = if let Some(condition) = checked.condition {
            let facts = if self.collect_points {
                Some(state.facts.fork(self.limits)?)
            } else {
                None
            };
            state.facts.assume(&condition, true, self.limits)?;
            facts.and_then(|facts| {
                self.site_indices
                    .get(&(expr as *const Expr as usize))
                    .copied()
                    .map(|site| CheckInput {
                        site,
                        condition,
                        facts,
                    })
            })
        } else {
            None
        };
        self.record(expr, state, PointKind::Check, None)?;
        if self.collect_points
            && let Some(last) = self.points.last_mut()
        {
            last.check_input = check_input;
        }
        Ok(Value::default())
    }

    #[inline(never)]
    fn return_expression(
        &mut self,
        value: Option<&Expr>,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        if let Some(value) = value {
            self.tail(value, state, depth)?;
        } else {
            self.check_exit(Value::default(), None, state, depth)?;
        }
        state
            .facts
            .assume(&Condition::Bool(false), true, self.limits)?;
        Ok(Value::default())
    }

    #[inline(never)]
    fn jump_expression(
        &mut self,
        expr: &Expr,
        identity: nir::program::LocalId,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        if matches!(expr.kind, K::Break(_)) {
            if let Some(exits) = self.single_pass_exits.get_mut(&identity) {
                let exit = state.fork(self.limits)?;
                exits.push(exit);
            } else if let Some(ctx) = self.loop_contexts.get_mut(&identity) {
                let exit = state.fork(self.limits)?;
                ctx.exits.push(exit);
            }
        } else if matches!(expr.kind, K::Continue(_))
            && state.facts.is_reachable()
            && self.loop_contexts.contains_key(&identity)
        {
            let invariants = self.loop_contexts[&identity].invariants.clone();
            let decreases = self.loop_contexts[&identity].decreases.clone();
            for (inv, inv_source) in &invariants {
                self.verify_predicate_expr(
                    inv,
                    state,
                    depth,
                    *inv_source,
                    Reason::MissingInvariantProof,
                    false,
                )?;
            }
            if !decreases.is_empty() {
                let mut old_vals = Vec::with_capacity(decreases.len());
                let mut new_vals = Vec::with_capacity(decreases.len());
                let mut dec_source = expr.source;
                for (entry_metric, metric, metric_source) in &decreases {
                    dec_source = *metric_source;
                    old_vals.push(self.child(entry_metric, state, depth)?);
                    new_vals.push(self.child(metric, state, depth)?);
                }
                self.require_lexicographic_decrease(&old_vals, &new_vals, state, dec_source)?;
            }
        }
        state
            .facts
            .assume(&Condition::Bool(false), true, self.limits)?;
        Ok(Value::default())
    }

    fn collect_loop_header_obligations(
        &self,
        identity: nir::program::LocalId,
        body: &Expr,
    ) -> (
        BTreeSet<usize>,
        Vec<(Expr, SourceRange)>,
        Vec<(Expr, SourceRange)>,
    ) {
        fn is_while_guard_break(expr: &Expr, identity: nir::program::LocalId) -> bool {
            let inner = match &expr.kind {
                K::Discard(inner) => inner.as_ref(),
                _ => expr,
            };
            let K::If {
                then_branch,
                else_branch: None,
                ..
            } = &inner.kind
            else {
                return false;
            };
            match &then_branch.kind {
                K::Break(target) => *target == identity,
                K::Block { statements, result } => match (statements.as_slice(), result.as_deref())
                {
                    ([], Some(expr)) | ([expr], None) => {
                        matches!(expr.kind, K::Break(target) if target == identity)
                    }
                    _ => false,
                },
                _ => false,
            }
        }

        let mut header_obligations = BTreeSet::new();
        let mut invariants = Vec::new();
        let mut decreases = Vec::new();
        let statements = match &body.kind {
            K::Block {
                statements,
                result: Some(inner),
            }
            | K::CallPreparation {
                statements,
                result: Some(inner),
            } if statements.len() == 1 && is_while_guard_break(&statements[0], identity) => {
                match &inner.kind {
                    K::Block { statements, .. } | K::CallPreparation { statements, .. } => {
                        statements.as_slice()
                    }
                    _ => &[][..],
                }
            }
            K::Block { statements, .. } | K::CallPreparation { statements, .. } => {
                statements.as_slice()
            }
            _ => &[][..],
        };
        let Some(package) = self.package else {
            return (header_obligations, invariants, decreases);
        };
        for stmt in statements {
            let inner = match &stmt.kind {
                K::Discard(inner) => inner.as_ref(),
                _ => stmt,
            };
            let K::RequirePredicate(predicate) = &inner.kind else {
                break;
            };
            match package.safety_contracts.role(inner.source) {
                Some(nir::program::PredicateRole::Invariant) => {
                    header_obligations.insert(inner as *const Expr as usize);
                    invariants.push((predicate.as_ref().clone(), inner.source));
                }
                Some(nir::program::PredicateRole::LoopDecreases) => {
                    header_obligations.insert(inner as *const Expr as usize);
                    if let K::ScalarGreaterEqual(metric, _) = &predicate.kind {
                        decreases.push((metric.as_ref().clone(), inner.source));
                    }
                }
                _ => break,
            }
        }
        (header_obligations, invariants, decreases)
    }

    fn record_failure(&mut self, source: SourceRange) {
        self.failure_source.get_or_insert(source);
    }

    fn snapshot_entry_decreases(
        &mut self,
        state: &mut State,
        metric: &Expr,
        entry_val: Value,
    ) -> Result<PlaceId, Reason> {
        let local = self.next_field;
        self.next_field = local.checked_add(1).ok_or(Unknown::VersionExhausted)?;
        let entry_place = PlaceId {
            owner: u64::MAX,
            local,
        };
        let transfer = self.prepare_copy(&entry_val, state)?;
        bind_value_place(state, entry_place, &metric.ty, entry_val, self.limits)?;
        if let Some(transfer) = transfer {
            let installed = self.install_copy_at(state, entry_place, &[], transfer)?;
            self.finish_copies(state, installed)?;
        }
        state.frozen.insert(entry_place, metric.ty.clone());
        Ok(entry_place)
    }

    fn verify_predicate_expr(
        &mut self,
        predicate: &Expr,
        state: &mut State,
        depth: usize,
        source: SourceRange,
        failure: Reason,
        assume_after: bool,
    ) -> Result<(), Reason> {
        if !state.facts.is_reachable() {
            return Ok(());
        }
        self.limits.step(state.domains.len())?;
        let existing = state.domains.keys().copied().collect();
        let checked = self.child(predicate, state, depth)?;
        let Some(condition) = checked.condition else {
            self.record_failure(source);
            return Err(failure);
        };
        if state
            .facts
            .check_condition(&condition, true, self.limits)
            .is_err()
        {
            self.record_failure(source);
            return Err(failure);
        }
        if assume_after {
            state.facts.assume(&condition, true, self.limits)?;
        }
        state.keep(&existing, self.limits)?;
        Ok(())
    }

    fn zero_scalar_value(&mut self) -> Result<Value, Unknown> {
        let zero = Integer::from_u128(0);
        Ok(Value {
            range: Some(Interval::singleton(&zero, self.limits)?),
            scalar: Some(Scalar::Constant(zero)),
            ..Value::default()
        })
    }

    fn copy_numeric_value(&mut self, value: &Value) -> Result<Value, Unknown> {
        if value.fields.is_some() || value.aggregate_kind.is_some() {
            return value.snapshot(self.limits, 0);
        }
        Ok(Value {
            unbounded_integer: value.unbounded_integer,
            range: value
                .range
                .as_ref()
                .map(|r| r.copy(self.limits))
                .transpose()?,
            scalar: match &value.scalar {
                Some(Scalar::Local(id)) => Some(Scalar::Local(*id)),
                Some(Scalar::Constant(n)) => Some(Scalar::Constant(self.limits.integer(n)?)),
                None => None,
            },
            polynomial: value
                .polynomial
                .as_ref()
                .map(|p| p.copy(self.limits))
                .transpose()?,
            ..Value::default()
        })
    }

    fn require_non_negative(
        &mut self,
        value: &Value,
        state: &State,
        source: SourceRange,
    ) -> Result<(), Reason> {
        let zero = self.zero_scalar_value()?;
        let val_copy = self.copy_numeric_value(value)?;
        let Some(cond) = compare_values(val_copy, zero, C::GreaterEqual, self.limits)? else {
            self.record_failure(source);
            return Err(Reason::MissingTerminationProof);
        };
        state
            .facts
            .check_condition(&cond, true, self.limits)
            .map_err(|_| {
                self.record_failure(source);
                Reason::MissingTerminationProof
            })
    }

    fn require_lexicographic_decrease(
        &mut self,
        old_vals: &[Value],
        new_vals: &[Value],
        state: &State,
        source: SourceRange,
    ) -> Result<(), Reason> {
        if old_vals.len() != new_vals.len() || new_vals.is_empty() {
            return Err(Reason::InvalidSignature);
        }
        for val in new_vals {
            self.require_non_negative(val, state, source)?;
        }
        let mut idx = new_vals.len() - 1;
        let new_last = self.copy_numeric_value(&new_vals[idx])?;
        let old_last = self.copy_numeric_value(&old_vals[idx])?;
        let mut lex =
            compare_values(new_last, old_last, C::Less, self.limits)?.ok_or_else(|| {
                self.record_failure(source);
                Reason::MissingTerminationProof
            })?;
        while idx > 0 {
            idx -= 1;
            let new_i = self.copy_numeric_value(&new_vals[idx])?;
            let old_i = self.copy_numeric_value(&old_vals[idx])?;
            let lt = compare_values(new_i, old_i, C::Less, self.limits)?.ok_or_else(|| {
                self.record_failure(source);
                Reason::MissingTerminationProof
            })?;
            let new_eq = self.copy_numeric_value(&new_vals[idx])?;
            let old_eq = self.copy_numeric_value(&old_vals[idx])?;
            let eq = compare_values(new_eq, old_eq, C::Equal, self.limits)?.ok_or_else(|| {
                self.record_failure(source);
                Reason::MissingTerminationProof
            })?;
            lex = Condition::Or(
                Box::new(lt),
                Box::new(Condition::And(Box::new(eq), Box::new(lex))),
            );
        }
        state
            .facts
            .check_condition(&lex, true, self.limits)
            .map_err(|_| {
                self.record_failure(source);
                Reason::MissingTerminationProof
            })
    }

    #[inline(never)]
    fn general_expression(
        &mut self,
        expr: &Expr,
        state: &mut State,
        depth: usize,
    ) -> Result<Value, Reason> {
        match &expr.kind {
            K::AddressOf(_)
            | K::ConstAddress { .. }
            | K::StaticAddress(_)
            | K::PointerField { .. }
            | K::PointerAnonymousField { .. }
            | K::ReadPointer(_) => self.pointer_read_expression(expr, state, depth),
            K::BitWritePointer { .. }
            | K::WritePointer { .. }
            | K::Assign { .. }
            | K::BitAssign { .. }
            | K::BitUpdate { .. } => self.write_expression(expr, state, depth),
            K::Closure { .. }
            | K::UnsafeScope(_)
            | K::AssertReachability { .. }
            | K::Discard(_)
            | K::NewtypeConvert(_) => self.transparent_expression(expr, state, depth),
            K::PlannedFunctionInstance { .. }
            | K::ApplyNormalForm { .. }
            | K::NormalFormType { .. }
            | K::NominalType { .. }
            | K::WithTypeInputs { .. }
            | K::CheckTypeAlias { .. }
            | K::TypeList(_)
            | K::FunctionType { .. }
            | K::OptionalType(_)
            | K::PointerType(_)
            | K::TraitObjectType { .. }
            | K::DynCast(_)
            | K::DynCall(_)
            | K::BitVecType(_)
            | K::FunctionResultType { .. }
            | K::ClosureType { .. }
            | K::TypeEqual(..)
            | K::TypeKind { .. }
            | K::TypeQualified { .. }
            | K::TypeNotSized { .. }
            | K::TypeLayout { .. }
            | K::TypeHasField { .. }
            | K::TypeFieldType { .. }
            | K::StructFieldType { .. }
            | K::VariantFieldType { .. }
            | K::FieldPtr { .. }
            | K::FieldValue { .. }
            | K::ComptimeFieldEntry { .. }
            | K::NamedField { .. }
            | K::ConstructStruct { .. }
            | K::ConstructEnum { .. }
            | K::EnumVariantIndex(_)
            | K::EnumVariantFieldPtr { .. }
            | K::TupleAppend { .. } => self.formation_expression(expr, state, depth),
            K::ErrorConvert { .. }
            | K::OptionalAbsent
            | K::OptionalPresent(_)
            | K::Object { .. }
            | K::Tuple(_)
            | K::Array(_)
            | K::AnonymousRecord { .. }
            | K::Record { .. }
            | K::Variant { .. }
            | K::AnonymousField { .. }
            | K::AssociatedValue { .. }
            | K::Field { .. } => self.aggregate_expression(expr, state, depth),
            _ => self.operation_expression(expr, state, depth),
        }
    }
}

impl From<Unknown> for Reason {
    fn from(value: Unknown) -> Self {
        Self::Unknown(value)
    }
}

fn compare_values(
    a: Value,
    b: Value,
    relation: C,
    limits: &mut Limits,
) -> Result<Option<Condition>, Unknown> {
    // Resolve comparisons of evaluated intervals before constructing symbolic
    // relations. Known truth needs no additional branch relation or solver work.
    if let (Some(a), Some(b)) = (&a.range, &b.range) {
        let high_low = limits.compare(a.upper(), b.lower())?;
        let low_high = limits.compare(a.lower(), b.upper())?;
        let truth = match relation {
            C::Less if high_low.is_lt() => Some(true),
            C::Less if !low_high.is_lt() => Some(false),
            C::LessEqual if !high_low.is_gt() => Some(true),
            C::LessEqual if low_high.is_gt() => Some(false),
            C::Greater if low_high.is_gt() => Some(true),
            C::Greater if !high_low.is_gt() => Some(false),
            C::GreaterEqual if !low_high.is_lt() => Some(true),
            C::GreaterEqual if high_low.is_lt() => Some(false),
            C::Equal | C::NotEqual if high_low.is_lt() || low_high.is_gt() => {
                Some(relation == C::NotEqual)
            }
            C::Equal | C::NotEqual if high_low.is_eq() && low_high.is_eq() => {
                Some(relation == C::Equal)
            }
            _ => None,
        };
        if let Some(truth) = truth {
            return Ok(Some(Condition::Bool(truth)));
        }
    }
    let polynomial = match (a.polynomial(limits)?, b.polynomial(limits)?) {
        (Some(left), Some(right)) => Some(Condition::PolynomialCompare {
            left,
            relation,
            right,
        }),
        _ => None,
    };
    Ok(match (a.scalar, b.scalar) {
        (Some(Scalar::Local(value)), Some(Scalar::Constant(constant))) => {
            Some(Condition::Compare {
                value,
                relation,
                constant,
            })
        }
        (Some(Scalar::Constant(constant)), Some(Scalar::Local(value))) => {
            Some(Condition::Compare {
                value,
                relation: match relation {
                    C::Less => C::Greater,
                    C::LessEqual => C::GreaterEqual,
                    C::Greater => C::Less,
                    C::GreaterEqual => C::LessEqual,
                    other => other,
                },
                constant,
            })
        }
        (Some(Scalar::Constant(a)), Some(Scalar::Constant(b))) => {
            let order = limits.compare(&a, &b)?;
            Some(Condition::Bool(match relation {
                C::Equal => order.is_eq(),
                C::NotEqual => !order.is_eq(),
                C::Less => order.is_lt(),
                C::LessEqual => !order.is_gt(),
                C::Greater => order.is_gt(),
                C::GreaterEqual => !order.is_lt(),
            }))
        }
        _ if polynomial.is_some() => polynomial,
        _ => None,
    })
}

/// Declarations already verified when an upstream package base (such as sysroot)
/// was frozen. Downstream verification skips re-walking their bodies/initializers
/// while keeping their signatures and postconditions visible to downstream callers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VerifiedUpstream {
    pub packages: BTreeSet<u64>,
    pub functions: BTreeSet<nir::DeclarationId>,
    pub implementations: BTreeSet<nir::DeclarationId>,
    /// Verified upstream functions intentionally left deferred (not materialized
    /// into `Package::functions`) during reachable-only `check` compilation.
    pub deferred_functions: BTreeSet<nir::DeclarationId>,
}

impl VerifiedUpstream {
    pub fn is_empty(&self) -> bool {
        self.packages.is_empty()
            && self.functions.is_empty()
            && self.implementations.is_empty()
            && self.deferred_functions.is_empty()
    }
}

pub fn default_verification_jobs() -> usize {
    if let Ok(value) = std::env::var("LUNA_JOBS") {
        if let Ok(parsed) = value.trim().parse::<usize>() {
            return parsed.clamp(1, 64);
        }
    }
    std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, 32)
}

/// Mandatory source gate before interpreting or delivering machine arithmetic.
/// Reuses phase traversal so nested/default operations cannot escape detection.
pub fn validate_machine_operations(package: &nir::program::Package) -> Result<(), Error> {
    validate_machine_operations_incremental(package, &VerifiedUpstream::default())
}

/// Incremental version of [`validate_machine_operations`] that skips re-walking
/// already-verified upstream functions and implementation initializers while keeping
/// the full declaration catalog visible to downstream callers.
pub fn validate_machine_operations_incremental(
    package: &nir::program::Package,
    verified: &VerifiedUpstream,
) -> Result<(), Error> {
    validate_machine_operations_with_jobs(package, verified, default_verification_jobs())
}

/// Deterministic worker-count control for [`validate_machine_operations_incremental`].
pub fn validate_machine_operations_with_jobs(
    package: &nir::program::Package,
    verified: &VerifiedUpstream,
    jobs: usize,
) -> Result<(), Error> {
    let owners = if verified.is_empty() {
        nir::phases::machine_arithmetic_obligations(package)
    } else {
        nir::phases::machine_arithmetic_obligations_skipping(
            package,
            &verified.functions,
            &verified.implementations,
        )
    }
    .map_err(|e| Error {
        source: e.source,
        reason: Reason::Phase(e.message),
    })?;
    let filter = (!verified.is_empty()).then_some(verified);
    validate_machine_owners(package, &owners, None, filter, jobs.max(1))
}

/// Check a projected definition expression without installing it as a callable.
pub fn validate_definition_region(
    package: &nir::program::Package,
    region: &nir::program::DefinitionRegion,
) -> Result<(), Error> {
    validate_definition_region_with_declarations(package, &RegionDeclarations::new(), region)
}

pub fn validate_definition_region_with_declarations(
    package: &nir::program::Package,
    imports: &RegionDeclarations,
    region: &nir::program::DefinitionRegion,
) -> Result<(), Error> {
    validate_definition_region_with_declarations_with_jobs(
        package,
        imports,
        region,
        default_verification_jobs(),
    )
}

pub fn validate_definition_region_with_declarations_with_jobs(
    package: &nir::program::Package,
    imports: &RegionDeclarations,
    region: &nir::program::DefinitionRegion,
    jobs: usize,
) -> Result<(), Error> {
    let (owners, arithmetic) = nir::phases::inspect_definition_region_obligations(
        package, imports, region,
    )
    .map_err(|e| Error {
        source: e.source,
        reason: Reason::Phase(e.message),
    })?;
    validate_machine_owners(package, &owners, Some(imports), None, jobs.max(1))?;
    if arithmetic {
        validate_machine_instances(
            package,
            region,
            owners.parameter_domains(),
            Some(imports),
            None,
            &mut Limits::default(),
        )?;
    }
    Ok(())
}

/// Arithmetic obligations remain separate from the completed phase traversal.
/// The receipt owns the source association; callers cannot supply another
/// package or an incomplete set of arithmetic owners.
pub fn validate_machine_operations_checked(
    phase: &nir::phases::PhaseCheckedPackage<'_>,
) -> Result<(), Error> {
    validate_machine_operations_checked_incremental(phase, &VerifiedUpstream::default())
}

/// Incremental version of [`validate_machine_operations_checked`].
pub fn validate_machine_operations_checked_incremental(
    phase: &nir::phases::PhaseCheckedPackage<'_>,
    verified: &VerifiedUpstream,
) -> Result<(), Error> {
    validate_machine_operations_checked_with_jobs(phase, verified, default_verification_jobs())
}

/// Deterministic worker-count control for [`validate_machine_operations_checked_incremental`].
pub fn validate_machine_operations_checked_with_jobs(
    phase: &nir::phases::PhaseCheckedPackage<'_>,
    verified: &VerifiedUpstream,
    jobs: usize,
) -> Result<(), Error> {
    let filter = (!verified.is_empty()).then_some(verified);
    validate_machine_owners(
        phase.package(),
        phase.arithmetic_obligations(),
        None,
        filter,
        jobs.max(1),
    )
}

#[cfg(test)]
mod phase_evidence_tests;

#[cfg(test)]
mod scalar_observation_tests;

enum MachineWorkItem<'a> {
    Function(&'a Function),
    Initializer(
        &'a nir::program::Implementation,
        &'a nir::associated_initializers::AssociatedInitializer,
    ),
}

fn run_machine_work_item<'a>(
    package: &'a nir::program::Package,
    owners: &nir::phases::ArithmeticObligations,
    imports: Option<&'a RegionDeclarations>,
    item: &MachineWorkItem<'a>,
    cache: &mut MachineOwnerCache<'a>,
) -> Result<(), Error> {
    match *item {
        MachineWorkItem::Function(function) => validate_machine_instances(
            package,
            function,
            owners.parameter_domains(),
            imports,
            Some(cache),
            &mut Limits::default(),
        ),
        MachineWorkItem::Initializer(row, initializer) => {
            let mut limits = Limits::default();
            let body =
                finite_domains::Initializer::new(row, initializer.expression(), &mut limits)?;
            validate_machine_instances(
                package,
                &body,
                owners.parameter_domains(),
                imports,
                Some(cache),
                &mut limits,
            )
        }
    }
}

fn validate_machine_owners(
    package: &nir::program::Package,
    owners: &nir::phases::ArithmeticObligations,
    imports: Option<&RegionDeclarations>,
    verified: Option<&VerifiedUpstream>,
    jobs: usize,
) -> Result<(), Error> {
    let mut work = Vec::new();
    for function in package.functions.iter().chain(&package.quote_templates) {
        if !owners.functions().contains(&function.declaration) {
            continue;
        }
        if verified.is_some_and(|v| v.functions.contains(&function.declaration)) {
            continue;
        }
        work.push(MachineWorkItem::Function(function));
    }
    if !owners.initializers().is_empty() {
        for row in &package.implementations {
            if verified.is_some_and(|v| v.implementations.contains(&row.declaration)) {
                continue;
            }
            for (member, initializer) in owners.programs_for(row) {
                if owners.initializers().contains(&(row.declaration, *member)) {
                    work.push(MachineWorkItem::Initializer(row, initializer));
                }
            }
        }
    }
    if work.is_empty() {
        return Ok(());
    }

    let catalog = type_resolution::dispatch::BorrowedCatalog::new(package);
    if jobs <= 1 || work.len() < 4 {
        let mut cache = MachineOwnerCache::new(
            package,
            type_resolution::dispatch::DeclarationSource::Prepared(&catalog),
        );
        for item in &work {
            run_machine_work_item(package, owners, imports, item, &mut cache)?;
        }
        return Ok(());
    }

    let worker_count = jobs.min(work.len()).max(1);
    let next_index = std::sync::atomic::AtomicUsize::new(0);
    let earliest_error = std::sync::atomic::AtomicUsize::new(usize::MAX);
    let errors: Vec<std::sync::Mutex<Option<Error>>> = (0..work.len())
        .map(|_| std::sync::Mutex::new(None))
        .collect();
    let work_source = |item: &MachineWorkItem<'_>| match item {
        MachineWorkItem::Function(function) => function.source,
        MachineWorkItem::Initializer(_, initializer) => initializer.expression().source,
    };
    let fallback_source = work
        .first()
        .map(work_source)
        .unwrap_or(SourceRange { start: 0, end: 0 });
    let mut spawn_failure: Option<Error> = None;
    let mut join_failure: Option<Error> = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let builder = std::thread::Builder::new().stack_size(8 * 1024 * 1024);
            match builder.spawn_scoped(scope, || {
                let mut cache = MachineOwnerCache::new(
                    package,
                    type_resolution::dispatch::DeclarationSource::Prepared(&catalog),
                );
                loop {
                    let idx = next_index.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if idx >= work.len() {
                        break;
                    }
                    if idx > earliest_error.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    if let Err(err) =
                        run_machine_work_item(package, owners, imports, &work[idx], &mut cache)
                    {
                        match errors[idx].lock() {
                            Ok(mut guard) => *guard = Some(err),
                            Err(poisoned) => *poisoned.into_inner() = Some(err),
                        }
                        earliest_error.fetch_min(idx, std::sync::atomic::Ordering::Release);
                    }
                }
            }) {
                Ok(handle) => handles.push(handle),
                Err(_) if handles.is_empty() => {
                    spawn_failure = Some(Error {
                        source: fallback_source,
                        reason: Reason::Phase("failed to spawn verification worker thread"),
                    });
                    break;
                }
                Err(_) => break,
            }
        }
        for handle in handles {
            if handle.join().is_err() && join_failure.is_none() {
                join_failure = Some(Error {
                    source: fallback_source,
                    reason: Reason::Phase("verification worker thread failed"),
                });
            }
        }
    });
    if let Some(err) = spawn_failure {
        return Err(err);
    }
    for slot in errors {
        let recorded = match slot.into_inner() {
            Ok(recorded) => recorded,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(err) = recorded {
            return Err(err);
        }
    }
    if let Some(err) = join_failure {
        return Err(err);
    }
    Ok(())
}

fn validate_machine_instances<'a, B: finite_domains::MachineBody>(
    package: &'a nir::program::Package,
    body: &B,
    domains: &std::collections::BTreeMap<nir::DeclarationId, Term>,
    imports: Option<&'a RegionDeclarations>,
    mut cache: Option<&mut MachineOwnerCache<'a>>,
    limits: &mut Limits,
) -> Result<(), Error> {
    let Some(instances) = finite_domains::integer_instances(body, domains, limits)? else {
        return validate_machine_body(package, body, imports, cache);
    };
    for mut instance in instances {
        // An unspecified target is not the compiler host. A generic
        // platform case is portable only if its program obligations hold
        // at EVERY layout admitted by TargetData. These are private proof
        // copies; neither the source package target nor its literals change.
        let mut platform = false;
        if package.target.is_none() {
            nir::visit::program_expressions(
                instance.program(),
                &mut limits.arithmetic.steps,
                |expr, _| {
                    platform |= matches!(
                        expr.ty,
                        Term::Primitive(nir::Primitive::Usize | nir::Primitive::Isize)
                    );
                    Ok(())
                },
            )
            .map_err(|_| Error {
                source: instance.program().parts().source,
                reason: Reason::Unsupported,
            })?;
        }
        if platform {
            let mut proof_package = package.clone();
            for width in (8..=128).step_by(8) {
                let target_data = nir::target::TargetData::new(width).map_err(|_| Error {
                    source: instance.program().parts().source,
                    reason: Reason::InvalidSignature,
                })?;
                proof_package.target = Some(target_data);
                let mut proof = instance.clone();
                finite_domains::complete_literals(&mut proof, proof_package.target, limits)?;
                validate_machine_body(&proof_package, &proof, imports, None)?;
            }
        } else {
            finite_domains::complete_literals(&mut instance, package.target, limits)?;
            validate_machine_body(package, &instance, imports, cache.as_deref_mut())?;
        }
    }
    Ok(())
}

// Each universally checked body has the same bounded analysis budget as a
// monomorphic declaration. Type/layout enumeration is separately finite.
fn validate_machine_body<'a>(
    package: &'a nir::program::Package,
    body: &impl finite_domains::MachineBody,
    imports: Option<&'a RegionDeclarations>,
    mut cache: Option<&mut MachineOwnerCache<'a>>,
) -> Result<(), Error> {
    let program = body.program();
    for execution in std::iter::once(program).chain(program.default_bodies()) {
        analyze_impl(
            execution,
            body.requirements(),
            Some(package),
            cache.as_deref_mut(),
            imports,
            None,
            None,
            &mut Limits::default(),
            false,
        )?;
    }
    Ok(())
}

// Aggregate elements snapshot their values. Numeric source versions are not
// retained by copying; pointer values retain storage origins with frame tags.
impl Value {
    fn unknown(ty: &Term, limits: &mut Limits) -> Result<Self, Unknown> {
        Self::unknown_at(ty, limits, 0)
    }

    fn unknown_at(ty: &Term, limits: &mut Limits, depth: usize) -> Result<Self, Unknown> {
        limits.step(1)?;
        if depth >= 128 {
            return Err(Unknown::ConditionDepthLimit);
        }
        Ok(Self {
            unbounded_integer: *ty == Term::Primitive(nir::Primitive::Integer),
            range: domain(ty, limits)?,
            nominal_type: if matches!(
                ty,
                Term::ErrorResult { .. }
                    | Term::Optional(_)
                    | Term::Nominal { .. }
                    | Term::Record(_)
                    | Term::Tuple(_)
            ) {
                Some(std::sync::Arc::new(ty.clone()))
            } else {
                None
            },
            aggregate_kind: if matches!(ty, Term::Tuple(_)) {
                Some(AggregateKind::Tuple)
            } else if matches!(ty, Term::Record(_)) {
                Some(AggregateKind::AnonymousRecord)
            } else {
                None
            },
            fields: if let Term::Record(fields) = ty {
                let mut values = Vec::with_capacity(fields.len());
                for (_, field) in fields {
                    values.push(Self::unknown_at(field, limits, depth + 1)?);
                }
                Some(values)
            } else if let Term::Tuple(types) = ty {
                let mut values = Vec::with_capacity(types.len());
                for field in types {
                    values.push(Self::unknown_at(field, limits, depth + 1)?);
                }
                Some(values)
            } else {
                None
            },
            ..Self::default()
        })
    }

    fn forget_observations(&mut self, limits: &mut Limits) -> Result<bool, Unknown> {
        limits.step(1)?;
        self.pointer_target = None;
        self.pointer_origins = None;
        self.range = None;
        self.scalar = None;
        self.polynomial = None;
        self.condition = None;
        self.projection = None;
        self.evidence = None;
        if self.aggregate_kind == Some(AggregateKind::Tuple) {
            if let Some(fields) = &mut self.fields {
                for field in fields {
                    field.forget_observations(limits)?;
                }
            }
            return Ok(true);
        }
        self.fields = None;
        self.aggregate_kind = None;
        Ok(self.nominal_type.is_some() || self.unbounded_integer)
    }

    fn clear_evidence(&mut self, limits: &mut Limits) -> Result<(), Unknown> {
        limits.step(1)?;
        self.evidence = None;
        if let Some(fields) = &mut self.fields {
            for field in fields {
                field.clear_evidence(limits)?;
            }
        }
        Ok(())
    }

    fn copy_pointer_origins(
        &self,
        limits: &mut Limits,
    ) -> Result<Option<(u64, Vec<PointerOrigin>)>, Unknown> {
        if let Some((frame, targets)) = &self.pointer_origins {
            for target in targets {
                limits.step(target.path_len().saturating_add(1))?;
            }
            Ok(Some((*frame, targets.clone())))
        } else {
            Ok(self.copy_pointer_target(limits)?.map(|(frame, targets)| {
                (
                    frame,
                    targets.into_iter().map(PointerOrigin::Local).collect(),
                )
            }))
        }
    }

    fn snapshot(&self, limits: &mut Limits, depth: usize) -> Result<Self, Unknown> {
        struct Frame<'a> {
            partial: Value,
            children: &'a [Value],
            next: usize,
            built: Vec<Value>,
            depth: usize,
        }

        fn snapshot_leaf(
            node: &Value,
            limits: &mut Limits,
            depth: usize,
        ) -> Result<Value, Unknown> {
            limits.step(1)?;
            if depth >= 128 {
                return Err(Unknown::ConditionDepthLimit);
            }
            let pointer_target = node.copy_pointer_target(limits)?;
            let pointer_origins = node.copy_pointer_origins(limits)?;
            let range = match &node.range {
                Some(r) => Some(r.copy(limits)?),
                None => None,
            };
            let scalar = match &node.scalar {
                Some(Scalar::Constant(n)) => Some(Scalar::Constant(limits.integer(n)?)),
                _ => None,
            };
            let condition = match node.condition {
                Some(Condition::Bool(b)) => Some(Condition::Bool(b)),
                _ => None,
            };
            Ok(Value {
                unbounded_integer: node.unbounded_integer,
                pointer_target,
                pointer_origins,
                projection: None,
                immutable_projection: None,
                polynomial: None,
                evidence: node.evidence.clone(),
                range,
                scalar,
                condition,
                aggregate_kind: node.aggregate_kind,
                nominal_type: node.nominal_type.clone(),
                fields: None,
            })
        }

        let root = snapshot_leaf(self, limits, depth)?;
        let Some(children) = self.fields.as_deref() else {
            return Ok(root);
        };
        let mut stack = vec![Frame {
            partial: root,
            children,
            next: 0,
            built: Vec::with_capacity(children.len()),
            depth,
        }];
        while let Some(top) = stack.last_mut() {
            if let Some(child) = top.children.get(top.next) {
                top.next += 1;
                let child_depth = top.depth + 1;
                let leaf = snapshot_leaf(child, limits, child_depth)?;
                if let Some(grand_children) = child.fields.as_deref() {
                    stack.push(Frame {
                        partial: leaf,
                        children: grand_children,
                        next: 0,
                        built: Vec::with_capacity(grand_children.len()),
                        depth: child_depth,
                    });
                } else {
                    top.built.push(leaf);
                }
            } else {
                let Some(mut done) = stack.pop() else {
                    return Err(Unknown::ConditionDepthLimit);
                };
                done.partial.fields = Some(done.built);
                if let Some(parent) = stack.last_mut() {
                    parent.built.push(done.partial);
                } else {
                    return Ok(done.partial);
                }
            }
        }
        Err(Unknown::ConditionDepthLimit)
    }

    fn join(&self, other: &Self, limits: &mut Limits, depth: usize) -> Result<Self, Unknown> {
        struct Frame<'a> {
            partial: Value,
            left: &'a [Value],
            right: &'a [Value],
            next: usize,
            built: Vec<Value>,
            depth: usize,
        }

        fn join_node<'a>(
            left: &'a Value,
            right: &'a Value,
            limits: &mut Limits,
            depth: usize,
        ) -> Result<(Value, Option<(&'a [Value], &'a [Value])>), Unknown> {
            limits.step(1)?;
            if depth >= 128 {
                return Err(Unknown::ConditionDepthLimit);
            }
            for alias in [&left.immutable_projection, &right.immutable_projection] {
                if let Some((_, projection)) = alias {
                    limits.step(projection.path.fields.len().saturating_add(1))?;
                }
            }
            let pointer_target = {
                let l = left.copy_pointer_target(limits)?;
                let r = right.copy_pointer_target(limits)?;
                match (l, r) {
                    (Some((a, mut targets)), Some((b, other))) if a == b => {
                        for target in other {
                            insert_pointer_target(
                                &mut targets,
                                target,
                                &mut limits.arithmetic.steps,
                            )?;
                        }
                        Some((a, targets))
                    }
                    _ => None,
                }
            };
            let pointer_origins = match (
                left.copy_pointer_origins(limits)?,
                right.copy_pointer_origins(limits)?,
            ) {
                (Some((a, mut targets)), Some((b, others))) if a == b => {
                    for target in others {
                        insert_pointer_origin(&mut targets, target, limits)?;
                    }
                    Some((a, targets))
                }
                _ => None,
            };
            let range = match (&left.range, &right.range) {
                (Some(a), Some(b)) => Some(hull(a, b, limits)?),
                _ => None,
            };
            let same_shape = left.aggregate_kind == right.aggregate_kind
                && left.nominal_type == right.nominal_type;
            let value = Value {
                unbounded_integer: left.unbounded_integer && right.unbounded_integer,
                pointer_target,
                pointer_origins,
                projection: None,
                immutable_projection: if left.immutable_projection == right.immutable_projection {
                    left.immutable_projection.clone()
                } else {
                    None
                },
                polynomial: None,
                evidence: None,
                range,
                scalar: None,
                condition: match (&left.condition, &right.condition) {
                    (Some(Condition::Bool(a)), Some(Condition::Bool(b))) if a == b => {
                        Some(Condition::Bool(*a))
                    }
                    _ => None,
                },
                nominal_type: if left.nominal_type == right.nominal_type {
                    left.nominal_type.clone()
                } else {
                    None
                },
                aggregate_kind: if same_shape {
                    left.aggregate_kind
                } else {
                    None
                },
                fields: None,
            };
            let children = match (left.fields.as_deref(), right.fields.as_deref()) {
                (Some(a), Some(b)) if a.len() == b.len() && same_shape => Some((a, b)),
                _ => None,
            };
            Ok((value, children))
        }

        let (root, children) = join_node(self, other, limits, depth)?;
        let Some((left, right)) = children else {
            return Ok(root);
        };
        let mut stack = vec![Frame {
            partial: root,
            left,
            right,
            next: 0,
            built: Vec::with_capacity(left.len()),
            depth,
        }];
        while let Some(top) = stack.last_mut() {
            if top.next < top.left.len() {
                let index = top.next;
                top.next += 1;
                let child_depth = top.depth + 1;
                let (node, grand_children) =
                    join_node(&top.left[index], &top.right[index], limits, child_depth)?;
                if let Some((a, b)) = grand_children {
                    stack.push(Frame {
                        partial: node,
                        left: a,
                        right: b,
                        next: 0,
                        built: Vec::with_capacity(a.len()),
                        depth: child_depth,
                    });
                } else {
                    top.built.push(node);
                }
            } else {
                let Some(mut done) = stack.pop() else {
                    return Err(Unknown::ConditionDepthLimit);
                };
                done.partial.fields = Some(done.built);
                if let Some(parent) = stack.last_mut() {
                    parent.built.push(done.partial);
                } else {
                    return Ok(done.partial);
                }
            }
        }
        Err(Unknown::ConditionDepthLimit)
    }
}

fn insert_pointer_origin(
    targets: &mut Vec<PointerOrigin>,
    target: PointerOrigin,
    limits: &mut Limits,
) -> Result<(), Unknown> {
    for previous in targets.iter() {
        limits.step(previous.path_len().min(target.path_len()).saturating_add(1))?;
        let same = match (previous, &target) {
            (PointerOrigin::Local(a), PointerOrigin::Local(b)) => a == b,
            (PointerOrigin::External(a), PointerOrigin::External(b)) => {
                a.root_version == b.root_version && a.path == b.path
            }
            _ => false,
        };
        if same {
            return Ok(());
        }
    }
    targets.push(target);
    Ok(())
}

fn copy_aggregates(
    aggregates: &BTreeMap<PlaceId, Value>,
    limits: &mut Limits,
) -> Result<BTreeMap<PlaceId, Value>, Unknown> {
    let mut result = BTreeMap::new();
    for (place, value) in aggregates {
        limits.step(1)?;
        let mut snapshot = value.snapshot(limits, 0)?;
        if let Some((frame, projection)) = &value.immutable_projection {
            limits.step(projection.path.fields.len().saturating_add(1))?;
            snapshot.immutable_projection = Some((*frame, projection.clone()));
        }
        result.insert(*place, snapshot);
    }
    Ok(result)
}

fn bind_value(
    state: &mut State,
    local: LocalId,
    ty: &Term,
    value: Value,
    limits: &mut Limits,
) -> Result<(), Unknown> {
    bind_value_place(state, place(local), ty, value, limits)
}

fn bind_value_place(
    state: &mut State,
    root: PlaceId,
    ty: &Term,
    value: Value,
    limits: &mut Limits,
) -> Result<(), Unknown> {
    let mut snapshot = if value.fields.is_some()
        || value.aggregate_kind.is_some()
        || value.nominal_type.is_some()
        || value.pointer_target.is_some()
        || value.pointer_origins.is_some()
    {
        Some(value.snapshot(limits, 0)?)
    } else {
        None
    };
    if let Some(snapshot) = &mut snapshot {
        snapshot.clear_evidence(limits)?;
    }
    bind_place(state, root, ty, value.range, limits)?;
    if let Some(snapshot) = snapshot {
        state.aggregates.insert(root, snapshot);
    }
    Ok(())
}

impl State {
    fn join_aggregates(&mut self, other: &Self, limits: &mut Limits) -> Result<(), Unknown> {
        if !self.facts.is_reachable() {
            self.aggregates = copy_aggregates(&other.aggregates, limits)?;
            return Ok(());
        }
        if !other.facts.is_reachable() {
            return Ok(());
        }
        let mut aggregates = BTreeMap::new();
        for (place, left) in &self.aggregates {
            limits.step(1)?;
            if let Some(right) = other.aggregates.get(place) {
                aggregates.insert(*place, left.join(right, limits, 0)?);
            }
        }
        self.aggregates = aggregates;
        Ok(())
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(range-value (unbounded-integer {}) (pointer-target ",
            self.unbounded_integer
        )?;
        match &self.pointer_target {
            Some((frame, targets)) => {
                write!(f, "(frame {frame}) (targets")?;
                for target in targets {
                    write!(f, " {target}")?;
                }
                f.write_str(")")?;
            }
            None => f.write_str("unknown")?,
        }
        f.write_str(") (pointer-origins ")?;
        match &self.pointer_origins {
            Some((frame, targets)) => {
                write!(f, "(frame {frame}) (targets")?;
                for target in targets {
                    write!(f, " {target}")?;
                }
                f.write_str(")")?;
            }
            None => f.write_str("unknown")?,
        }
        f.write_str(") (range ")?;
        match &self.range {
            Some(r) => r.fmt(f)?,
            None => f.write_str("unknown")?,
        }
        f.write_str(") (origin ")?;
        match &self.scalar {
            Some(Scalar::Local(id)) => id.fmt(f)?,
            Some(Scalar::Constant(n)) => n.fmt(f)?,
            None => f.write_str("unknown")?,
        }
        f.write_str(") (condition ")?;
        match &self.condition {
            Some(q) => q.fmt(f)?,
            None => f.write_str("unknown")?,
        }
        f.write_str(") (aggregate-kind ")?;
        match &self.aggregate_kind {
            Some(kind) => kind.fmt(f)?,
            None => f.write_str("unknown")?,
        }
        f.write_str(") (nominal-type ")?;
        match &self.nominal_type {
            Some(ty) => ty.fmt(f)?,
            None => f.write_str("unknown")?,
        }
        f.write_str(") (polynomial ")?;
        match &self.polynomial {
            Some(p) => p.fmt(f)?,
            None => f.write_str("unknown")?,
        };
        f.write_str(") (projection ")?;
        match &self.projection {
            Some(p) => write!(f, "{p}")?,
            None => f.write_str("none")?,
        };
        f.write_str(") (immutable-projection ")?;
        match &self.immutable_projection {
            Some((frame, projection)) => write!(f, "(frame {frame}) {projection}")?,
            None => f.write_str("none")?,
        }
        f.write_str(") (fields")?;
        match &self.fields {
            Some(fields) => {
                for field in fields {
                    write!(f, " {field}")?;
                }
            }
            None => f.write_str(" unknown")?,
        }
        f.write_str("))")
    }
}

impl Value {
    fn set_pointer_origins(
        &mut self,
        frame: u64,
        origins: Vec<PointerOrigin>,
        limits: &mut Limits,
    ) -> Result<(), Unknown> {
        let mut local = Vec::new();
        let mut all_local = !origins.is_empty();
        for origin in &origins {
            limits.step(origin.path_len().saturating_add(1))?;
            match origin {
                PointerOrigin::Local(place) => local.push(place.clone()),
                PointerOrigin::External(_) => all_local = false,
            }
        }
        // Selective writes require the complete set, never a local subset of
        // a mixed result. Reads retain the full provenance in either case.
        self.pointer_target = all_local.then_some((frame, local));
        self.pointer_origins = Some((frame, origins));
        Ok(())
    }

    fn copy_pointer_target(
        &self,
        limits: &mut Limits,
    ) -> Result<Option<(u64, Vec<nir::program::Place>)>, Unknown> {
        if let Some((_, targets)) = &self.pointer_target {
            for target in targets {
                limits.step(target.fields.len().saturating_add(1))?;
            }
        }
        Ok(self.pointer_target.clone())
    }

    fn polynomial(&self, limits: &mut Limits) -> Result<Option<Polynomial>, Unknown> {
        if let Some(p) = &self.polynomial {
            return Ok(Some(p.copy(limits)?));
        }
        match &self.scalar {
            Some(Scalar::Local(id)) if self.range.is_some() || self.unbounded_integer => {
                Polynomial::variable(*id, limits).map(Some)
            }
            Some(Scalar::Constant(n)) => Polynomial::constant(limits.integer(n)?, limits).map(Some),
            _ => Ok(None),
        }
    }
}

fn combine_polynomials(
    a: &Value,
    b: &Value,
    op: IntegerOp,
    limits: &mut Limits,
) -> Result<Option<Polynomial>, Unknown> {
    let (Some(a), Some(b)) = (a.polynomial(limits)?, b.polynomial(limits)?) else {
        return Ok(None);
    };
    match match op {
        IntegerOp::Add => a.add(&b, limits),
        IntegerOp::Subtract => a.subtract(&b, limits),
        IntegerOp::Multiply => a.multiply(&b, limits),
        _ => return Ok(None),
    } {
        Ok(p) => Ok(Some(p)),
        Err(Unknown::DegreeLimit | Unknown::TermLimit) => Ok(None),
        Err(e) => Err(e),
    }
}

impl Walker<'_> {
    fn refine_polynomial(
        &mut self,
        expr: &Expr,
        value: &mut Value,
        state: &State,
    ) -> Result<(), Reason> {
        if !state.facts.is_reachable() {
            return Ok(());
        }
        let Some(p) = &value.polynomial else {
            return Ok(());
        };
        let enclosed =
            if let Some(primitive) = nir::program::machine_integer_type_in(expr, self.target()) {
                let (signed, width) = self
                    .integer_layout(primitive)
                    .ok_or(Reason::InvalidSignature)?;
                let target = Interval::machine(width as u16, signed, self.limits)?;
                p.enclosure_for_target(&target, &state.facts, self.limits)
            } else {
                p.enclosure(&state.facts, self.limits)
            };
        let range = match enclosed {
            Ok((range, _)) => range,
            Err(Unknown::MissingBound(_)) if state.facts.relation_is_current(p, self.limits)? => {
                // No finite enclosure is not loss of the expression identity.
                // It remains useful for exact program-contract substitution.
                return Ok(());
            }
            Err(
                Unknown::StaleValue(_)
                | Unknown::MissingBound(_)
                | Unknown::TermLimit
                | Unknown::InsufficientBounds,
            ) => {
                value.polynomial = None;
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        value.range = Some(match value.range.take() {
            None => range,
            Some(old) => {
                let (old_lower, old_upper) = old.into_bounds();
                let (lower, upper) = range.into_bounds();
                Interval::new(
                    if self.limits.compare(&old_lower, &lower)?.is_gt() {
                        old_lower
                    } else {
                        lower
                    },
                    if self.limits.compare(&old_upper, &upper)?.is_lt() {
                        old_upper
                    } else {
                        upper
                    },
                    self.limits,
                )?
            }
        });
        Ok(())
    }
}

// Export result and explicit entry-snapshot guarantees. Bare parameter names
// denote exit-state bindings and cannot stand for original caller arguments.
fn fixed_pointer_load_depth(
    mut pointer: &Expr,
    limits: &mut Limits,
) -> Result<Option<usize>, Unknown> {
    let mut loads = 0;
    for _ in 0..128 {
        limits.step(1)?;
        pointer = match &pointer.kind {
            K::Local(_) => return Ok(Some(loads)),
            K::Field { value, .. } | K::AnonymousField { value, .. } => value,
            K::PointerField { pointer, .. } | K::PointerAnonymousField { pointer, .. } => pointer,
            K::ReadPointer(pointer) => {
                loads += 1;
                pointer
            }
            _ => return Ok(None),
        };
    }
    Err(Unknown::ConditionDepthLimit)
}

fn owned_pointer_input_path(
    mut pointer: &Expr,
    limits: &mut Limits,
) -> Result<Vec<usize>, Unknown> {
    let mut fields = Vec::new();
    loop {
        limits.step(1)?;
        match &pointer.kind {
            K::PointerField { pointer: base, .. }
            | K::PointerAnonymousField { pointer: base, .. } => pointer = base,
            K::Field { value, index, .. } | K::AnonymousField { value, index, .. } => {
                fields.push(*index);
                pointer = value;
            }
            _ => {
                fields.reverse();
                return Ok(fields);
            }
        }
    }
}

fn external_read_path(
    mut pointer: &Expr,
    limits: &mut Limits,
) -> Result<Option<FieldPath>, Unknown> {
    let mut fields = Vec::new();
    loop {
        limits.step(1)?;
        match &pointer.kind {
            K::Local(address) => {
                fields.reverse();
                return Ok(Some(FieldPath {
                    root: place(*address),
                    fields: record_path(&fields),
                }));
            }
            K::PointerField {
                pointer: base,
                declaration,
                index,
            }
            | K::Field {
                value: base,
                declaration,
                index,
            } => {
                fields.push((nir::program::FieldOwner::Nominal(*declaration), *index));
                pointer = base;
            }
            K::PointerAnonymousField {
                pointer: base,
                index,
                ..
            }
            | K::AnonymousField {
                value: base, index, ..
            } => {
                fields.push((nir::program::FieldOwner::Anonymous, *index));
                pointer = base;
            }
            _ => return Ok(None),
        }
    }
}

// Resolve only already imported observations. In particular, traversing a
// pointer load must not invent a new ghost or evaluate a source expression.
fn observed_pointer_path(
    pointer: &Expr,
    reads: &BTreeMap<FieldPath, (Term, PlaceId)>,
    limits: &mut Limits,
    depth: usize,
) -> Result<Option<FieldPath>, Unknown> {
    limits.step(1)?;
    if depth >= 128 {
        return Err(Unknown::ConditionDepthLimit);
    }
    if let Some(path) = external_read_path(pointer, limits)? {
        return Ok(Some(path));
    }
    let (base, field) = match &pointer.kind {
        K::ReadPointer(base) => {
            let Some(path) = observed_pointer_path(base, reads, limits, depth + 1)? else {
                return Ok(None);
            };
            return Ok(reads.get(&path).and_then(|(ty, root)| {
                matches!(ty, Term::Pointer(_)).then(|| FieldPath {
                    root: *root,
                    fields: Vec::new(),
                })
            }));
        }
        K::PointerField {
            pointer,
            declaration,
            index,
        } => (pointer, (AggregateKind::Record(*declaration), *index)),
        K::PointerAnonymousField { pointer, index, .. } => {
            (pointer, (AggregateKind::AnonymousRecord, *index))
        }
        _ => return Ok(None),
    };
    let Some(mut path) = observed_pointer_path(base, reads, limits, depth + 1)? else {
        return Ok(None);
    };
    path.fields.push(field);
    Ok(Some(path))
}

fn exportable_postcondition(
    expr: &Expr,
    binding: Option<LocalId>,
    snapshots: &[nir::program::EntrySnapshot],
    reads: Option<&BTreeMap<FieldPath, (Term, PlaceId)>>,
    limits: &mut Limits,
) -> Result<bool, Unknown> {
    let mut work = vec![expr];
    while let Some(expr) = work.pop() {
        limits.step(1)?;
        match &expr.kind {
            K::ReadPointer(pointer) => {
                let Some(reads) = reads else {
                    return Ok(false);
                };
                let Some(path) = observed_pointer_path(pointer, reads, limits, 0)? else {
                    return Ok(false);
                };
                if !reads.contains_key(&path) {
                    return Ok(false);
                }
            }
            K::Local(id) if Some(*id) == binding || snapshots.iter().any(|s| s.binding == *id) => {}
            K::Literal(_) | K::OptionalAbsent | K::Unit => {}
            // The selected associated constant has the same identity in the
            // callee's result contract and the caller's observation frame.
            // Its initializer is not executed by proof export.
            K::AssociatedValue { .. } => {}
            K::ComptimeValue(value) => {
                if nir::comptime_values::validate(value, &expr.ty, &mut limits.arithmetic.steps)
                    .is_err()
                {
                    return Ok(false);
                }
            }
            K::Not(a)
            | K::IntegerNegate(a)
            | K::FloatNegate(a)
            | K::AnonymousField { value: a, .. }
            | K::Field { value: a, .. }
            | K::BitSlice { value: a, .. }
            | K::Snapshot(a)
            | K::TakeBits(a)
            | K::TextQuery { subject: a, .. }
            | K::IntegerRepresentation(a)
            | K::TryIntegerConvert(a)
            | K::PrimitiveConvert(a)
            | K::ComptimeIntegerConvert(a)
            | K::ComptimeFloatConvert(a)
            | K::SymbolName(a)
            | K::EnumName(a)
            | K::TypeKind { operand: a, .. }
            | K::TypeQualified { operand: a, .. }
            | K::TypeNotSized { operand: a }
            | K::TypeLayout { operand: a, .. }
            | K::NamedField { value: a, .. }
            | K::ConstructStruct { fields: a }
            | K::EnumVariantIndex(a)
            | K::BitConvert(a)
            | K::UnsafeScope(a)
            | K::AssertReachability { value: a, .. }
            | K::Discard(a) => work.push(a),
            K::IntegerBinary {
                left: a, right: b, ..
            }
            | K::FloatBinary {
                left: a, right: b, ..
            }
            | K::ScalarEqual(a, b)
            | K::TemplateEqual(a, b)
            | K::ScalarLess(a, b)
            | K::ScalarLessEqual(a, b)
            | K::ScalarGreater(a, b)
            | K::ScalarGreaterEqual(a, b)
            | K::BitEqual(a, b)
            | K::BitConcat(a, b)
            | K::And(a, b)
            | K::Or(a, b) => {
                work.push(a);
                work.push(b);
            }
            K::Tuple(fields) | K::Array(fields) => work.extend(fields),
            K::If {
                condition,
                then_branch,
                else_branch,
            } => {
                work.push(condition);
                work.push(then_branch);
                if let Some(otherwise) = else_branch {
                    work.push(otherwise);
                }
            }
            K::Block { statements, result } | K::CallPreparation { statements, result } => {
                work.extend(statements);
                if let Some(result) = result {
                    work.push(result);
                }
            }
            _ => return Ok(false),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod interval_observation_tests {
    use super::*;

    #[test]
    fn interval_observations_agree_with_all_concrete_pairs() {
        for lo_a in -2..=2 {
            for hi_a in lo_a..=2 {
                for lo_b in -2..=2 {
                    for hi_b in lo_b..=2 {
                        // Two singletons already use the polynomial path.
                        if lo_a == hi_a && lo_b == hi_b {
                            continue;
                        }
                        for relation in [
                            C::Equal,
                            C::NotEqual,
                            C::Less,
                            C::LessEqual,
                            C::Greater,
                            C::GreaterEqual,
                        ] {
                            let mut limits = Limits::default();
                            let value = |lo, hi, limits: &mut Limits| Value {
                                range: Some(
                                    Interval::new(
                                        Integer::from_i128(lo),
                                        Integer::from_i128(hi),
                                        limits,
                                    )
                                    .unwrap(),
                                ),
                                ..Value::default()
                            };
                            let a = value(lo_a, hi_a, &mut limits);
                            let b = value(lo_b, hi_b, &mut limits);
                            let decision = compare_values(a, b, relation, &mut limits).unwrap();
                            let observations = (lo_a..=hi_a)
                                .flat_map(|a| {
                                    (lo_b..=hi_b).map(move |b| match relation {
                                        C::Equal => a == b,
                                        C::NotEqual => a != b,
                                        C::Less => a < b,
                                        C::LessEqual => a <= b,
                                        C::Greater => a > b,
                                        C::GreaterEqual => a >= b,
                                    })
                                })
                                .collect::<Vec<_>>();
                            let expected = observations
                                .iter()
                                .all(|truth| *truth == observations[0])
                                .then_some(observations[0]);
                            let actual = match decision {
                                Some(Condition::Bool(truth)) => Some(truth),
                                None => None,
                                _ => panic!("unexpected symbolic identity"),
                            };
                            assert_eq!(
                                actual, expected,
                                "[{lo_a},{hi_a}] {relation:?} [{lo_b},{hi_b}]"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod memory_summary_cache_tests {
    use super::*;

    #[test]
    fn budget_failure_can_retry_and_completed_summary_is_reused() {
        let declaration = nir::DeclarationId {
            package: 0,
            local: 1,
        };
        let unit = || Expr {
            source: SourceRange { start: 0, end: 1 },
            ty: Term::Primitive(nir::Primitive::Void),
            kind: K::Unit,
        };
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(unit().ty),
        };
        let package = nir::program::Package {
            functions: vec![Function {
                interface: nir::program::FunctionDeclaration {
                    source: nir::program::SourceRange { start: 0, end: 0 },
                    phase: nir::program::FunctionPhase::Runtime,
                    inline: false,
                    pure: false,
                    is_unsafe: false,
                    preconditions: vec![],
                    postconditions: vec![],
                    outcomes: None,
                    result_reachability: vec![],
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: vec![],
                    entry_snapshots: vec![],
                    capabilities: vec![],
                    requirements: vec![],
                    type_parameters: vec![],
                    declaration,
                    name: "work".into(),
                    signature: signature.clone(),
                    parameters: vec![],
                    env_parameters: vec![],
                    defaults: vec![],
                },
                body: Expr {
                    kind: K::Block {
                        statements: (0..100).map(|_| unit()).collect(),
                        result: Some(Box::new(unit())),
                    },
                    ..unit()
                },
                runtime_deliveries: Default::default(),
            }]
            .into(),
            ..Default::default()
        };
        let callee = Expr {
            ty: signature,
            kind: K::Function(declaration),
            ..unit()
        };
        let mut limits = Limits::default();
        limits.arithmetic.steps = 200;
        let mut walker = Walker {
            addressed_locals: BTreeSet::new(),
            handler_unstable_locals: None,
            written_locals: BTreeSet::new(),
            type_context: crate::ptc::Context::with_scope(vec![]),
            input_frames: vec![],
            next_frame: 1,
            imports: None,
            memory_summaries: Default::default(),
            failed_memory_summaries: Default::default(),
            exit_contract: None,
            assuming_postcondition: false,
            next_field: 0,
            captured_values: BTreeMap::new(),
            associated_scalars: Vec::new(),
            limits: &mut limits,
            package: Some(&package),
            declaration_source: None,
            method_callees: Default::default(),
            associated_world: None,
            declarations: std::rc::Rc::new(crate::declarations::Metadata::new(Some(&package))),
            points: vec![],
            site_indices: BTreeMap::new(),
            collect_points: true,
            failure_source: None,
            closure_context: vec![],
            single_pass_exits: BTreeMap::new(),
            current_declaration: None,
            current_parameters: Vec::new(),
            current_decreases: Vec::new(),
            entry_decreases_places: Vec::new(),
            loop_contexts: BTreeMap::new(),
        };
        assert!(walker.call_summary(&callee).is_none());
        assert!(walker.limits.arithmetic.steps < 200);
        assert!(walker.memory_summaries.is_empty());

        // Retry the same instance with enough resources; partial fixed-point
        // state from the failed attempt must not stand in for its full body.
        walker.limits.arithmetic.steps = 100_000;
        let summary = walker.call_summary(&callee).expect("retry succeeds");
        assert!(summary.accesses.is_empty());
        assert_eq!(walker.memory_summaries.len(), 1);
        walker.limits.arithmetic.steps = 200;
        let cached = walker.call_summary(&callee).expect("completed cache hit");
        assert!(std::sync::Arc::ptr_eq(&summary, &cached));

        let incompatible = Expr {
            ty: Term::Function {
                parameters: vec![],
                result: Box::new(Term::Primitive(nir::Primitive::Bool)),
            },
            ..callee.clone()
        };
        assert!(walker.call_summary(&incompatible).is_none());
        assert!(walker.call_summary(&callee).is_some());
    }

    #[test]
    fn repeated_failed_summary_at_same_or_smaller_allowance_skips_recomputation() {
        let declaration = nir::DeclarationId {
            package: 0,
            local: 1,
        };
        let unit = || Expr {
            source: SourceRange { start: 0, end: 1 },
            ty: Term::Primitive(nir::Primitive::Void),
            kind: K::Unit,
        };
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(unit().ty),
        };
        let package = nir::program::Package {
            functions: vec![Function {
                interface: nir::program::FunctionDeclaration {
                    source: nir::program::SourceRange { start: 0, end: 0 },
                    phase: nir::program::FunctionPhase::Runtime,
                    inline: false,
                    pure: false,
                    is_unsafe: false,
                    preconditions: vec![],
                    postconditions: vec![],
                    outcomes: None,
                    result_reachability: vec![],
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: vec![],
                    entry_snapshots: vec![],
                    capabilities: vec![],
                    requirements: vec![],
                    type_parameters: vec![],
                    declaration,
                    name: "work".into(),
                    signature: signature.clone(),
                    parameters: vec![],
                    env_parameters: vec![],
                    defaults: vec![],
                },
                body: Expr {
                    kind: K::Block {
                        statements: (0..100).map(|_| unit()).collect(),
                        result: Some(Box::new(unit())),
                    },
                    ..unit()
                },
                runtime_deliveries: Default::default(),
            }]
            .into(),
            ..Default::default()
        };
        let callee = Expr {
            ty: signature,
            kind: K::Function(declaration),
            ..unit()
        };
        let mut limits = Limits::default();
        limits.arithmetic.steps = 200;
        let mut walker = Walker {
            addressed_locals: BTreeSet::new(),
            handler_unstable_locals: None,
            written_locals: BTreeSet::new(),
            type_context: crate::ptc::Context::with_scope(vec![]),
            input_frames: vec![],
            next_frame: 1,
            imports: None,
            memory_summaries: Default::default(),
            failed_memory_summaries: Default::default(),
            exit_contract: None,
            assuming_postcondition: false,
            next_field: 0,
            captured_values: BTreeMap::new(),
            associated_scalars: Vec::new(),
            limits: &mut limits,
            package: Some(&package),
            declaration_source: None,
            method_callees: Default::default(),
            associated_world: None,
            declarations: std::rc::Rc::new(crate::declarations::Metadata::new(Some(&package))),
            points: vec![],
            site_indices: BTreeMap::new(),
            collect_points: true,
            failure_source: None,
            closure_context: vec![],
            single_pass_exits: BTreeMap::new(),
            current_declaration: None,
            current_parameters: Vec::new(),
            current_decreases: Vec::new(),
            entry_decreases_places: Vec::new(),
            loop_contexts: BTreeMap::new(),
        };
        assert!(walker.call_summary(&callee).is_none());
        let first_cost = 200 - walker.limits.arithmetic.steps;
        assert!(first_cost > 20);

        walker.limits.arithmetic.steps = 200;
        assert!(walker.call_summary(&callee).is_none());
        let retry_cost = 200 - walker.limits.arithmetic.steps;
        assert!(
            retry_cost <= 5,
            "expected memoized failure to skip inference (first_cost={first_cost}, retry_cost={retry_cost})"
        );

        walker.limits.arithmetic.steps = 100_000;
        let summary = walker.call_summary(&callee).expect("larger budget retries");
        assert!(summary.accesses.is_empty());
    }

    #[test]
    fn caller_inference_caches_shared_helper_summaries_across_repeated_calls() {
        let helper_declaration = nir::DeclarationId {
            package: 0,
            local: 1,
        };
        let caller_declaration = nir::DeclarationId {
            package: 0,
            local: 2,
        };
        let unit = || Expr {
            source: SourceRange { start: 0, end: 1 },
            ty: Term::Primitive(nir::Primitive::Void),
            kind: K::Unit,
        };
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(unit().ty),
        };
        let function_decl = |declaration, name: &str| nir::program::FunctionDeclaration {
            source: nir::program::SourceRange { start: 0, end: 0 },
            phase: nir::program::FunctionPhase::Runtime,
            inline: false,
            pure: false,
            is_unsafe: false,
            preconditions: vec![],
            postconditions: vec![],
            outcomes: None,
            result_reachability: vec![],
            result_binding: None,
            result_type_binder: None,
            result_guarantees: vec![],
            entry_snapshots: vec![],
            capabilities: vec![],
            requirements: vec![],
            type_parameters: vec![],
            declaration,
            name: name.into(),
            signature: signature.clone(),
            parameters: vec![],
            env_parameters: vec![],
            defaults: vec![],
        };
        let helper_callee = Expr {
            ty: signature.clone(),
            kind: K::Function(helper_declaration),
            ..unit()
        };
        let call_helper = || Expr {
            ty: Term::Primitive(nir::Primitive::Void),
            kind: K::Call {
                callee: Box::new(helper_callee.clone()),
                arguments: vec![],
                env_arguments: vec![],
                parameter_bindings: vec![],
            },
            ..unit()
        };
        let caller_callee = Expr {
            ty: signature.clone(),
            kind: K::Function(caller_declaration),
            ..unit()
        };
        let package = nir::program::Package {
            functions: vec![
                Function {
                    interface: function_decl(helper_declaration, "helper"),
                    body: Expr {
                        kind: K::Block {
                            statements: (0..100).map(|_| unit()).collect(),
                            result: Some(Box::new(unit())),
                        },
                        ..unit()
                    },
                    runtime_deliveries: Default::default(),
                },
                Function {
                    interface: function_decl(caller_declaration, "caller"),
                    body: Expr {
                        kind: K::Block {
                            statements: vec![call_helper(), call_helper()],
                            result: Some(Box::new(unit())),
                        },
                        ..unit()
                    },
                    runtime_deliveries: Default::default(),
                },
            ]
            .into(),
            ..Default::default()
        };
        let mut limits = Limits::default();
        limits.arithmetic.steps = 100_000;
        let mut walker = Walker {
            addressed_locals: BTreeSet::new(),
            handler_unstable_locals: None,
            written_locals: BTreeSet::new(),
            type_context: crate::ptc::Context::with_scope(vec![]),
            input_frames: vec![],
            next_frame: 1,
            imports: None,
            memory_summaries: Default::default(),
            failed_memory_summaries: Default::default(),
            exit_contract: None,
            assuming_postcondition: false,
            next_field: 0,
            captured_values: BTreeMap::new(),
            associated_scalars: Vec::new(),
            limits: &mut limits,
            package: Some(&package),
            declaration_source: None,
            method_callees: Default::default(),
            associated_world: None,
            declarations: std::rc::Rc::new(crate::declarations::Metadata::new(Some(&package))),
            points: vec![],
            site_indices: BTreeMap::new(),
            collect_points: true,
            failure_source: None,
            closure_context: vec![],
            single_pass_exits: BTreeMap::new(),
            current_declaration: None,
            current_parameters: Vec::new(),
            current_decreases: Vec::new(),
            entry_decreases_places: Vec::new(),
            loop_contexts: BTreeMap::new(),
        };
        let caller_summary = walker
            .call_summary(&caller_callee)
            .expect("caller summary succeeds");
        assert!(caller_summary.accesses.is_empty());
        assert_eq!(walker.memory_summaries.len(), 2);

        // With too little fuel to re-infer `helper`, calling `call_summary(&helper_callee)`
        // must hit the cache populated while analyzing `caller`.
        walker.limits.arithmetic.steps = 200;
        let helper_summary = walker
            .call_summary(&helper_callee)
            .expect("shared helper cached from caller inference");
        assert!(helper_summary.accesses.is_empty());
    }
}

fn invariant_slot_targets(
    source: &nir::program::Place,
    state: &State,
    changed: &ChangedPlaces,
    fuel: &mut usize,
) -> Option<Vec<nir::program::Place>> {
    invariant_storage_unchanged(source, changed, true, fuel)?;
    let mut value = state.aggregates.get(&place(source.root))?;
    for (owner, index) in &source.fields {
        *fuel = fuel.checked_sub(1)?;
        if !storage_owner_matches(value, *owner) {
            return None;
        }
        value = value.fields.as_ref()?.get(*index)?;
    }
    let (frame, targets) = value.pointer_target.as_ref()?;
    if *frame != state.frame || targets.is_empty() {
        return None;
    }
    for target in targets {
        *fuel = fuel.checked_sub(target.fields.len().saturating_add(1))?;
    }
    Some(targets.clone())
}

// These projections consume only stored facts; they never synthesize a tag or
// reinterpret one variant's physical payload as another variant's value.
fn snapshot_fields<'a>(
    mut value: &'a Value,
    fields: &[(nir::program::FieldOwner, usize)],
    limits: &mut Limits,
) -> Result<Option<&'a Value>, Reason> {
    for (owner, index) in fields {
        limits.step(1)?;
        if !snapshot_owner_matches(value, *owner) {
            return Ok(None);
        }
        let Some(next) = value.fields.as_ref().and_then(|fields| fields.get(*index)) else {
            return Ok(None);
        };
        value = next;
    }
    Ok(Some(value))
}

fn snapshot_indices<'a>(
    mut value: &'a Value,
    fields: &[usize],
    limits: &mut Limits,
) -> Result<Option<&'a Value>, Reason> {
    for index in fields {
        limits.step(1)?;
        let Some(next) = value.fields.as_ref().and_then(|fields| fields.get(*index)) else {
            return Ok(None);
        };
        value = next;
    }
    Ok(Some(value))
}

#[cfg(test)]
mod conditional_origin_tests {
    use super::*;

    #[test]
    fn conditional_results_follow_current_tags_and_forget_invalidated_snapshots() {
        let mut limits = Limits::default();
        let mut walker = Walker {
            addressed_locals: BTreeSet::new(),
            handler_unstable_locals: None,
            written_locals: BTreeSet::new(),
            type_context: crate::ptc::Context::with_scope(vec![]),
            input_frames: vec![],
            next_frame: 1,
            imports: None,
            memory_summaries: Default::default(),
            failed_memory_summaries: Default::default(),
            exit_contract: None,
            assuming_postcondition: false,
            next_field: 0,
            captured_values: BTreeMap::new(),
            associated_scalars: vec![],
            limits: &mut limits,
            package: None,
            declaration_source: None,
            method_callees: Default::default(),
            associated_world: None,
            declarations: std::rc::Rc::new(crate::declarations::Metadata::new(None)),
            points: vec![],
            site_indices: BTreeMap::new(),
            collect_points: true,
            failure_source: None,
            closure_context: vec![],
            single_pass_exits: BTreeMap::new(),
            current_declaration: None,
            current_parameters: Vec::new(),
            current_decreases: Vec::new(),
            entry_decreases_places: Vec::new(),
            loop_contexts: BTreeMap::new(),
        };
        let declaration = nir::DeclarationId {
            package: 0,
            local: 1,
        };
        let root = LocalId { owner: 0, index: 1 };
        let output = nir::program::Place {
            root: LocalId { owner: 0, index: 2 },
            fields: vec![],
        };
        let input = PointerOrigin::Local(nir::program::Place {
            root,
            fields: vec![],
        });
        let target = super::super::memory::ParameterPlace {
            parameter: 0,
            input_fields: vec![],
            through: vec![vec![(nir::program::FieldOwner::Nominal(declaration), 0)]],
            fields: vec![],
            conditions: BTreeMap::from([(0, vec![(vec![], 1)])]),
        };
        let mut state = State {
            target: None,
            frame: 0,
            facts: Facts::default(),
            domains: BTreeMap::new(),
            aggregates: BTreeMap::new(),
            paths: BTreeMap::new(),
            frozen: BTreeMap::new(),
            reads: BTreeMap::new(),
            read_aliases: BTreeMap::new(),
        };
        let snapshot = |tag, frame| Value {
            aggregate_kind: Some(AggregateKind::Variant(declaration, tag)),
            fields: Some(vec![Value {
                pointer_target: Some((frame, vec![output.clone()])),
                ..Value::default()
            }]),
            ..Value::default()
        };
        state
            .aggregates
            .insert(place(root), snapshot(1, state.frame));
        let arguments = BTreeMap::from([((0, vec![]), vec![input.clone()])]);
        let targets = BTreeSet::from([target.clone()]);
        let resolve = |walker: &mut Walker<'_>, state: &mut State| {
            walker.summary_pointer_origins(&[], false, false, Some(&targets), &arguments, state)
        };
        let found = resolve(&mut walker, &mut state).unwrap().unwrap();
        assert!(matches!(found.as_slice(), [PointerOrigin::Local(actual)] if *actual == output));
        state
            .aggregates
            .insert(place(root), snapshot(0, state.frame));
        assert!(resolve(&mut walker, &mut state).unwrap().is_none());
        state.aggregates.insert(place(root), Value::default());
        assert!(resolve(&mut walker, &mut state).unwrap().is_none());
        state
            .aggregates
            .insert(place(root), snapshot(1, state.frame + 1));
        assert!(resolve(&mut walker, &mut state).unwrap().is_none());
        state.aggregates.clear();
        assert!(resolve(&mut walker, &mut state).unwrap().is_none());
        state
            .aggregates
            .insert(place(root), snapshot(1, state.frame));
        let write = super::super::memory::Access {
            target: target.clone(),
            write: true,
            read_value: false,
            ty: Term::Primitive(nir::Primitive::Bool),
        };
        assert!(
            walker
                .summary_pointer_origins(
                    &[write.clone()],
                    false,
                    false,
                    Some(&targets),
                    &arguments,
                    &mut state
                )
                .unwrap()
                .is_none()
        );
        assert!(
            walker
                .summary_pointer_origins(&[], true, true, Some(&targets), &arguments, &mut state)
                .unwrap()
                .is_none()
        );
        let preserved = walker
            .summary_pointer_origins(
                &[write],
                false,
                true,
                Some(&targets),
                &arguments,
                &mut state,
            )
            .unwrap()
            .unwrap();
        assert!(
            matches!(preserved.as_slice(), [PointerOrigin::Local(actual)] if *actual == output)
        );
        // The second guard belongs to the loaded root, not the initial enum.
        let final_place = nir::program::Place {
            root: LocalId { owner: 0, index: 3 },
            fields: vec![],
        };
        let mut nested = target.clone();
        nested.through.push(target.through[0].clone());
        nested.conditions.insert(1, vec![(vec![], 0)]);
        state.aggregates.insert(
            place(output.root),
            Value {
                aggregate_kind: Some(AggregateKind::Variant(declaration, 0)),
                fields: Some(vec![Value {
                    pointer_target: Some((state.frame, vec![final_place.clone()])),
                    ..Value::default()
                }]),
                ..Value::default()
            },
        );
        let found = walker
            .conditional_pointer_origins(&nested, &[input.clone()], &state)
            .unwrap()
            .unwrap();
        assert!(
            matches!(found.as_slice(), [PointerOrigin::Local(actual)] if *actual == final_place)
        );
        state
            .aggregates
            .get_mut(&place(output.root))
            .unwrap()
            .aggregate_kind = Some(AggregateKind::Variant(declaration, 1));
        assert!(
            walker
                .conditional_pointer_origins(&nested, &[input.clone()], &state)
                .unwrap()
                .unwrap()
                .is_empty()
        );
        let base = nir::program::Place {
            root,
            fields: vec![],
        };
        let mut fuel = 100_000;
        let stable = invariant_conditional_targets(
            &target,
            &[base.clone()],
            &state,
            &BTreeSet::new(),
            &mut fuel,
        )
        .unwrap();
        assert_eq!(stable, vec![output.clone()]);
        // Writes through the result affect values, not the source slot/tag.
        let destination_write = BTreeSet::from([(output.root, vec![])]);
        assert!(
            invariant_conditional_targets(
                &target,
                &[base.clone()],
                &state,
                &destination_write,
                &mut fuel
            )
            .is_some()
        );
        let owner_write = BTreeSet::from([(root, vec![])]);
        assert!(
            invariant_conditional_targets(
                &target,
                &[base.clone()],
                &state,
                &owner_write,
                &mut fuel
            )
            .is_none()
        );
        // In the two-load path the same location is an intermediate slot,
        // so changing it invalidates the address computation.
        assert!(
            invariant_conditional_targets(
                &nested,
                &[base.clone()],
                &state,
                &destination_write,
                &mut fuel
            )
            .is_none()
        );
        assert!(
            invariant_conditional_targets(&target, &[base], &state, &BTreeSet::new(), &mut 0)
                .is_none()
        );
        // A write to another payload field changes neither the tag nor
        // the pointer slot used to find the destination.
        state
            .aggregates
            .get_mut(&place(root))
            .unwrap()
            .fields
            .as_mut()
            .unwrap()
            .push(Value::default());
        let sibling = BTreeSet::from([(
            root,
            vec![(nir::program::FieldOwner::Nominal(declaration), 1)],
        )]);
        assert!(
            invariant_conditional_targets(
                &target,
                &[nir::program::Place {
                    root,
                    fields: vec![]
                }],
                &state,
                &sibling,
                &mut fuel
            )
            .is_some()
        );
        let slot_write = BTreeSet::from([(root, target.through[0].clone())]);
        assert!(
            invariant_conditional_targets(
                &target,
                &[nir::program::Place {
                    root,
                    fields: vec![]
                }],
                &state,
                &slot_write,
                &mut fuel
            )
            .is_none()
        );
        let mut invalid = target;
        invalid.conditions.insert(2, vec![(vec![], 1)]);
        assert!(
            walker
                .conditional_pointer_origins(&invalid, &[input], &state)
                .unwrap()
                .is_none()
        );
        walker.limits.arithmetic.steps = 0;
        assert!(resolve(&mut walker, &mut state).is_err());
    }
}

// A conditional loop path may use only tags and pointer slots that survive
// every possible loop write. The final destination itself need not be stable.
fn invariant_conditional_targets(
    target: &super::memory::ParameterPlace,
    bases: &[nir::program::Place],
    state: &State,
    changed: &ChangedPlaces,
    fuel: &mut usize,
) -> Option<Vec<nir::program::Place>> {
    *fuel = fuel.checked_sub(target.conditions.len().saturating_add(1))?;
    if target
        .conditions
        .keys()
        .any(|stage| *stage > target.through.len())
    {
        return None;
    }
    for base in bases {
        *fuel = fuel.checked_sub(base.fields.len().saturating_add(1))?;
    }
    let mut current = bases.to_vec();
    for stage in 0..=target.through.len() {
        let mut next = Vec::new();
        for mut base in current {
            *fuel = fuel.checked_sub(1)?;
            // With no remaining load or guard, this is an address, not a
            // dependence on the destination's stored value.
            if stage == target.through.len() && !target.conditions.contains_key(&stage) {
                *fuel = fuel.checked_sub(target.fields.len())?;
                base.fields.extend_from_slice(&target.fields);
                insert_pointer_target(&mut next, base, fuel).ok()?;
                continue;
            }
            let mut value = state.aggregates.get(&place(base.root))?;
            for (owner, index) in &base.fields {
                *fuel = fuel.checked_sub(1)?;
                if !snapshot_owner_matches(value, *owner) {
                    return None;
                }
                value = value.fields.as_ref()?.get(*index)?;
            }
            let mut active = true;
            if let Some(guards) = target.conditions.get(&stage) {
                for (fields, expected) in guards {
                    *fuel = fuel.checked_sub(fields.len().saturating_add(1))?;
                    *fuel = fuel.checked_sub(base.fields.len().saturating_add(1))?;
                    let mut container = base.clone();
                    let mut guarded = value;
                    for index in fields {
                        let owner = match guarded.aggregate_kind? {
                            AggregateKind::Record(id) | AggregateKind::Variant(id, _) => {
                                nir::program::FieldOwner::Nominal(id)
                            }
                            AggregateKind::AnonymousRecord | AggregateKind::Tuple => {
                                nir::program::FieldOwner::Anonymous
                            }
                            AggregateKind::EnumTag(_)
                            | AggregateKind::Optional(_)
                            | AggregateKind::OptionalTag
                            | AggregateKind::ErrorResult(_)
                            | AggregateKind::ErrorTag => return None,
                        };
                        container.fields.push((owner, *index));
                        guarded = guarded.fields.as_ref()?.get(*index)?;
                    }
                    // A payload-field write cannot change this container's
                    // tag. Replacing the container or an ancestor can.
                    invariant_storage_unchanged(&container, changed, false, fuel)?;
                    match guarded.aggregate_kind {
                        Some(AggregateKind::Variant(_, tag)) if tag == *expected => {}
                        Some(AggregateKind::Variant(_, _)) => {
                            active = false;
                            break;
                        }
                        _ => return None,
                    }
                }
            }
            if !active {
                continue;
            }
            if stage == target.through.len() {
                *fuel = fuel.checked_sub(target.fields.len())?;
                base.fields.extend_from_slice(&target.fields);
                insert_pointer_target(&mut next, base, fuel).ok()?;
            } else {
                *fuel = fuel.checked_sub(
                    base.fields
                        .len()
                        .saturating_add(target.through[stage].len())
                        .saturating_add(1),
                )?;
                let mut slot = base.clone();
                slot.fields.extend_from_slice(&target.through[stage]);
                invariant_storage_unchanged(&slot, changed, true, fuel)?;
                for (owner, index) in &target.through[stage] {
                    *fuel = fuel.checked_sub(1)?;
                    if !snapshot_owner_matches(value, *owner) {
                        return None;
                    }
                    value = value.fields.as_ref()?.get(*index)?;
                }
                let (frame, targets) = value.pointer_target.as_ref()?;
                if *frame != state.frame || targets.is_empty() {
                    return None;
                }
                for target in targets {
                    *fuel = fuel.checked_sub(target.fields.len().saturating_add(1))?;
                    insert_pointer_target(&mut next, target.clone(), fuel).ok()?;
                }
            }
        }
        current = next;
    }
    Some(current)
}

fn snapshot_owner_matches(value: &Value, owner: nir::program::FieldOwner) -> bool {
    match (owner, value.aggregate_kind) {
        (nir::program::FieldOwner::Anonymous, Some(AggregateKind::Tuple)) => true,
        (nir::program::FieldOwner::Nominal(expected), Some(AggregateKind::Variant(actual, _))) => {
            expected == actual
        }
        _ => value.aggregate_kind == Some(field_owner_kind(owner)),
    }
}

fn invariant_storage_unchanged(
    source: &nir::program::Place,
    changed: &ChangedPlaces,
    descendants_matter: bool,
    fuel: &mut usize,
) -> Option<()> {
    for (root, fields) in changed {
        *fuel = fuel.checked_sub(
            fields
                .len()
                .saturating_add(source.fields.len())
                .saturating_add(1),
        )?;
        if *root == source.root
            && (source.fields.starts_with(fields)
                || (descendants_matter && fields.starts_with(&source.fields)))
        {
            return None;
        }
    }
    Some(())
}

#[cfg(test)]
mod tuple_storage_tests {
    use super::*;

    #[test]
    fn tuple_pointer_reads_writes_keep_paths_and_opaque_identity() {
        let head = nir::DeclarationId {
            package: 0,
            local: 99,
        };
        let domain = Term::NormalForm {
            head: nir::DeclarationId {
                package: 0,
                local: 101,
            },
            sort: nir::Sort::Type,
            arguments: vec![Term::Primitive(nir::Primitive::Type)],
        };
        let frozen = |fields| Term::NominalValue {
            ty: Box::new(domain.clone()),
            variant: None,
            fields,
        };
        let package = nir::program::Package {
            normal_forms: vec![nir::normal_forms::Head {
                collector: None,
                role: nir::normal_forms::Role::Tuple,
                declaration: head,
                parameters: vec![nir::normal_forms::Parameter {
                    declaration: nir::DeclarationId {
                        package: 0,
                        local: 102,
                    },
                    binding: LocalId {
                        owner: 99,
                        index: 0,
                    },
                    kind: nir::normal_forms::Kind::Value,
                    ty: domain.clone(),
                }],
                requirements: vec![],
            }]
            .into(),
            ..Default::default()
        };
        let byte = Term::Primitive(nir::Primitive::U8);
        let fields = vec![
            byte.clone(),
            Term::Tuple(vec![Term::Pointer(Box::new(byte.clone()))]),
        ];
        for ty in [
            Term::Tuple(fields.clone()),
            Term::NormalForm {
                head,
                sort: nir::Sort::Type,
                arguments: vec![frozen(fields.clone())],
            },
        ] {
            let mut limits = Limits::default();
            let mut walker = Walker {
                addressed_locals: BTreeSet::new(),
                handler_unstable_locals: None,
                written_locals: BTreeSet::new(),
                type_context: crate::ptc::Context::with_scope(vec![]),
                input_frames: vec![],
                next_frame: 1,
                imports: None,
                memory_summaries: Default::default(),
                failed_memory_summaries: Default::default(),
                exit_contract: None,
                assuming_postcondition: false,
                next_field: 0,
                captured_values: BTreeMap::new(),
                associated_scalars: vec![],
                limits: &mut limits,
                package: Some(&package),
                declaration_source: None,
                method_callees: Default::default(),
                associated_world: None,
                declarations: std::rc::Rc::new(crate::declarations::Metadata::new(Some(&package))),
                points: vec![],
                site_indices: BTreeMap::new(),
                collect_points: true,
                failure_source: None,
                closure_context: vec![],
                single_pass_exits: BTreeMap::new(),
                current_declaration: None,
                current_parameters: Vec::new(),
                current_decreases: Vec::new(),
                entry_decreases_places: Vec::new(),
                loop_contexts: BTreeMap::new(),
            };
            let opaque = Term::NormalForm {
                head: nir::DeclarationId {
                    package: 0,
                    local: 100,
                },
                sort: nir::Sort::Type,
                arguments: vec![frozen(fields.clone())],
            };
            assert!(
                walker
                    .place_fields(&opaque, nir::program::FieldOwner::Anonymous)
                    .is_err()
            );
            let mut state = State {
                target: None,
                frame: 0,
                facts: Facts::default(),
                domains: BTreeMap::new(),
                aggregates: BTreeMap::new(),
                paths: BTreeMap::new(),
                frozen: BTreeMap::new(),
                reads: BTreeMap::new(),
                read_aliases: BTreeMap::new(),
            };
            let closed_fields = vec![byte.clone(), Term::Primitive(nir::Primitive::Bool)];
            let closed_ty = if matches!(ty, Term::NormalForm { .. }) {
                Term::NormalForm {
                    head,
                    sort: nir::Sort::Type,
                    arguments: vec![frozen(closed_fields)],
                }
            } else {
                Term::Tuple(closed_fields)
            };
            let closed =
                Term::TupleValue(vec![Term::Integer(Integer::from_u128(7)), Term::Bool(true)]);
            let source = SourceRange { start: 0, end: 1 };
            let completed = walker
                .completed_aggregate_value(&closed, &closed_ty, source, &mut state, 0)
                .unwrap();
            assert_eq!(completed.nominal_type.as_deref(), Some(&closed_ty));
            let values = completed.fields.unwrap();
            assert_eq!(
                values[0].range.as_ref().unwrap().upper(),
                &Integer::from_u128(7)
            );
            assert!(matches!(values[1].condition, Some(Condition::Bool(true))));
            for malformed in [
                Term::TupleValue(vec![]),
                Term::TupleValue(vec![
                    Term::Integer(Integer::from_u128(256)),
                    Term::Bool(true),
                ]),
                Term::TupleValue(vec![Term::Bool(true), Term::Bool(true)]),
            ] {
                assert!(
                    walker
                        .completed_aggregate_value(&malformed, &closed_ty, source, &mut state, 0)
                        .is_err()
                );
            }
            assert!(
                walker
                    .completed_aggregate_value(&closed, &closed_ty, source, &mut state, 128)
                    .is_err()
            );
            let mixed_ty = Term::Tuple(vec![byte.clone(), Term::Primitive(nir::Primitive::Type)]);
            let mixed = Term::TupleValue(vec![
                Term::Integer(Integer::from_u128(11)),
                Term::Primitive(nir::Primitive::Bool),
            ]);
            let mixed_value = walker
                .completed_aggregate_value(&mixed, &mixed_ty, source, &mut state, 0)
                .unwrap();
            assert_eq!(
                mixed_value.fields.as_ref().unwrap()[0]
                    .range
                    .as_ref()
                    .unwrap()
                    .upper(),
                &Integer::from_u128(11)
            );
            assert!(mixed_value.fields.as_ref().unwrap()[1].range.is_none());
            let record_ty = Term::Record(vec![
                ("count".into(), byte.clone()),
                ("flag".into(), Term::Primitive(nir::Primitive::Bool)),
            ]);
            let record = Term::RecordValue(vec![
                ("count".into(), Term::Integer(Integer::from_u128(13))),
                ("flag".into(), Term::Bool(true)),
            ]);
            let record_value = walker
                .completed_aggregate_value(&record, &record_ty, source, &mut state, 0)
                .unwrap();
            assert!(matches!(
                record_value.aggregate_kind,
                Some(AggregateKind::AnonymousRecord)
            ));
            assert_eq!(
                record_value.fields.as_ref().unwrap()[0]
                    .range
                    .as_ref()
                    .unwrap()
                    .upper(),
                &Integer::from_u128(13)
            );
            for malformed in [
                Term::RecordValue(vec![]),
                Term::RecordValue(vec![
                    ("wrong".into(), Term::Integer(Integer::from_u128(13))),
                    ("flag".into(), Term::Bool(true)),
                ]),
                Term::RecordValue(vec![
                    ("flag".into(), Term::Bool(true)),
                    ("count".into(), Term::Integer(Integer::from_u128(13))),
                ]),
            ] {
                assert!(
                    walker
                        .completed_aggregate_value(&malformed, &record_ty, source, &mut state, 0)
                        .is_err()
                );
            }
            let root = LocalId { owner: 0, index: 0 };
            let scalar = nir::program::Place {
                root,
                fields: vec![(nir::program::FieldOwner::Anonymous, 0)],
            };
            let slot = nir::program::Place {
                root,
                fields: vec![
                    (nir::program::FieldOwner::Anonymous, 1),
                    (nir::program::FieldOwner::Anonymous, 0),
                ],
            };
            let destination = nir::program::Place {
                root: LocalId { owner: 0, index: 2 },
                fields: vec![],
            };
            let mut value = walker.unknown_value(&ty).unwrap();
            value.fields.as_mut().unwrap()[0].range = Some(
                Interval::new(Integer::from_u128(7), Integer::from_u128(7), walker.limits).unwrap(),
            );
            state.aggregates.insert(place(root), value);
            state.facts.invalidate(place(root)).unwrap();
            {
                let mut aliases = state.fork(walker.limits).unwrap();
                aliases.frozen.insert(place(root), ty.clone());
                let alias = LocalId {
                    owner: 0,
                    index: 90,
                };
                let unknown = walker.unknown_value(&ty).unwrap();
                bind_value(&mut aliases, alias, &ty, unknown, walker.limits).unwrap();
                let projection = Projection {
                    root_version: aliases.facts.value(place(root)).unwrap(),
                    path: FieldPath {
                        root: place(root),
                        fields: vec![],
                    },
                };
                let stored = aliases.aggregates.get_mut(&place(alias)).unwrap();
                stored.immutable_projection = Some((aliases.frame, projection));
                assert!(stored.to_string().contains("(immutable-projection (frame"));
                assert!(
                    stored
                        .snapshot(walker.limits, 0)
                        .unwrap()
                        .immutable_projection
                        .is_none()
                );
                let mut branch = aliases.fork(walker.limits).unwrap();
                assert_eq!(
                    walker
                        .local_value(&branch, alias)
                        .unwrap()
                        .projection
                        .unwrap()
                        .path
                        .root,
                    place(root)
                );
                branch.frame += 1;
                assert_eq!(
                    walker
                        .local_value(&branch, alias)
                        .unwrap()
                        .projection
                        .unwrap()
                        .path
                        .root,
                    place(alias)
                );
                aliases.facts.invalidate(place(root)).unwrap();
                assert_eq!(
                    walker
                        .local_value(&aliases, alias)
                        .unwrap()
                        .projection
                        .unwrap()
                        .path
                        .root,
                    place(alias)
                );
            }
            let saved = walker.read_pointer_place(&mut state, &scalar).unwrap();
            let mut replacement = walker.unknown_value(&byte).unwrap();
            replacement.range = Some(
                Interval::new(Integer::from_u128(9), Integer::from_u128(9), walker.limits).unwrap(),
            );
            walker
                .write_field(&mut state, &scalar, replacement)
                .unwrap();
            assert_eq!(saved.range.unwrap().upper(), &Integer::from_u128(7));
            assert_eq!(
                walker
                    .read_pointer_place(&mut state, &scalar)
                    .unwrap()
                    .range
                    .unwrap()
                    .upper(),
                &Integer::from_u128(9)
            );
            walker
                .write_field(
                    &mut state,
                    &slot,
                    Value {
                        pointer_target: Some((0, vec![destination.clone()])),
                        ..Value::default()
                    },
                )
                .unwrap();
            let loaded = walker.read_pointer_place(&mut state, &slot).unwrap();
            assert_eq!(loaded.pointer_target.unwrap().1, vec![destination.clone()]);
            assert_eq!(
                invariant_slot_targets(&slot, &state, &BTreeSet::new(), &mut 10000).unwrap(),
                vec![destination]
            );
            assert_eq!(
                state.aggregates[&place(root)].nominal_type.as_deref(),
                Some(&ty)
            );
            let invalid = nir::program::Place {
                root,
                fields: vec![(nir::program::FieldOwner::Anonymous, 2)],
            };
            assert!(
                walker
                    .write_field(&mut state, &invalid, Value::default())
                    .is_err()
            );
            assert_eq!(
                walker
                    .read_pointer_place(&mut state, &scalar)
                    .unwrap()
                    .range
                    .unwrap()
                    .upper(),
                &Integer::from_u128(9)
            );
        }
    }
}

#[cfg(test)]
mod single_pass_loop_tests {
    use super::*;
    use nir::{DeclarationId, Parameter, Primitive as P, Sort, program::FunctionPhase};

    fn expr(kind: K, primitive: P) -> Expr {
        Expr {
            source: SourceRange { start: 10, end: 20 },
            ty: Term::Primitive(primitive),
            kind,
        }
    }

    #[test]
    fn single_pass_statement_block_loop_preserves_scalar_facts() {
        let param = LocalId { owner: 1, index: 0 };
        let outer = LocalId {
            owner: u32::MAX,
            index: 1,
        };
        let inner = LocalId {
            owner: u32::MAX,
            index: 2,
        };
        let u8_lit = |v: u128| expr(K::Literal(Literal::UnsignedInteger(v)), P::U8);
        let x_expr = || expr(K::Local(param), P::U8);
        let assign_inc = expr(
            K::Assign {
                place: nir::program::Place {
                    root: param,
                    fields: vec![],
                },
                value: Box::new(expr(
                    K::IntegerBinary {
                        op: IntegerOp::Add,
                        left: Box::new(x_expr()),
                        right: Box::new(u8_lit(1)),
                    },
                    P::U8,
                )),
            },
            P::Void,
        );
        let inner_loop = expr(
            K::Loop {
                identity: inner,
                body: Box::new(expr(
                    K::Block {
                        statements: vec![assign_inc.clone(), expr(K::Break(inner), P::Never)],
                        result: None,
                    },
                    P::Never,
                )),
            },
            P::Void,
        );
        let outer_loop = expr(
            K::Loop {
                identity: outer,
                body: Box::new(expr(
                    K::Block {
                        statements: vec![inner_loop, expr(K::Break(outer), P::Never)],
                        result: None,
                    },
                    P::Never,
                )),
            },
            P::Void,
        );
        let make_fn = |body: Expr| Function {
            interface: nir::program::FunctionDeclaration {
                source: nir::program::SourceRange { start: 0, end: 0 },
                declaration: DeclarationId {
                    package: 1,
                    local: 1,
                },
                name: "single_pass".into(),
                phase: FunctionPhase::Runtime,
                inline: false,
                pure: false,
                is_unsafe: false,
                signature: Term::Function {
                    parameters: vec![Parameter {
                        sort: Sort::Runtime,
                        ty: Term::Primitive(P::U8),
                    }],
                    result: Box::new(Term::Primitive(P::Void)),
                },
                parameters: vec![param],
                env_parameters: vec![],
                type_parameters: vec![],
                defaults: vec![],
                preconditions: vec![expr(
                    K::ScalarEqual(Box::new(x_expr()), Box::new(u8_lit(1))),
                    P::Bool,
                )],
                postconditions: vec![expr(
                    K::ScalarEqual(Box::new(x_expr()), Box::new(u8_lit(2))),
                    P::Bool,
                )],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                requirements: vec![],
                capabilities: vec![],
            },
            body,
            runtime_deliveries: Default::default(),
        };
        analyze(&make_fn(outer_loop), &mut Limits::default()).unwrap();

        let multi_pass = expr(
            K::Loop {
                identity: outer,
                body: Box::new(expr(
                    K::Block {
                        statements: vec![
                            expr(
                                K::If {
                                    condition: Box::new(expr(
                                        K::ScalarLess(Box::new(x_expr()), Box::new(u8_lit(2))),
                                        P::Bool,
                                    )),
                                    then_branch: Box::new(expr(
                                        K::Block {
                                            statements: vec![
                                                assign_inc,
                                                expr(K::Continue(outer), P::Never),
                                            ],
                                            result: None,
                                        },
                                        P::Never,
                                    )),
                                    else_branch: None,
                                },
                                P::Void,
                            ),
                            expr(K::Break(outer), P::Never),
                        ],
                        result: None,
                    },
                    P::Never,
                )),
            },
            P::Void,
        );
        assert_eq!(
            analyze(&make_fn(multi_pass), &mut Limits::default())
                .err()
                .unwrap()
                .reason,
            Reason::MissingPostconditionProof
        );
    }

    #[test]
    fn single_pass_loop_prunes_loop_locals_while_preserving_outer_relations() {
        let outer = LocalId { owner: 2, index: 0 };
        let out = LocalId { owner: 2, index: 1 };
        let inner = LocalId { owner: 2, index: 2 };
        let loop_id = LocalId {
            owner: u32::MAX,
            index: 1,
        };
        let u8_lit = |v: u128| expr(K::Literal(Literal::UnsignedInteger(v)), P::U8);
        let let_inner = expr(
            K::Let {
                binding: inner,
                value: Box::new(expr(K::Local(outer), P::U8)),
            },
            P::Void,
        );
        let assign_out = expr(
            K::Assign {
                place: nir::program::Place {
                    root: out,
                    fields: vec![],
                },
                value: Box::new(expr(
                    K::IntegerBinary {
                        op: IntegerOp::Add,
                        left: Box::new(expr(K::Local(inner), P::U8)),
                        right: Box::new(u8_lit(1)),
                    },
                    P::U8,
                )),
            },
            P::Void,
        );
        let single_loop = expr(
            K::Loop {
                identity: loop_id,
                body: Box::new(expr(
                    K::Block {
                        statements: vec![let_inner, assign_out, expr(K::Break(loop_id), P::Never)],
                        result: None,
                    },
                    P::Never,
                )),
            },
            P::Void,
        );
        let func = Function {
            interface: nir::program::FunctionDeclaration {
                source: nir::program::SourceRange { start: 0, end: 0 },
                declaration: DeclarationId {
                    package: 1,
                    local: 2,
                },
                name: "single_pass_prune".into(),
                phase: FunctionPhase::Runtime,
                inline: false,
                pure: false,
                is_unsafe: false,
                signature: Term::Function {
                    parameters: vec![
                        Parameter {
                            sort: Sort::Runtime,
                            ty: Term::Primitive(P::U8),
                        },
                        Parameter {
                            sort: Sort::Runtime,
                            ty: Term::Primitive(P::U8),
                        },
                    ],
                    result: Box::new(Term::Primitive(P::Void)),
                },
                parameters: vec![outer, out],
                env_parameters: vec![],
                type_parameters: vec![],
                defaults: vec![],
                preconditions: vec![expr(
                    K::ScalarLess(
                        Box::new(expr(K::Local(outer), P::U8)),
                        Box::new(u8_lit(200)),
                    ),
                    P::Bool,
                )],
                postconditions: vec![expr(
                    K::ScalarEqual(
                        Box::new(expr(K::Local(out), P::U8)),
                        Box::new(expr(
                            K::IntegerBinary {
                                op: IntegerOp::Add,
                                left: Box::new(expr(K::Local(outer), P::U8)),
                                right: Box::new(u8_lit(1)),
                            },
                            P::U8,
                        )),
                    ),
                    P::Bool,
                )],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                requirements: vec![],
                capabilities: vec![],
            },
            body: single_loop,
            runtime_deliveries: Default::default(),
        };
        let report = analyze(&func, &mut Limits::default()).unwrap();
        assert!(report.exit.is_reachable());
        assert!(report.exit.value(place(out)).is_some());
        assert!(report.exit.value(place(outer)).is_some());
        assert!(report.exit.value(place(inner)).is_none());
    }
}

#[cfg(test)]
mod incremental_and_parallel_tests {
    use super::*;
    use nir::{DeclarationId, Primitive as P, program::*};
    use type_resolution::dispatch::{DeclarationSnapshot, DeclarationSource};

    fn u8_expr(source: SourceRange, kind: K) -> Expr {
        Expr {
            source,
            ty: Term::Primitive(P::U8),
            kind,
        }
    }

    fn u8_add_fn(package: u64, local: u32, left: u128, source_start: u32) -> Function {
        let range = SourceRange {
            start: source_start,
            end: source_start + 5,
        };
        let body = u8_expr(
            range,
            K::IntegerBinary {
                op: IntegerOp::Add,
                left: Box::new(u8_expr(range, K::Literal(Literal::UnsignedInteger(left)))),
                right: Box::new(u8_expr(range, K::Literal(Literal::UnsignedInteger(1)))),
            },
        );
        Function {
            interface: nir::program::FunctionDeclaration {
                source: range,
                declaration: DeclarationId { package, local },
                name: format!("fn_{package}_{local}"),
                phase: FunctionPhase::Runtime,
                inline: false,
                pure: true,
                is_unsafe: false,
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(Term::Primitive(P::U8)),
                },
                parameters: vec![],
                env_parameters: vec![],
                type_parameters: vec![],
                defaults: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                requirements: vec![],
                capabilities: vec![],
            },
            body,
            runtime_deliveries: Default::default(),
        }
    }

    #[test]
    fn verified_upstream_skips_upstream_bodies_while_keeping_signatures_and_postconditions() {
        let up_id = DeclarationId {
            package: 1,
            local: 1,
        };
        let mut upstream = u8_add_fn(1, 1, 255, 10);
        // Attach a postcondition on the upstream signature and ensure downstream can rely on it
        // even when upstream's body is skipped via VerifiedUpstream.
        let res_local = LocalId {
            owner: 1,
            index: 99,
        };
        upstream.interface.result_binding = Some(res_local);
        upstream.interface.postconditions = vec![Expr {
            source: SourceRange { start: 10, end: 15 },
            ty: Term::Primitive(P::Bool),
            kind: K::ScalarEqual(
                Box::new(u8_expr(
                    SourceRange { start: 10, end: 15 },
                    K::Local(res_local),
                )),
                Box::new(u8_expr(
                    SourceRange { start: 10, end: 15 },
                    K::Literal(Literal::UnsignedInteger(10)),
                )),
            ),
        }];

        // Downstream calls upstream() and adds 1; this only proves < 256 if upstream's
        // postcondition (result == 10) is still visible from the full package catalog!
        let mut downstream_ok = u8_add_fn(2, 2, 0, 200);
        let call_up = u8_expr(
            SourceRange {
                start: 200,
                end: 205,
            },
            K::Call {
                callee: Box::new(Expr {
                    source: SourceRange {
                        start: 200,
                        end: 205,
                    },
                    ty: upstream.signature.clone(),
                    kind: K::Function(up_id),
                }),
                arguments: vec![],
                env_arguments: vec![],
                parameter_bindings: vec![],
            },
        );
        downstream_ok.body = u8_expr(
            SourceRange {
                start: 200,
                end: 205,
            },
            K::IntegerBinary {
                op: IntegerOp::Add,
                left: Box::new(call_up),
                right: Box::new(u8_expr(
                    SourceRange {
                        start: 200,
                        end: 205,
                    },
                    K::Literal(Literal::UnsignedInteger(1)),
                )),
            },
        );

        let mut safety_contracts = nir::program::SafetyContracts::default();
        safety_contracts
            .levels
            .insert(up_id, nir::program::SafetyLevel::Verified);
        safety_contracts.levels.insert(
            DeclarationId {
                package: 2,
                local: 2,
            },
            nir::program::SafetyLevel::Verified,
        );
        let pkg = Package {
            functions: vec![upstream, downstream_ok].into(),
            safety_contracts,
            ..Default::default()
        };
        // Full check fails inside upstream (source 10..15).
        assert_eq!(
            validate_machine_operations(&pkg).unwrap_err().source,
            SourceRange { start: 10, end: 15 }
        );

        // With up_id marked verified, downstream passes using upstream's postcondition!
        let mut verified = VerifiedUpstream::default();
        verified.functions.insert(up_id);
        validate_machine_operations_incremental(&pkg, &verified).unwrap();

        // Downstream unproved overflow MUST still fail on verified functions even when upstream is verified!
        let mut bad_pkg = pkg.clone();
        bad_pkg.functions.push(u8_add_fn(2, 3, 255, 300));
        bad_pkg.safety_contracts.levels.insert(
            DeclarationId {
                package: 2,
                local: 3,
            },
            nir::program::SafetyLevel::Verified,
        );
        let err = validate_machine_operations_incremental(&bad_pkg, &verified).unwrap_err();
        assert_eq!(err.reason, Reason::MissingMachineProof);
        assert_eq!(
            err.source,
            SourceRange {
                start: 300,
                end: 305
            }
        );
    }

    #[test]
    fn verified_upstream_skips_upstream_implementation_initializers() {
        let id = |pkg, local| DeclarationId {
            package: pkg,
            local,
        };
        let bad_init = nir::associated_initializers::AssociatedInitializer::new(
            u8_add_fn(1, 1, 255, 50).body,
            &mut 1000,
        )
        .unwrap();
        let good_init = nir::associated_initializers::AssociatedInitializer::new(
            u8_add_fn(2, 1, 254, 90).body,
            &mut 1000,
        )
        .unwrap();
        let source = Package {
            implementations: vec![
                Implementation {
                    declaration: id(1, 1),
                    phases: Default::default(),
                    interface: None,
                    interface_arguments: vec![],
                    subject: Term::Primitive(P::U8),
                    type_parameters: vec![],
                    parameter_types: vec![],
                    requirements: vec![],
                    capabilities: vec![],
                    associated: vec![],
                    associated_initializers: vec![(id(1, 2), bad_init)],
                    methods: vec![],
                },
                Implementation {
                    declaration: id(2, 1),
                    phases: Default::default(),
                    interface: None,
                    interface_arguments: vec![],
                    subject: Term::Primitive(P::Bool),
                    type_parameters: vec![],
                    parameter_types: vec![],
                    requirements: vec![],
                    capabilities: vec![],
                    associated: vec![],
                    associated_initializers: vec![(id(2, 2), good_init)],
                    methods: vec![],
                },
            ]
            .into(),
            ..Default::default()
        };
        let snapshot = DeclarationSnapshot::capture_member_programs(source, &mut 1000).unwrap();
        let phase = DeclarationSource::Snapshot(&snapshot)
            .phase_inspection()
            .check_package_with_evidence(&mut 1000)
            .unwrap();
        assert_eq!(
            validate_machine_operations_checked(&phase)
                .unwrap_err()
                .source,
            SourceRange { start: 50, end: 55 }
        );
        let mut verified = VerifiedUpstream::default();
        verified.implementations.insert(id(1, 1));
        validate_machine_operations_checked_incremental(&phase, &verified).unwrap();
    }

    #[test]
    fn parallel_machine_validation_matches_sequential_and_returns_first_error() {
        let mut safety_contracts = nir::program::SafetyContracts::default();
        for i in 0..12 {
            safety_contracts.levels.insert(
                DeclarationId {
                    package: 1,
                    local: i + 1,
                },
                nir::program::SafetyLevel::Verified,
            );
        }
        let valid = Package {
            functions: (0..12)
                .map(|i| u8_add_fn(1, i + 1, 254, (i + 1) * 10))
                .collect(),
            safety_contracts,
            ..Default::default()
        };
        validate_machine_operations_with_jobs(&valid, &VerifiedUpstream::default(), 1).unwrap();
        validate_machine_operations_with_jobs(&valid, &VerifiedUpstream::default(), 4).unwrap();

        let mut with_errors = valid;
        with_errors.functions[3] = u8_add_fn(1, 4, 255, 40);
        with_errors.functions[9] = u8_add_fn(1, 10, 255, 100);
        let seq_err =
            validate_machine_operations_with_jobs(&with_errors, &VerifiedUpstream::default(), 1)
                .unwrap_err();
        let par_err =
            validate_machine_operations_with_jobs(&with_errors, &VerifiedUpstream::default(), 4)
                .unwrap_err();
        assert_eq!(seq_err.reason, Reason::MissingMachineProof);
        assert_eq!(seq_err.source, SourceRange { start: 40, end: 45 });
        assert_eq!(par_err, seq_err);
    }

    #[test]
    fn ordinary_safe_functions_skip_static_overflow_proof_while_verified_enforces_it() {
        let decl = DeclarationId {
            package: 1,
            local: 1,
        };
        let safe_pkg = Package {
            functions: vec![u8_add_fn(1, 1, 255, 10)].into(),
            ..Default::default()
        };
        validate_machine_operations(&safe_pkg).unwrap();

        let mut unsafe_pkg = safe_pkg.clone();
        unsafe_pkg
            .safety_contracts
            .levels
            .insert(decl, nir::program::SafetyLevel::Unsafe);
        validate_machine_operations(&unsafe_pkg).unwrap();

        for level in [
            nir::program::SafetyLevel::Verified,
            nir::program::SafetyLevel::Spec,
        ] {
            let mut strict_pkg = safe_pkg.clone();
            strict_pkg.safety_contracts.levels.insert(decl, level);
            assert_eq!(
                validate_machine_operations(&strict_pkg).unwrap_err().reason,
                Reason::MissingMachineProof
            );
        }
    }

    #[test]
    fn flow_report_site_indices_survive_function_clone() {
        let local_id = LocalId { owner: 1, index: 0 };
        let check_expr = Expr {
            source: SourceRange { start: 10, end: 20 },
            ty: Term::Primitive(P::Void),
            kind: K::CheckPredicate(Box::new(Expr {
                source: SourceRange { start: 12, end: 19 },
                ty: Term::Primitive(P::Bool),
                kind: K::ScalarLess(
                    Box::new(Expr {
                        source: SourceRange { start: 12, end: 13 },
                        ty: Term::Primitive(P::U8),
                        kind: K::Local(local_id),
                    }),
                    Box::new(Expr {
                        source: SourceRange { start: 16, end: 19 },
                        ty: Term::Primitive(P::U8),
                        kind: K::Literal(nir::program::Literal::UnsignedInteger(10)),
                    }),
                ),
            })),
        };
        let function = Function {
            interface: nir::program::FunctionDeclaration {
                source: SourceRange { start: 1, end: 30 },
                declaration: DeclarationId {
                    package: 1,
                    local: 1,
                },
                name: "site_stability".into(),
                phase: nir::program::FunctionPhase::Runtime,
                inline: false,
                pure: false,
                is_unsafe: false,
                signature: Term::Function {
                    parameters: vec![nir::Parameter {
                        sort: nir::Sort::Runtime,
                        ty: Term::Primitive(P::U8),
                    }],
                    result: Box::new(Term::Primitive(P::Void)),
                },
                parameters: vec![local_id],
                env_parameters: vec![],
                preconditions: vec![Expr {
                    source: SourceRange { start: 5, end: 9 },
                    ty: Term::Primitive(P::Bool),
                    kind: K::ScalarLess(
                        Box::new(Expr {
                            source: SourceRange { start: 5, end: 6 },
                            ty: Term::Primitive(P::U8),
                            kind: K::Local(local_id),
                        }),
                        Box::new(Expr {
                            source: SourceRange { start: 7, end: 9 },
                            ty: Term::Primitive(P::U8),
                            kind: K::Literal(nir::program::Literal::UnsignedInteger(5)),
                        }),
                    ),
                }],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                entry_snapshots: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                type_parameters: vec![],
                requirements: vec![],
                capabilities: vec![],
                defaults: vec![],
            },
            body: Expr {
                source: SourceRange { start: 10, end: 25 },
                ty: Term::Primitive(P::Void),
                kind: K::Block {
                    statements: vec![check_expr],
                    result: None,
                },
            },
            runtime_deliveries: BTreeMap::new(),
        };
        let report_a = analyze(&function, &mut Limits::default()).unwrap();
        let cloned_function = function.clone();
        let report_b = analyze(&cloned_function, &mut Limits::default()).unwrap();
        let sites_a: Vec<ExprSite> = report_a
            .points
            .iter()
            .filter_map(|point| point.check_input.as_ref().map(|input| input.site))
            .collect();
        let sites_b: Vec<ExprSite> = report_b
            .points
            .iter()
            .filter_map(|point| point.check_input.as_ref().map(|input| input.site))
            .collect();
        assert_eq!(sites_a.len(), 1);
        assert_eq!(sites_a, sites_b);

        let mut pkg = Package {
            functions: vec![cloned_function].into(),
            ..Default::default()
        };
        let elision = crate::optimization::elide_proven_checks(&mut pkg, &mut Limits::default());
        assert_eq!(elision.eliminated.len(), 1);
    }

    #[test]
    fn recursive_decreases_i64_subtraction_proves() {
        let param = LocalId { owner: 1, index: 0 };
        let decl = DeclarationId {
            package: 1,
            local: 1,
        };
        let i64_ty = Term::Primitive(P::I64);
        let n_expr = || Expr {
            source: SourceRange { start: 10, end: 11 },
            ty: i64_ty.clone(),
            kind: K::Local(param),
        };
        let lit = |v: i128| Expr {
            source: SourceRange { start: 12, end: 13 },
            ty: i64_ty.clone(),
            kind: K::Literal(Literal::SignedInteger(v)),
        };
        let sig = Term::Function {
            parameters: vec![nir::Parameter {
                sort: nir::Sort::Runtime,
                ty: i64_ty.clone(),
            }],
            result: Box::new(i64_ty.clone()),
        };
        let rec_call = Expr {
            source: SourceRange { start: 30, end: 45 },
            ty: i64_ty.clone(),
            kind: K::Call {
                callee: Box::new(Expr {
                    source: SourceRange { start: 30, end: 38 },
                    ty: sig.clone(),
                    kind: K::Function(decl),
                }),
                arguments: vec![nir::program::CallArgument {
                    passing: nir::program::ArgumentPassing::Value,
                    parameter: 0,
                    is_default: false,
                    value: Expr {
                        source: SourceRange { start: 39, end: 44 },
                        ty: i64_ty.clone(),
                        kind: K::IntegerBinary {
                            op: IntegerOp::Subtract,
                            left: Box::new(n_expr()),
                            right: Box::new(lit(1)),
                        },
                    },
                }],
                parameter_bindings: vec![param],
                env_arguments: vec![],
            },
        };
        let body = Expr {
            source: SourceRange { start: 20, end: 60 },
            ty: i64_ty.clone(),
            kind: K::If {
                condition: Box::new(Expr {
                    source: SourceRange { start: 22, end: 28 },
                    ty: Term::Primitive(P::Bool),
                    kind: K::ScalarEqual(Box::new(n_expr()), Box::new(lit(0))),
                }),
                then_branch: Box::new(lit(0)),
                else_branch: Some(Box::new(rec_call)),
            },
        };
        let func = Function {
            interface: nir::program::FunctionDeclaration {
                source: SourceRange { start: 1, end: 60 },
                declaration: decl,
                name: "sum_down".into(),
                phase: nir::program::FunctionPhase::Runtime,
                inline: false,
                pure: false,
                is_unsafe: false,
                signature: sig,
                parameters: vec![param],
                env_parameters: vec![],
                preconditions: vec![
                    Expr {
                        source: SourceRange { start: 2, end: 8 },
                        ty: Term::Primitive(P::Bool),
                        kind: K::ScalarGreaterEqual(Box::new(n_expr()), Box::new(lit(0))),
                    },
                    Expr {
                        source: SourceRange { start: 3, end: 9 },
                        ty: Term::Primitive(P::Bool),
                        kind: K::ScalarLessEqual(Box::new(n_expr()), Box::new(lit(1000))),
                    },
                ],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                entry_snapshots: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                type_parameters: vec![],
                requirements: vec![],
                capabilities: vec![],
                defaults: vec![],
            },
            body,
            runtime_deliveries: BTreeMap::new(),
        };
        let mut safety_contracts = nir::program::SafetyContracts::default();
        safety_contracts.levels.insert(decl, SafetyLevel::Verified);
        safety_contracts.decreases.insert(decl, vec![n_expr()]);
        let pkg = Package {
            functions: vec![func].into(),
            safety_contracts,
            ..Default::default()
        };
        validate_machine_operations(&pkg).unwrap();
    }
}

// Unguarded physical paths do not gain access to variant payloads merely
// because a snapshot happens to carry a particular constructor.
fn storage_owner_matches(value: &Value, owner: nir::program::FieldOwner) -> bool {
    matches!(
        (owner, value.aggregate_kind),
        (
            nir::program::FieldOwner::Anonymous,
            Some(AggregateKind::Tuple)
        )
    ) || value.aggregate_kind == Some(field_owner_kind(owner))
}
