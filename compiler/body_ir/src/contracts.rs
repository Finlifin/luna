//! Function-local verification contracts (`BodyContracts`) and CMTT `quote`/`splice`
//! code fragments (`BodyFragment`, `PatternFragment`).
//!
//! All contract sub-expressions live directly in the owning `BodyIr`'s `ops`/`data`/`tys`/`extra`
//! pools, eliminating package-wide `SafetyContracts` and duplicate `Expr` trees.

use crate::handles::{ExprId, LocalIdx, OptSymId, PatId, SmallRange, SourceRange, SymId, TypeRef};
use crate::ir::{BodyIr, BodyIrRef};
use crate::ops::ExprSlice;
use crate::patterns::PatternStore;

// ============================================================================
// Pod contract table entries
// ============================================================================

/// Entry parameter snapshot `(param_local, snapshot_local)` (`8 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EntrySnapshot {
    pub param: LocalIdx,
    pub snapshot: LocalIdx,
}

/// Default parameter initializer `(param_index, default_expr)` (`8 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ParamDefault {
    pub param_index: u32,
    pub expr: ExprId,
}

/// Conditional `outcomes` contract branch (`20 B`, Pod).
/// `condition == ExprId::NONE` denotes the `else` complement branch.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompactOutcomeCase {
    pub label: OptSymId,
    pub condition: ExprId,
    pub effect: ExprId,
    pub source: SourceRange,
}

/// Optional user `:label` attached to a verification predicate expression (`8 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PredicateLabel {
    pub expr: ExprId,
    pub label: SymId,
}

/// Return reachability target (`&r T`) encoded as 4 `u32` words in `BodyIr.extra`.
///
/// `success_only` is `true` when `&r` appeared inside an error qualifier (`!ρ (&r A)`),
/// meaning `r` scopes only over the success branch and does NOT cover error payloads
/// (Proposal 0017 §6). When `false` (`&r (!ρ A)` or `&r A`), `r` scopes over the whole outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReachabilityEntry {
    pub view: ExprId,
    pub source: SourceRange,
    pub success_only: bool,
}

/// Checked `outcomes` clause attached to a function or method body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompactOutcomes {
    Unconditional {
        effect: ExprId,
        source: SourceRange,
    },
    Conditional {
        cases: Vec<CompactOutcomeCase>,
        source: SourceRange,
    },
}

/// Zero-copy borrowed view of [`CompactOutcomes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactOutcomesRef<'a> {
    Unconditional {
        effect: ExprId,
        source: SourceRange,
    },
    Conditional {
        cases: &'a [CompactOutcomeCase],
        source: SourceRange,
    },
}

impl CompactOutcomesRef<'_> {
    pub fn to_owned(&self) -> CompactOutcomes {
        match *self {
            Self::Unconditional { effect, source } => {
                CompactOutcomes::Unconditional { effect, source }
            }
            Self::Conditional { cases, source } => CompactOutcomes::Conditional {
                cases: cases.to_vec(),
                source,
            },
        }
    }
}

/// Per-function contracts referencing expressions in the owning `BodyIr`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BodyContracts {
    /// `ExprId` slice in `BodyIr.extra`.
    pub preconditions: SmallRange,
    /// `ExprId` slice in `BodyIr.extra`.
    pub postconditions: SmallRange,
    /// `ExprId` slice in `BodyIr.extra`.
    pub decreases: SmallRange,
    /// `(ExprId, SourceRange.start, SourceRange.end, success_only)` quads (`len` = `4 * count`).
    pub result_reachability: SmallRange,
    pub entry_snapshots: Vec<EntrySnapshot>,
    pub defaults: Vec<ParamDefault>,
    pub outcomes: Option<CompactOutcomes>,
    /// Sparse cold table of `:label` annotations on verification statements.
    pub predicate_labels: Vec<PredicateLabel>,
}

/// Zero-copy borrowed view of [`BodyContracts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyContractsRef<'a> {
    pub preconditions: SmallRange,
    pub postconditions: SmallRange,
    pub decreases: SmallRange,
    pub result_reachability: SmallRange,
    pub entry_snapshots: &'a [EntrySnapshot],
    pub defaults: &'a [ParamDefault],
    pub outcomes: Option<CompactOutcomesRef<'a>>,
    pub predicate_labels: &'a [PredicateLabel],
}

impl<'a> BodyContractsRef<'a> {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.preconditions.is_empty()
            && self.postconditions.is_empty()
            && self.decreases.is_empty()
            && self.result_reachability.is_empty()
            && self.entry_snapshots.is_empty()
            && self.defaults.is_empty()
            && self.outcomes.is_none()
            && self.predicate_labels.is_empty()
    }

    #[inline]
    pub fn preconditions_slice(&self, extra: &'a [u32]) -> ExprSlice<'a> {
        ExprSlice::new(self.preconditions.slice(extra))
    }

    #[inline]
    pub fn postconditions_slice(&self, extra: &'a [u32]) -> ExprSlice<'a> {
        ExprSlice::new(self.postconditions.slice(extra))
    }

    #[inline]
    pub fn decreases_slice(&self, extra: &'a [u32]) -> ExprSlice<'a> {
        ExprSlice::new(self.decreases.slice(extra))
    }

    #[inline]
    pub fn reachability_targets(
        &self,
        extra: &'a [u32],
    ) -> impl ExactSizeIterator<Item = ReachabilityEntry> + 'a {
        self.result_reachability
            .slice(extra)
            .chunks_exact(4)
            .map(|w| ReachabilityEntry {
                view: ExprId(w[0]),
                source: SourceRange {
                    start: w[1],
                    end: w[2],
                },
                success_only: w[3] != 0,
            })
    }

    pub fn predicate_label(&self, expr: ExprId) -> Option<SymId> {
        self.predicate_labels
            .iter()
            .find(|pl| pl.expr == expr)
            .map(|pl| pl.label)
    }

    pub fn to_owned(&self) -> BodyContracts {
        BodyContracts {
            preconditions: self.preconditions,
            postconditions: self.postconditions,
            decreases: self.decreases,
            result_reachability: self.result_reachability,
            entry_snapshots: self.entry_snapshots.to_vec(),
            defaults: self.defaults.to_vec(),
            outcomes: self.outcomes.map(|o| o.to_owned()),
            predicate_labels: self.predicate_labels.to_vec(),
        }
    }
}

impl BodyContracts {
    #[inline]
    pub fn as_ref(&self) -> BodyContractsRef<'_> {
        BodyContractsRef {
            preconditions: self.preconditions,
            postconditions: self.postconditions,
            decreases: self.decreases,
            result_reachability: self.result_reachability,
            entry_snapshots: &self.entry_snapshots,
            defaults: &self.defaults,
            outcomes: self.outcomes.as_ref().map(|o| match o {
                CompactOutcomes::Unconditional { effect, source } => {
                    CompactOutcomesRef::Unconditional {
                        effect: *effect,
                        source: *source,
                    }
                }
                CompactOutcomes::Conditional { cases, source } => CompactOutcomesRef::Conditional {
                    cases: cases.as_slice(),
                    source: *source,
                },
            }),
            predicate_labels: &self.predicate_labels,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.as_ref().is_empty()
    }

    pub fn approx_bytes(&self) -> usize {
        let outcome_bytes = match &self.outcomes {
            Some(CompactOutcomes::Conditional { cases, .. }) => {
                cases.len() * std::mem::size_of::<CompactOutcomeCase>()
            }
            _ => 0,
        };
        self.entry_snapshots.len() * std::mem::size_of::<EntrySnapshot>()
            + self.defaults.len() * std::mem::size_of::<ParamDefault>()
            + outcome_bytes
            + self.predicate_labels.len() * std::mem::size_of::<PredicateLabel>()
    }
}

// ============================================================================
// CMTT `quote` / `splice` fragments (zero global counters, Pod-friendly)
// ============================================================================

/// Free runtime context binding in a CMTT [`BodyFragment`] (`12 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FragmentContextEntry {
    pub local: LocalIdx,
    pub ty: TypeRef,
}

/// Explicit external port on a CMTT [`BodyFragment`] (`12 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FragmentPortEntry {
    pub name: SymId,
    pub fragment_local: LocalIdx,
    /// `LocalIdx::NONE` if no default caller binding is supplied.
    pub default_caller_local: LocalIdx,
}

/// Explicit comptime capture mapping `(fragment_local -> outer_local)` on a CMTT [`BodyFragment`]
/// (`8 B`, Pod). Recorded directly from the elaboration scope so comptime quote materialization
/// resolves outer frame slots by exact index with zero `(name, ty)` heuristic guessing.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FragmentCaptureEntry {
    pub fragment_local: LocalIdx,
    pub outer_local: LocalIdx,
}

/// Output binding exported by a CMTT [`PatternFragment`] (`16 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PatternOutputEntry {
    pub name: SymId,
    pub local: LocalIdx,
    pub ty: TypeRef,
}

/// Self-contained CMTT expression code witness (`quote` body).
/// Uses the exact same flat SoA [`BodyIr`] representation with strictly local `LocalIdx`s
/// and local `expansions` (zero global `quote_identity_cursor` or `expansion_sources`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BodyFragment {
    pub ir: BodyIr,
    /// Free runtime context bindings sorted by `local`.
    pub context: Box<[FragmentContextEntry]>,
    /// Explicit external ports `(port_name, fragment_local, opt_default_caller_local)`.
    pub ports: Box<[FragmentPortEntry]>,
    /// Exact `(fragment_local, outer_local)` mappings for comptime captures from the enclosing scope.
    pub capture_outer_locals: Box<[FragmentCaptureEntry]>,
    pub result_ty: TypeRef,
}

/// Zero-copy borrowed view of a [`BodyFragment`].
#[derive(Clone, Copy, Debug)]
pub struct BodyFragmentRef<'a> {
    pub ir: BodyIrRef<'a>,
    pub context: &'a [FragmentContextEntry],
    pub ports: &'a [FragmentPortEntry],
    pub capture_outer_locals: &'a [FragmentCaptureEntry],
    pub result_ty: TypeRef,
}

impl BodyFragmentRef<'_> {
    pub fn to_owned(&self) -> BodyFragment {
        BodyFragment {
            ir: self.ir.to_owned(),
            context: self.context.to_vec().into_boxed_slice(),
            ports: self.ports.to_vec().into_boxed_slice(),
            capture_outer_locals: self.capture_outer_locals.to_vec().into_boxed_slice(),
            result_ty: self.result_ty,
        }
    }
}

impl BodyFragment {
    #[inline]
    pub fn as_ref(&self) -> BodyFragmentRef<'_> {
        BodyFragmentRef {
            ir: self.ir.as_ref(),
            context: &self.context,
            ports: &self.ports,
            capture_outer_locals: &self.capture_outer_locals,
            result_ty: self.result_ty,
        }
    }

    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ir.approx_bytes()
            + self.context.len() * std::mem::size_of::<FragmentContextEntry>()
            + self.ports.len() * std::mem::size_of::<FragmentPortEntry>()
            + self.capture_outer_locals.len() * std::mem::size_of::<FragmentCaptureEntry>()
    }
}

/// Self-contained CMTT pattern code witness (`PatternGenerator` output).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternFragment {
    pub patterns: PatternStore,
    /// Present only when the pattern contains `Pattern::Guard` or `Pattern::Then`.
    pub guard_ir: Option<BodyIr>,
    pub root: PatId,
    pub subject_ty: TypeRef,
    pub outputs: Box<[PatternOutputEntry]>,
}

impl PatternFragment {
    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.patterns.approx_bytes()
            + self.guard_ir.as_ref().map_or(0, BodyIr::approx_bytes)
            + self.outputs.len() * std::mem::size_of::<PatternOutputEntry>()
    }
}

const _: () = {
    assert!(std::mem::size_of::<EntrySnapshot>() == 8);
    assert!(std::mem::size_of::<ParamDefault>() == 8);
    assert!(std::mem::size_of::<CompactOutcomeCase>() == 20);
    assert!(std::mem::size_of::<PredicateLabel>() == 8);
    assert!(std::mem::size_of::<FragmentContextEntry>() == 12);
    assert!(std::mem::size_of::<FragmentPortEntry>() == 12);
    assert!(std::mem::size_of::<FragmentCaptureEntry>() == 8);
    assert!(std::mem::size_of::<PatternOutputEntry>() == 16);
};
