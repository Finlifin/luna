//! Deterministic VM diagnostics, error types, and fuel/step budget tracking.

use std::fmt;

use body_ir::{LocalIdx, RawOp, SourceRange};
use comptime_runtime::{Budget as RuntimeBudget, Error as RuntimeError, bitvec, machine};
use fcu::{DeclId, ElabError, FileId, ModuleId, PackageId, SymId};

/// Result alias for all `ComptimeVm` operations.
pub type VmResult<T> = Result<T, VmError>;

/// Diagnostic severity emitted by comptime code (`EmitDiagnostic` / `CompileError`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiagnosticSeverity {
    Note = 0,
    Warning = 1,
    Error = 2,
}

impl DiagnosticSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// Deterministic diagnostic emitted during comptime execution (e.g. `Op::EmitDiagnostic`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmittedDiagnostic {
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub span: SourceRange,
}

/// Call-site metadata supplied only when a comptime call requires implicit caller queries
/// (`Op::ImplicitQuery`). Whenever `Some(_)`, pure call memoization is strictly disabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImplicitCallSite {
    pub caller: DeclId,
    pub module: ModuleId,
    pub package: PackageId,
    pub file: FileId,
    pub file_name: SymId,
    pub line: u32,
    pub span: SourceRange,
}

/// Default per-evaluation arena memory guardrail (`64 MiB`, overridable via `LUNA_COMPTIME_MAX_ARENA_MB`).
pub const DEFAULT_MAX_ARENA_BYTES: usize = 64 * 1024 * 1024;

/// Resolve the default arena memory budget from `LUNA_COMPTIME_MAX_ARENA_MB` (in MiB),
/// falling back to [`DEFAULT_MAX_ARENA_BYTES`] (`64 MiB`).
pub fn default_max_arena_bytes_from_env() -> usize {
    if let Ok(raw) = std::env::var("LUNA_COMPTIME_MAX_ARENA_MB") {
        if let Ok(mb) = raw.trim().parse::<usize>() {
            if mb > 0 {
                return mb.saturating_mul(1024 * 1024);
            }
        }
    }
    DEFAULT_MAX_ARENA_BYTES
}

/// Configuration limits for a [`VmBudget`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VmBudgetConfig {
    pub max_steps: u64,
    pub max_arena_bytes: usize,
    pub max_call_depth: u32,
    pub max_slots: usize,
    pub max_synth_defs: usize,
    pub max_limbs: usize,
}

impl VmBudgetConfig {
    /// Default step budget shared across Tier 0, Tier 1, and Tier 2 execution.
    pub const DEFAULT_MAX_STEPS: u64 = 100_000_000;
}

impl Default for VmBudgetConfig {
    fn default() -> Self {
        Self {
            max_steps: Self::DEFAULT_MAX_STEPS,
            max_arena_bytes: default_max_arena_bytes_from_env(),
            max_call_depth: 512,
            max_slots: 65_536,
            max_synth_defs: 4_096,
            max_limbs: 4_096,
        }
    }
}

/// Deterministic fuel/step and resource budget shared identically by Tier 0, Tier 1, and Tier 2.
#[derive(Clone, Debug)]
pub struct VmBudget {
    pub remaining_steps: u64,
    pub steps_spent: u64,
    pub max_arena_bytes: usize,
    pub call_depth: u32,
    pub max_call_depth: u32,
    pub max_slots: usize,
    pub max_synth_defs: usize,
    pub max_limbs: usize,
}

impl Default for VmBudget {
    fn default() -> Self {
        Self::from_config(VmBudgetConfig::default())
    }
}

impl VmBudget {
    pub const fn from_config(config: VmBudgetConfig) -> Self {
        Self {
            remaining_steps: config.max_steps,
            steps_spent: 0,
            max_arena_bytes: config.max_arena_bytes,
            call_depth: 0,
            max_call_depth: config.max_call_depth,
            max_slots: config.max_slots,
            max_synth_defs: config.max_synth_defs,
            max_limbs: config.max_limbs,
        }
    }

    pub const fn with_steps(max_steps: u64) -> Self {
        Self {
            remaining_steps: max_steps,
            steps_spent: 0,
            max_arena_bytes: DEFAULT_MAX_ARENA_BYTES,
            call_depth: 0,
            max_call_depth: 512,
            max_slots: 65_536,
            max_synth_defs: 4_096,
            max_limbs: 4_096,
        }
    }

    pub const fn with_arena_bytes(mut self, max_arena_bytes: usize) -> Self {
        self.max_arena_bytes = max_arena_bytes;
        self
    }

    /// Charge `cost` execution steps. Consumes remaining fuel even on exhaustion.
    #[inline]
    pub fn charge(&mut self, cost: u64) -> VmResult<()> {
        match self.remaining_steps.checked_sub(cost) {
            Some(rem) => {
                self.remaining_steps = rem;
                self.steps_spent = self.steps_spent.saturating_add(cost);
                Ok(())
            }
            None => {
                self.steps_spent = self.steps_spent.saturating_add(self.remaining_steps);
                self.remaining_steps = 0;
                Err(VmError::BudgetExhausted)
            }
        }
    }

    /// Enter a nested call frame, enforcing `max_call_depth`.
    #[inline]
    pub fn enter_call(&mut self) -> VmResult<()> {
        if self.call_depth >= self.max_call_depth {
            return Err(VmError::CallDepthExceeded {
                limit: self.max_call_depth,
            });
        }
        self.call_depth += 1;
        Ok(())
    }

    /// Leave a nested call frame.
    #[inline]
    pub fn exit_call(&mut self) {
        self.call_depth = self.call_depth.saturating_sub(1);
    }

    /// Execute a `comptime_runtime` kernel closure with a synchronized [`RuntimeBudget`],
    /// accounting exact spent fuel back into this `VmBudget`.
    #[inline]
    pub fn with_runtime_budget<T, E, F>(&mut self, f: F) -> Result<T, E>
    where
        F: FnOnce(&mut RuntimeBudget) -> Result<T, E>,
    {
        let start = usize::try_from(self.remaining_steps).unwrap_or(usize::MAX);
        let mut rt = RuntimeBudget {
            steps: start,
            max_limbs: self.max_limbs,
        };
        let res = f(&mut rt);
        let used = (start - rt.steps) as u64;
        self.remaining_steps = self.remaining_steps.saturating_sub(used);
        self.steps_spent = self.steps_spent.saturating_add(used);
        res
    }
}

/// Deterministic error returned by `ComptimeVm` (shared by Tier 0 and Tier 1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VmError {
    /// Runtime-only operation encountered in comptime (e.g. any pointer op: `comptime has no pointers`).
    PhaseMismatch {
        op: &'static str,
        detail: &'static str,
    },
    /// A `ComptimeSlots` value-reference handle attempted to escape into the immutable `TermId` domain.
    EscapedValueReference,
    /// A CMTT `CodeHandleId` attempted to escape into the ordinary `TermId` domain.
    EscapedCodeHandle,
    /// An abstract parameter value appeared where a closed concrete value was required.
    AbstractParameterNotClosed(DeclId),
    /// Read from an uninitialized local slot or value.
    UninitLocal(LocalIdx),
    /// Attempted to rebind a `ComptimeReferenceNoRebind` slot reference as a whole.
    NoRebindAllowed(LocalIdx),
    /// Attempted to mutate an immutable (`let`/`const`) binding through a comptime value-reference.
    ImmutableSlotWrite(LocalIdx),
    /// Attempted to mutably alias a `SlotCell` already locked by an active write.
    AliasedMutableBorrow,
    /// Nested value-reference projection path exceeded maximum depth (128).
    ReferenceDepthExceeded,
    /// Step/fuel budget exhausted.
    BudgetExhausted,
    /// Evaluation-local `ComptimeArena` hard memory budget exceeded before allocation.
    ArenaBudgetExhausted {
        requested: usize,
        live: usize,
        limit: usize,
    },
    /// Call stack recursion depth exceeded.
    CallDepthExceeded { limit: u32 },
    /// Slot capacity limit exceeded.
    SlotLimitExceeded { limit: usize },
    /// Synthesized definition count limit exceeded.
    SynthLimitExceeded { limit: usize },
    /// Division or remainder by zero.
    DivisionByZero,
    /// Integer arithmetic overflow or out-of-range fixed-width conversion.
    IntegerOverflow,
    /// Exact integer/decimal/bitvec representation size limit exceeded.
    SizeLimitExceeded,
    /// Invalid numeric literal spelling.
    InvalidLiteral(String),
    /// BitVec width mismatch or out-of-bounds slice/index.
    BitVecError(String),
    /// Operand type mismatch during execution.
    TypeMismatch {
        expected: &'static str,
        detail: String,
    },
    /// Aggregate field index out of bounds.
    FieldOutOfBounds { index: u32, len: usize },
    /// Place field owner did not match runtime nominal/anonymous container.
    FieldOwnerMismatch {
        expected: Option<DeclId>,
        found: Option<DeclId>,
    },
    /// Named field not found in record/nominal/object.
    UnknownField(SymId),
    /// List/tuple/array/string index out of bounds.
    IndexOutOfBounds { index: i128, len: usize },
    /// Pattern match failed to match any arm.
    NonExhaustiveMatch,
    /// Explicit user `CompileError(msg)` instruction.
    CompileError(String),
    /// Referenced declaration has no resolvable definition/body in the host.
    UnresolvedDecl(DeclId),
    /// Underlying `Fcu` / `PerThread` query error (cycle, failed dependency, missing data).
    HostError(String),
    /// Layout query failure.
    LayoutError(String),
    /// TypeId computation failure.
    TypeIdError(String),
    /// Type synthesis validation error.
    SynthError(String),
    /// CMTT code validation or splicing error.
    CmttError(String),
    /// Unhandled algebraic effect request inside comptime evaluation.
    UnhandledEffect(DeclId),
    /// Invalid control flow (e.g. `break`/`continue` with unknown loop label).
    InvalidControlFlow(&'static str),
    /// Unsupported or malformed opcode.
    UnsupportedOp(RawOp),
    /// Evaluation suspended awaiting a host observation from `UnitElab`'s `GoalQueue`.
    Suspended(Box<crate::cont::HostRequest>),
    /// Generic invalid operation error.
    InvalidOperation(String),
}

impl From<RuntimeError> for VmError {
    fn from(err: RuntimeError) -> Self {
        match err {
            RuntimeError::InvalidLiteral => Self::InvalidLiteral("invalid numeric literal".into()),
            RuntimeError::BudgetExhausted => Self::BudgetExhausted,
            RuntimeError::SizeLimit => Self::SizeLimitExceeded,
            RuntimeError::DivisionByZero => Self::DivisionByZero,
            RuntimeError::OutOfRange => Self::IntegerOverflow,
        }
    }
}

impl From<machine::Error> for VmError {
    fn from(err: machine::Error) -> Self {
        match err {
            machine::Error::InvalidWidth | machine::Error::RepresentationMismatch => {
                Self::TypeMismatch {
                    expected: "compatible machine integer",
                    detail: err.to_string(),
                }
            }
            machine::Error::OutOfRange | machine::Error::Overflow => Self::IntegerOverflow,
            machine::Error::DivisionByZero => Self::DivisionByZero,
            machine::Error::Resource(r) => Self::from(r),
        }
    }
}

impl From<bitvec::Error> for VmError {
    fn from(err: bitvec::Error) -> Self {
        match err {
            bitvec::Error::Resource(r) => Self::from(r),
            other => Self::BitVecError(other.to_string()),
        }
    }
}

impl From<ElabError> for VmError {
    fn from(err: ElabError) -> Self {
        Self::HostError(format!("{err:?}"))
    }
}

impl fmt::Display for VmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PhaseMismatch { op, detail } => {
                write!(
                    f,
                    "(vm-error phase-mismatch (op {op:?}) (detail {detail:?}))"
                )
            }
            Self::EscapedValueReference => f.write_str("(vm-error escaped-value-reference)"),
            Self::EscapedCodeHandle => f.write_str("(vm-error escaped-code-handle)"),
            Self::AbstractParameterNotClosed(decl) => {
                write!(
                    f,
                    "(vm-error abstract-parameter-not-closed (decl {}))",
                    decl.0
                )
            }
            Self::UninitLocal(local) => write!(f, "(vm-error uninit-local (local {local}))"),
            Self::NoRebindAllowed(local) => {
                write!(f, "(vm-error no-rebind-allowed (local {local}))")
            }
            Self::ImmutableSlotWrite(local) => {
                write!(f, "(vm-error immutable-slot-write (local {local}))")
            }
            Self::AliasedMutableBorrow => f.write_str("(vm-error aliased-mutable-borrow)"),
            Self::ReferenceDepthExceeded => f.write_str("(vm-error reference-depth-exceeded)"),
            Self::BudgetExhausted => f.write_str("(vm-error budget-exhausted)"),
            Self::ArenaBudgetExhausted {
                requested,
                live,
                limit,
            } => write!(
                f,
                "(vm-error arena-budget-exhausted (requested {requested}) (live {live}) (limit {limit}))"
            ),
            Self::CallDepthExceeded { limit } => {
                write!(f, "(vm-error call-depth-exceeded (limit {limit}))")
            }
            Self::SlotLimitExceeded { limit } => {
                write!(f, "(vm-error slot-limit-exceeded (limit {limit}))")
            }
            Self::SynthLimitExceeded { limit } => {
                write!(f, "(vm-error synth-limit-exceeded (limit {limit}))")
            }
            Self::DivisionByZero => f.write_str("(vm-error division-by-zero)"),
            Self::IntegerOverflow => f.write_str("(vm-error integer-overflow)"),
            Self::SizeLimitExceeded => f.write_str("(vm-error size-limit-exceeded)"),
            Self::InvalidLiteral(s) => write!(f, "(vm-error invalid-literal {s:?})"),
            Self::BitVecError(s) => write!(f, "(vm-error bitvec {s:?})"),
            Self::TypeMismatch { expected, detail } => write!(
                f,
                "(vm-error type-mismatch (expected {expected:?}) (detail {detail:?}))"
            ),
            Self::FieldOutOfBounds { index, len } => {
                write!(
                    f,
                    "(vm-error field-out-of-bounds (index {index}) (len {len}))"
                )
            }
            Self::FieldOwnerMismatch { expected, found } => write!(
                f,
                "(vm-error field-owner-mismatch (expected {expected:?}) (found {found:?}))"
            ),
            Self::UnknownField(sym) => write!(f, "(vm-error unknown-field (sym {}))", sym.0),
            Self::IndexOutOfBounds { index, len } => {
                write!(
                    f,
                    "(vm-error index-out-of-bounds (index {index}) (len {len}))"
                )
            }
            Self::NonExhaustiveMatch => f.write_str("(vm-error non-exhaustive-match)"),
            Self::CompileError(msg) => write!(f, "(vm-error compile-error {msg:?})"),
            Self::UnresolvedDecl(decl) => {
                write!(f, "(vm-error unresolved-decl (decl {}))", decl.0)
            }
            Self::HostError(msg) => write!(f, "(vm-error host-error {msg:?})"),
            Self::LayoutError(msg) => write!(f, "(vm-error layout-error {msg:?})"),
            Self::TypeIdError(msg) => write!(f, "(vm-error type-id-error {msg:?})"),
            Self::SynthError(msg) => write!(f, "(vm-error synth-error {msg:?})"),
            Self::CmttError(msg) => write!(f, "(vm-error cmtt-error {msg:?})"),
            Self::UnhandledEffect(decl) => {
                write!(f, "(vm-error unhandled-effect (op {}))", decl.0)
            }
            Self::InvalidControlFlow(msg) => write!(f, "(vm-error invalid-control-flow {msg:?})"),
            Self::UnsupportedOp(op) => {
                write!(f, "(vm-error unsupported-op (op 0x{:02x}))", op.0)
            }
            Self::Suspended(req) => write!(f, "(vm-error suspended {req})"),
            Self::InvalidOperation(msg) => write!(f, "(vm-error invalid-operation {msg:?})"),
        }
    }
}

impl std::error::Error for VmError {}
