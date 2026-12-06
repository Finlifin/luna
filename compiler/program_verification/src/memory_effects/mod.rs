//! Two-graph memory side-effect and reachability type verification engine.
//!
//! Implements the formal semantics of:
//! - `docs/resource-management/memory-views.md`
//! - `docs/resource-management/memory-effects.md`
//! - `docs/resource-management/reachability.md`
//!
//! All analysis lives strictly in the program verification layer (never PTC
//! type atoms or runtime storage layouts).
pub mod contracts;
pub mod two_graph;
pub mod view_algebra;

#[cfg(test)]
mod tests;

use crate::Limits;
use nir::DeclarationId;
use nir::program::{ContractBoundary, Function, Package, SourceRange};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub use contracts::{
    verify_package, verify_package_incremental, verify_package_incremental_with_param_names,
};
pub use two_graph::{DepEdge, DepKind, EffectFootprint, KillProvenance, TwoGraphState};
pub use view_algebra::{
    AlgebraFacts, Cardinality, ExportedViewContainment, FieldStep, GenId, IndexTerm, IntRelation,
    Recency, ResourceInstanceId, SymbolicArg, TriBool, ViewIdentity, ViewPath, ViewProvenance,
    ViewRecord, view_eq, view_separated, view_subset,
};

/// Stable diagnostic code in `7301..=7399` for memory side-effect and
/// reachability verification errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ErrorKind {
    /// E7301: body (including implicit `Drop`) exceeds declared `outcomes`.
    OutcomeFootprintExceeded,
    /// E7302: dereference, read, write, or escape of a view killed by `kill` / reallocation / scope exit.
    UseAfterKill,
    /// E7303: use of a `LayoutStable` view invalidated by whole-enum overwrite (`write(v'cell)`).
    LayoutInvalidated,
    /// E7304: return value carries external reachability dependencies not covered by `&r T`.
    UndeclaredReturnReachability,
    /// E7305: local `let x: &r T = value` binding exceeds declared reachability targets.
    LocalReachabilityViolation,
    /// E7306: local storage address escapes its owning scope.
    LocalAddressEscape,
    /// E7307: `separated(a, b)` disjointness obligation is falsified or unproven.
    SeparatedUnproven,
    /// E7308: trait `impl` method exceeds trait `outcomes` or `&r T` reachability contract.
    TraitContractViolation,
    /// E7309: memory effect verification budget or recursion depth exceeded.
    BudgetExceeded,
}

impl ErrorKind {
    pub const fn code(self) -> u32 {
        match self {
            Self::OutcomeFootprintExceeded => 7301,
            Self::UseAfterKill => 7302,
            Self::LayoutInvalidated => 7303,
            Self::UndeclaredReturnReachability => 7304,
            Self::LocalReachabilityViolation => 7305,
            Self::LocalAddressEscape => 7306,
            Self::SeparatedUnproven => 7307,
            Self::TraitContractViolation => 7308,
            Self::BudgetExceeded => 7309,
        }
    }

    pub const fn headline(self) -> &'static str {
        match self {
            Self::OutcomeFootprintExceeded => {
                "function body exceeds declared `outcomes` memory effect bound"
            }
            Self::UseAfterKill => "memory view used after its target resource was killed",
            Self::LayoutInvalidated => {
                "variant payload view invalidated by overwriting the enclosing enum"
            }
            Self::UndeclaredReturnReachability => {
                "return value depends on input memory views not declared in return type"
            }
            Self::LocalReachabilityViolation => {
                "binding value exceeds its declared `&r T` reachability targets"
            }
            Self::LocalAddressEscape => "pointer or view to local storage escapes its scope",
            Self::SeparatedUnproven => {
                "memory view separation obligation `separated(a, b)` is not proven"
            }
            Self::TraitContractViolation => {
                "trait implementation exceeds the trait's memory effect or reachability contract"
            }
            Self::BudgetExceeded => "memory side-effect verification budget exceeded",
        }
    }
}

/// Diagnostic produced by memory side-effect and reachability verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub source: SourceRange,
    pub message: String,
    pub notes: Vec<(SourceRange, String)>,
    pub fix_it: Option<String>,
}

impl Error {
    pub fn new(kind: ErrorKind, source: SourceRange, message: impl Into<String>) -> Self {
        Self {
            kind,
            source,
            message: message.into(),
            notes: Vec::new(),
            fix_it: None,
        }
    }

    pub fn with_note(mut self, source: SourceRange, note: impl Into<String>) -> Self {
        self.notes.push((source, note.into()));
        self
    }

    pub fn with_fix_it(mut self, fix_it: impl Into<String>) -> Self {
        self.fix_it = Some(fix_it.into());
        self
    }

    pub const fn error_code(&self) -> u32 {
        self.kind.code()
    }

    pub fn headline(&self) -> String {
        self.kind.headline().to_string()
    }

    pub fn primary_label(&self) -> String {
        self.message.clone()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[E{}] {}..{}: {}",
            self.error_code(),
            self.source.start,
            self.source.end,
            self.message
        )?;
        for (span, note) in &self.notes {
            write!(f, "\n  note ({}..{}): {}", span.start, span.end, note)?;
        }
        if let Some(fix) = &self.fix_it {
            write!(f, "\n  help: {fix}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

/// Certified per-function memory side-effect and reachability summary produced
/// by the two-graph verifier (consumed both at callers and by downstream
/// optimization / purity / behavior passes).
#[derive(Clone, Debug)]
pub struct FunctionSummary {
    pub declaration: DeclarationId,
    pub boundary: ContractBoundary,
    /// External effect footprint (callee-private non-escaping locals hidden).
    pub footprint: EffectFootprint,
    /// Return value external reachability dependencies.
    pub return_deps: Vec<DepEdge>,
    /// Certified entry-point `separated` pairs required by the function.
    pub required_separations: Vec<(ViewIdentity, ViewIdentity)>,
    /// True when the function's contract comes from an explicit `outcomes`,
    /// `pure`, or inferred private summary (as opposed to the unannotated
    /// public conservative upper bound).
    pub is_precise: bool,
    /// True if the function has zero external writes, kills, or system effects.
    pub is_read_only: bool,
    /// True if the function has zero external memory effects at all.
    pub is_effect_free: bool,
}

impl fmt::Display for FunctionSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(function-memory-summary (decl {}) (boundary {}) (precise {}) (read-only {}) (effect-free {}) (footprint {}) (return-deps",
            self.declaration,
            self.boundary,
            self.is_precise,
            self.is_read_only,
            self.is_effect_free,
            self.footprint
        )?;
        for dep in &self.return_deps {
            write!(f, " {dep}")?;
        }
        f.write_str("))")
    }
}

/// Package-wide verification output mapping function declarations to their
/// certified summaries and exported `spec fn` view containments.
#[derive(Clone, Debug, Default)]
pub struct PackageReport {
    pub summaries: BTreeMap<DeclarationId, FunctionSummary>,
    pub exported_containments: BTreeSet<ExportedViewContainment>,
}

impl fmt::Display for PackageReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(memory-effects-report (summaries")?;
        for summary in self.summaries.values() {
            write!(f, " {summary}")?;
        }
        f.write_str("))")
    }
}

/// Verify a single function within `package` and return its certified summary.
pub fn verify_function(
    package: &Package,
    function: &Function,
    limits: &mut Limits,
) -> Result<FunctionSummary, Error> {
    contracts::verify_single_function(package, function, limits)
}
