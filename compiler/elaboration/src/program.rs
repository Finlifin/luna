//! HIR to typed NIR with a first-order function-phase boundary.
//! Unsupported semantic protocols fail explicitly. Bound Splice calls preserve
//! the boundary between comptime producers and runtime conversion instances.
//! Resource/effect verification remains a separate obligation;
//! this is a type-elaboration output, not permission to generate executable code.
mod aliases;
mod arguments;
pub mod attributes;
mod computed_patterns;
mod control;
mod delivered_types;
mod delivery;
mod dynamic_interfaces;
mod effects;
mod error_handlers;
mod expression_values;
mod extended;
mod function_bodies;
mod function_templates;
mod function_types;
mod generated_functions;
mod implicit_passing;
mod inline_control;
mod inline_loops;
pub mod inlining;
mod input_observation;
mod input_routing;
mod input_selection;
mod intrinsics;
mod lexical_domains;
mod local_defs;
mod memory_specs;
mod nominal_fields;
mod parallel;
mod scoped_operands;
mod spreads;
mod tactics;

use arguments::route_arguments;
use control::ReturnObservations;

mod bit_indices;
mod block_regions;
mod branch_probes;
pub mod build_context;
mod builtin_bindings;
mod call_selection;
mod checking_attempts;
mod closure_bodies;

use closure_bodies::ClosureConstRegions;

mod clause_inputs;

use clause_inputs::CallableClauseView;

use checking_attempts::Disposition as CheckingDisposition;

mod cmtt;
mod collector_lowering;
mod constants;
mod declaration_inputs;
mod declaration_scope;
mod defaults;
mod dependent_inputs;
mod derivation;
mod dynamic_instances;
mod enum_groups;
mod incremental;
mod input_domains;
mod input_facts;
mod interfaces;
mod iteration;
mod lexical_inputs;
mod local_bindings;
mod local_dependencies;
mod variant_fields;

use local_bindings::{DeclarationBindings, LocalBindings, SourceBindings};

mod constructor_environment;
mod list_operations;
mod list_patterns;
mod literal_conversion;
mod nominal;
mod nominal_encoding;
mod normal;
mod open_functions;
mod operators;
mod packed_bit;
mod pattern_checking;
mod pattern_functions;
mod returned_environment;
mod runtime_defaults;
mod runtime_environment;
mod runtime_origins;

use pattern_checking::*;

mod places;
mod projections;
mod purity;
mod reachability;
mod receiver_adaptation;
mod refinements;
mod required;
mod source_declarations;
mod splicing;
mod text_queries;
mod trait_inputs;
mod type_acquisition;
mod type_data;
mod type_defaults;
mod world_cache;

use crate::verification::purity::{copy_scalar, stable_default};
pub(crate) use cmtt::{expand_bound_quote, expand_materialized_quotes};
use hir::common::{Arg, BinOp, TyParamKind, UnOp};
use hir::{Expr, ExprKind as H, ItemKind, OwnerId};
use nir::program::{self as n, ExprKind as K};
use nir::{DeclarationId, Parameter, Primitive as P, Sort, Term};
use rustc_span::Span;
use std::collections::{BTreeMap, BTreeSet};
use type_data::CompletedType;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    pub code: Option<&'static str>,
    pub source: n::SourceRange,
    pub message: String,
}

#[derive(Debug)]
pub struct DiagnosticNote {
    pub source: n::SourceRange,
    pub message: String,
}

pub mod codes {
    use diagnostic::ELAB_BASE;

    pub const TYPE_MISMATCH: u32 = ELAB_BASE + 1;

    pub const UNRESOLVED_TYPE_EQUALITY: u32 = ELAB_BASE + 2;

    pub const TYPE_REQUIREMENT_UNSATISFIED: u32 = ELAB_BASE + 3;

    pub const TYPE_REQUIREMENT_UNRESOLVED: u32 = ELAB_BASE + 4;

    pub const TRAIT_BOUND_UNSATISFIED: u32 = ELAB_BASE + 5;

    pub const COHERENCE_OVERLAP: u32 = ELAB_BASE + 6;

    pub const CALL_INFERENCE: u32 = ELAB_BASE + 7;

    pub const ARGUMENT_MISMATCH: u32 = ELAB_BASE + 8;

    pub const METHOD_RESOLUTION: u32 = ELAB_BASE + 9;

    pub const FIELD_ACCESS: u32 = ELAB_BASE + 10;

    pub const OPERATOR: u32 = ELAB_BASE + 11;

    pub const LITERAL: u32 = ELAB_BASE + 12;

    pub const REFINEMENT: u32 = ELAB_BASE + 13;

    pub const EFFECT: u32 = ELAB_BASE + 14;

    pub const SPLICE: u32 = ELAB_BASE + 15;

    pub const ITERATION: u32 = ELAB_BASE + 16;

    pub const DERIVATION: u32 = ELAB_BASE + 17;

    pub const DYNAMIC_INSTANCE: u32 = ELAB_BASE + 18;

    pub const ILL_FORMED_TYPE: u32 = ELAB_BASE + 19;
}

#[derive(Debug)]
pub struct Error {
    pub code: Option<u32>,
    pub source: n::SourceRange,
    pub message: String,
    pub primary_label: Option<String>,
    pub notes: Vec<DiagnosticNote>,
    pub helps: Vec<String>,
    needs_context: bool,
    needs_tactic: bool,
    // Signature preparation may retry this error only after other atoms add
    // evidence or another call supplies inputs. It does not identify a waiter.
    retry_after_capability_progress: bool,
    incompatible_context: bool,
}

impl Error {
    pub fn with_code(mut self, code: u32) -> Self {
        self.code = Some(code);
        self
    }

    pub fn with_primary_label(mut self, label: impl Into<String>) -> Self {
        self.primary_label = Some(label.into());
        self
    }

    pub fn with_note(mut self, source: n::SourceRange, message: impl Into<String>) -> Self {
        self.notes.push(DiagnosticNote {
            source,
            message: message.into(),
        });
        self
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.helps.push(help.into());
        self
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}..{}: {}",
            self.source.start, self.source.end, self.message
        )?;
        for note in &self.notes {
            write!(
                f,
                "\n  note: {}..{}: {}",
                note.source.start, note.source.end, note.message
            )?;
        }
        for help in &self.helps {
            write!(f, "\n  help: {help}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

fn source(span: Span) -> n::SourceRange {
    n::SourceRange {
        start: span.lo().0,
        end: span.hi().0,
    }
}

fn error(span: Span, message: impl Into<String>) -> Error {
    Error {
        code: None,
        source: source(span),
        message: message.into(),
        primary_label: None,
        notes: Vec::new(),
        helps: Vec::new(),
        needs_context: false,
        needs_tactic: false,
        retry_after_capability_progress: false,
        incompatible_context: false,
    }
}

fn capability_query_error(span: Span, cause: nir::NominalAdmissionError) -> Error {
    Error {
        retry_after_capability_progress: matches!(cause, nir::NominalAdmissionError::Unresolved(_)),
        ..error(span, cause.to_string())
    }
}

// Only missing inference inputs are resumable. Semantic errors and solver
// exhaustion remain errors, never alternative evidence for another candidate.
fn context_error(span: Span, message: impl Into<String>) -> Error {
    Error {
        needs_context: true,
        ..error(span, message)
    }
}

// A known expression shape cannot inhabit the supplied context. This is
// distinct from missing inference inputs and from semantic/budget failures.
fn incompatible_context(span: Span, message: impl Into<String>) -> Error {
    Error {
        incompatible_context: true,
        ..error(span, message)
    }
}

fn call_inference_error(span: Span, cause: crate::calls::Error) -> Error {
    let pending = matches!(
        cause,
        crate::calls::Error::NeedsContext
            | crate::calls::Error::Obligations(crate::obligations::Error::Inference(
                crate::InferenceError::Unresolved(_)
            ))
    );
    Error {
        needs_context: pending,
        ..error(span, format!("generic call inference failed: {cause}"))
            .with_code(codes::CALL_INFERENCE)
            .with_primary_label(format!("{cause}"))
    }
}

fn p(value: P) -> Term {
    Term::Primitive(value)
}

fn local(id: hir::HirId) -> n::LocalId {
    n::LocalId {
        owner: id.owner.def_id.raw(),
        index: id.local_id.raw(),
    }
}

fn semantic_package(identities: &BTreeMap<u32, u64>, source: u32) -> u64 {
    identities
        .get(&source)
        .copied()
        .unwrap_or(u64::from(source))
}

fn merge_span_intervals(mut spans: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    spans.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (lo, hi) in spans {
        if let Some(last) = merged.last_mut()
            && lo <= last.1
        {
            if hi > last.1 {
                last.1 = hi;
            }
        } else {
            merged.push((lo, hi));
        }
    }
    merged
}

fn intervals_contain(intervals: &[(u32, u32)], lo: u32, hi: u32) -> bool {
    let idx = intervals.partition_point(|&(start, _)| start <= lo);
    idx > 0 && intervals[idx - 1].1 >= hi
}

fn intervals_overlap(intervals: &[(u32, u32)], lo: u32, hi: u32) -> bool {
    let idx = intervals.partition_point(|&(_, end)| end < lo);
    idx < intervals.len() && intervals[idx].0 <= hi
}

fn declaration(
    package: &hir::Package<'_>,
    identities: &BTreeMap<u32, u64>,
    owner: OwnerId,
) -> DeclarationId {
    let definition = package.owner_definition(owner);
    DeclarationId {
        package: semantic_package(identities, definition.map_or(0, |id| id.pkg)),
        // Clause parameters already use resolver identities. Keep declarations
        // in that same namespace; dense HIR owners can collide with parameters.
        local: definition.map_or(owner.def_id.raw(), |id| id.index),
    }
}

fn is_never(ty: &Term) -> bool {
    *ty == p(P::Never)
}

pub fn elaborate(package: &hir::Package<'_>) -> Result<n::Package, Error> {
    elaborate_in_package(package, 0)
}

pub fn elaborate_with_warnings(
    package: &hir::Package<'_>,
) -> Result<(n::Package, Vec<Warning>), Error> {
    let mut invocation_steps = default_elaboration_steps(1);
    let identities = BTreeMap::from([(0, 0)]);
    elaborate_with_attributes_incremental(
        package,
        &identities,
        &Protocols::default(),
        None,
        false,
        &mut invocation_steps,
        &IncrementalOptions::default(),
    )
    .map(|(program, _, _, warnings, _)| (program, warnings))
}

/// The driver supplies a stable build/package identity. HIR owner IDs remain
/// local; semantic declarations and rigids carry this identity from creation.
pub fn elaborate_in_package(
    package: &hir::Package<'_>,
    package_identity: u64,
) -> Result<n::Package, Error> {
    elaborate_packages(package, &BTreeMap::from([(0, package_identity)]))
}

/// Elaborate a combined HIR collection while preserving each owner's package.
pub fn elaborate_packages(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
) -> Result<n::Package, Error> {
    elaborate_packages_with_protocols(package, package_identities, &Protocols::default())
}

/// Snapshot of a source file's line table for compile-time call-site descriptions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallSourceFile {
    pub name: String,
    pub start_pos: u32,
    pub end_pos: u32,
    pub lines: std::sync::OnceLock<Vec<u32>>,
    pub src: Option<std::sync::Arc<str>>,
}

impl CallSourceFile {
    pub fn lines(&self) -> &[u32] {
        self.lines.get_or_init(|| {
            self.src.as_deref().map_or_else(
                || vec![self.start_pos],
                |text| {
                    std::iter::once(self.start_pos)
                        .chain(
                            text.match_indices('\n')
                                .map(|(idx, _)| self.start_pos.saturating_add(idx as u32 + 1)),
                        )
                        .collect()
                },
            )
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallSourceLocator {
    pub files: Vec<CallSourceFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CallSiteLocation {
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub byte_start: usize,
    pub byte_end: usize,
    pub expansion_id: i128,
}

impl std::fmt::Display for CallSiteLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(call-site-location (file {:?}) (line {}) (column {}) (bytes {} {}) (expansion-id {}))",
            self.file, self.line, self.column, self.byte_start, self.byte_end, self.expansion_id
        )
    }
}

impl CallSiteLocation {
    pub(super) fn fallback(span: Span) -> Self {
        Self {
            file: "<unknown>".to_string(),
            line: 0,
            column: 0,
            byte_start: span.lo().0 as usize,
            byte_end: span.hi().0 as usize,
            expansion_id: -1,
        }
    }
}

impl CallSourceLocator {
    pub(super) fn locate(&self, span: Span) -> CallSiteLocation {
        let lo = span.lo().0;
        let hi = span.hi().0.max(lo);
        let Some(sf) = self
            .files
            .iter()
            .find(|file| file.start_pos <= lo && lo <= file.end_pos)
        else {
            return CallSiteLocation::fallback(span);
        };
        let lines = sf.lines();
        let line = lines.partition_point(|&start| start <= lo).max(1) as u32;
        let line_start = lines
            .get((line - 1) as usize)
            .copied()
            .unwrap_or(sf.start_pos);
        let rel_line = line_start.saturating_sub(sf.start_pos) as usize;
        let rel_lo = lo.saturating_sub(sf.start_pos) as usize;
        let column = sf
            .src
            .as_deref()
            .and_then(|text| text.get(rel_line..rel_lo))
            .map_or_else(
                || lo.saturating_sub(line_start) + 1,
                |slice| (slice.chars().count() + 1) as u32,
            );
        CallSiteLocation {
            file: sf.name.clone(),
            line,
            column,
            byte_start: lo.saturating_sub(sf.start_pos) as usize,
            byte_end: hi.saturating_sub(sf.start_pos) as usize,
            expansion_id: -1,
        }
    }
}

/// Trusted, package-qualified language-item identities supplied by the driver.
/// Source names never designate these protocols implicitly.
#[derive(Clone, Debug, Default)]
pub struct Protocols {
    /// Independent limit for final package dispatch preparation.
    pub dispatch_fuel: Option<usize>,
    /// Explicit authority to implement compiler builtin types, by semantic package ID.
    pub builtin_implementation_packages: BTreeSet<u64>,
    /// Canonical package names by semantic package identity.
    pub package_names: BTreeMap<u64, String>,
    /// Canonical SemVer 2.0.0 versions by semantic package identity.
    pub package_versions: BTreeMap<u64, String>,
    /// Source file line map snapshot for `ImplicitPassing` call descriptions.
    pub source_locator: Option<std::sync::Arc<CallSourceLocator>>,
    /// Explicit build modes by source semantic package identity. Empty means
    /// unavailable, never an implicit host/debug configuration.
    pub build_modes: BTreeMap<u64, String>,
    /// Host pipeline targets selected by the originating source package.
    pub build_targets: BTreeMap<u64, build_context::Target>,
    /// Immutable source-qualified dependency metadata supplied by the driver.
    pub build_metadata: Option<std::sync::Arc<build_context::Metadata>>,
    /// Explicit target operation declaration and variant, resolved by the driver.
    pub host_fma: Option<(DeclarationId, String)>,
    pub host_sqrt: Option<(DeclarationId, String)>,
    pub host_copysign: Option<(DeclarationId, String)>,
    pub comptime_intrinsics: Vec<((DeclarationId, String), nir::intrinsics::Operation)>,
    pub host_intrinsics: Vec<((DeclarationId, String), nir::intrinsics::Operation)>,
    pub clone: Option<DeclarationId>,
    pub copy: Option<DeclarationId>,
    pub default_trait: Option<DeclarationId>,
    pub drop: Option<DeclarationId>,
    pub index: Option<DeclarationId>,
    pub index_mut: Option<DeclarationId>,
    pub space_apply: Option<DeclarationId>,
    pub comptime_index: Option<DeclarationId>,
    pub iterator: Option<DeclarationId>,
    pub into_iterator: Option<DeclarationId>,
    pub variadic_collector: Option<DeclarationId>,
    pub try_variadic_collector: Option<DeclarationId>,
    pub extended_variadic_collector: Option<DeclarationId>,
    pub ordering: Option<DeclarationId>,
    pub equality: Option<DeclarationId>,
    pub comptime_ordering: Option<DeclarationId>,
    pub comptime_equality: Option<DeclarationId>,
    pub list_pattern: Option<DeclarationId>,
    pub comptime_list_pattern: Option<DeclarationId>,
    pub stable_list_pattern: Option<DeclarationId>,
    pub list_pattern_endless: Option<DeclarationId>,
    pub stable_list_pattern_endless: Option<DeclarationId>,
    pub range_full: Option<DeclarationId>,
    pub range_from: Option<DeclarationId>,
    pub range_to: Option<DeclarationId>,
    pub range_to_inclusive: Option<DeclarationId>,
    pub range: Option<DeclarationId>,
    pub range_inclusive: Option<DeclarationId>,
    pub range_end: Option<DeclarationId>,
    pub range_pattern: Option<DeclarationId>,
    pub stable_range_pattern: Option<DeclarationId>,
    pub concat: Option<DeclarationId>,
    pub comptime_concat: Option<DeclarationId>,
    pub concat_pattern: Option<DeclarationId>,
    pub stable_concat_pattern: Option<DeclarationId>,
    pub map_pattern: Option<DeclarationId>,
    pub stable_map_pattern: Option<DeclarationId>,
    pub struct_pattern: Option<DeclarationId>,
    pub stable_struct_pattern: Option<DeclarationId>,
    pub type_pattern: Option<DeclarationId>,
    pub literal_into: Option<DeclarationId>,
    pub implies: Option<DeclarationId>,
    pub comptime_implies: Option<DeclarationId>,
    pub handle_error: Option<DeclarationId>,
    pub handle_effect: Option<DeclarationId>,
    pub handle_capturing_effect: Option<DeclarationId>,
    pub async_handle: Option<DeclarationId>,
    pub deref: Option<DeclarationId>,
    pub deref_mut: Option<DeclarationId>,
    pub reference: Option<DeclarationId>,
    pub as_cell: Option<DeclarationId>,
    pub implicit_passing: Option<DeclarationId>,
    pub call_context: Option<DeclarationId>,
    pub call_description: Option<DeclarationId>,
    pub source_span: Option<DeclarationId>,
    pub arithmetic: [Option<DeclarationId>; 7],
    pub compound_arithmetic: [Option<DeclarationId>; 5],
    pub comptime_compound_arithmetic: [Option<DeclarationId>; 5],
    pub comptime_arithmetic: [Option<DeclarationId>; 7],
    pub splice: Option<DeclarationId>,
    pub meta_list: Option<DeclarationId>,
    pub tuple: Option<DeclarationId>,
    pub array: Option<DeclarationId>,
    pub maybe_uninit_storage: Option<DeclarationId>,
    pub manually_drop_storage: Option<DeclarationId>,
}

impl Protocols {
    pub fn host_bindings(
        &self,
    ) -> impl Iterator<Item = (&(DeclarationId, String), nir::intrinsics::Operation)> {
        use nir::intrinsics::Operation;
        [
            (&self.host_fma, Operation::FusedMultiplyAdd),
            (&self.host_sqrt, Operation::SquareRoot),
            (&self.host_copysign, Operation::CopySign),
        ]
        .into_iter()
        .filter_map(|(binding, operation)| binding.as_ref().map(|binding| (binding, operation)))
        .chain(
            self.host_intrinsics
                .iter()
                .map(|(binding, operation)| (binding, *operation)),
        )
    }
}

fn hir_type_contains_placeholder(expr: &Expr<'_>) -> bool {
    match &expr.kind {
        H::TyPlaceholder => true,
        H::TyPtr(inner)
        | H::TyOptional(inner)
        | H::TyTraitObject(inner)
        | H::LiftType(inner)
        | H::TakeOld(inner)
        | H::TakeCell(inner)
        | H::TakeBitVec(inner)
        | H::TakeTagName(inner)
        | H::TakeAttribute(inner)
        | H::TakeIntrinsic(inner)
        | H::TakeTupleEnumerate(inner)
        | H::TakeTupleIndexed(inner)
        | H::TypeOf(inner)
        | H::MultiDeref(inner)
        | H::Defer(inner) => hir_type_contains_placeholder(inner),
        H::TyClosure(a, b)
        | H::TyFnArrow(a, b)
        | H::ErrorQualifiedType(a, b)
        | H::EffectQualifiedType(a, b)
        | H::TraitBound(a, b)
        | H::Cast(a, b) => hir_type_contains_placeholder(a) || hir_type_contains_placeholder(b),
        H::RefinedType { requirement, base } => {
            hir_type_contains_placeholder(requirement) || hir_type_contains_placeholder(base)
        }
        H::ReachabilityQualifiedType { targets, inner } => {
            hir_type_contains_placeholder(inner)
                || targets.iter().any(hir_type_contains_placeholder)
        }
        H::TakeRefCell { target, range } => {
            hir_type_contains_placeholder(target)
                || range.is_some_and(hir_type_contains_placeholder)
        }
        H::TyFn(params)
        | H::TyComptimeFn(params)
        | H::TyModifiedFn(_, params)
        | H::TyNFFn(params) => params.iter().any(|p| match p.kind {
            TyParamKind::Positional(ty)
            | TyParamKind::PositionalDependencyCatched(_, ty)
            | TyParamKind::Optional(_, ty, _)
            | TyParamKind::Varadic(_, ty) => hir_type_contains_placeholder(ty),
            TyParamKind::Itself { .. } | TyParamKind::Case(_) => false,
        }),
        H::Tuple(elems) | H::List(elems) => elems.iter().any(hir_type_contains_placeholder),
        H::Path(path) => path.segments.iter().any(|seg| {
            seg.args.iter().any(|arg| match arg {
                hir::common::Arg::Positional(e)
                | hir::common::Arg::Named(_, e)
                | hir::common::Arg::Expand(e)
                | hir::common::Arg::Implicit(e)
                | hir::common::Arg::PostLambda(e) => hir_type_contains_placeholder(e),
            })
        }),
        H::Application(callee, args)
        | H::ExtendedApplication(callee, args)
        | H::NFApplication(callee, args)
        | H::Index(callee, args) => {
            hir_type_contains_placeholder(callee)
                || args.iter().any(|arg| match arg {
                    hir::common::Arg::Positional(e)
                    | hir::common::Arg::Named(_, e)
                    | hir::common::Arg::Expand(e)
                    | hir::common::Arg::Implicit(e)
                    | hir::common::Arg::PostLambda(e) => hir_type_contains_placeholder(e),
                })
        }
        _ => false,
    }
}

/// Metadata for a named implementation (`impl:name` / `derive:name`), stored
/// separately from the global implicit `ImplSlot` / `BlanketList` indices and
/// dispatched explicitly via `.as(name)`.
#[derive(Clone, Debug)]
pub struct NamedImplInfo {
    pub name: String,
    pub owner: OwnerId,
    pub declaration: DeclarationId,
    pub interface: Option<DeclarationId>,
    pub interface_arguments: Vec<Term>,
    pub subject: Term,
    pub type_parameters: Vec<DeclarationId>,
    pub parameter_types: Vec<Term>,
    pub requirements: Vec<n::TypePredicate>,
    pub capabilities: Vec<n::TraitRequirement>,
    pub phase: hir::ImplementationPhase,
    pub methods: Vec<(String, DeclarationId)>,
}

pub use incremental::{
    CachedUpstreamBodies, CachedUpstreamFunction, HirChangeKind, HirChangeSet, IncrementalOptions,
    compute_package_item_hashes, decode_cached_upstream_bodies, decode_cached_upstream_bodies_lazy,
    decode_cached_upstream_bodies_lazy_with_options, diff_hir_changes,
    encode_cached_upstream_bodies,
};

pub fn elaborate_packages_with_protocols(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
) -> Result<n::Package, Error> {
    elaborate_packages_for_target(package, package_identities, protocols, None)
}

/// Default allowance for checking a source world, scaled by its package count.
pub(crate) fn default_elaboration_steps(package_count: usize) -> u64 {
    const STEPS_PER_PACKAGE: u64 = 12_800_000_000;
    STEPS_PER_PACKAGE.saturating_mul((package_count as u64).max(1))
}

pub fn elaborate_packages_for_target(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
) -> Result<n::Package, Error> {
    elaborate_packages_incremental(
        package,
        package_identities,
        protocols,
        target,
        &IncrementalOptions::default(),
    )
}

pub fn elaborate_packages_incremental(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
    incremental: &IncrementalOptions,
) -> Result<n::Package, Error> {
    elaborate_packages_incremental_with_cache(
        package,
        package_identities,
        protocols,
        target,
        incremental,
    )
    .map(|(program, _)| program)
}

pub fn elaborate_packages_incremental_with_cache(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
    incremental: &IncrementalOptions,
) -> Result<(n::Package, Option<CachedUpstreamBodies>), Error> {
    let mut invocation_steps = default_elaboration_steps(package_identities.len());
    elaborate_packages_with_invocation_budget_incremental_with_cache(
        package,
        package_identities,
        protocols,
        target,
        &mut invocation_steps,
        incremental,
    )
}

pub fn elaborate_packages_incremental_with_cache_and_warnings(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
    incremental: &IncrementalOptions,
) -> Result<(n::Package, Option<CachedUpstreamBodies>, Vec<Warning>), Error> {
    elaborate_packages_incremental_with_catalog(
        package,
        package_identities,
        protocols,
        target,
        incremental,
    )
    .map(|(program, cache, warnings, _)| (program, cache, warnings))
}

pub fn elaborate_packages_incremental_with_catalog(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
    incremental: &IncrementalOptions,
) -> Result<
    (
        n::Package,
        Option<CachedUpstreamBodies>,
        Vec<Warning>,
        crate::materialization::PreparedCatalog,
    ),
    Error,
> {
    let mut invocation_steps = default_elaboration_steps(package_identities.len());
    elaborate_with_attributes_incremental(
        package,
        package_identities,
        protocols,
        target,
        false,
        &mut invocation_steps,
        incremental,
    )
    .map(|(program, _, cache, warnings, catalog)| (program, cache, warnings, catalog))
}

/// Share required comptime invocation/preparation fuel across elaborations.
/// This is not a budget for PTC, template expansion or every semantic pass.
/// Errors preserve consumed work; no fresh invocation allowance is created.
pub fn elaborate_packages_with_invocation_budget(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
    invocation_steps: &mut u64,
) -> Result<n::Package, Error> {
    elaborate_packages_with_invocation_budget_incremental(
        package,
        package_identities,
        protocols,
        target,
        invocation_steps,
        &IncrementalOptions::default(),
    )
}

pub fn elaborate_packages_with_invocation_budget_incremental(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
    invocation_steps: &mut u64,
    incremental: &IncrementalOptions,
) -> Result<n::Package, Error> {
    elaborate_packages_with_invocation_budget_incremental_with_cache(
        package,
        package_identities,
        protocols,
        target,
        invocation_steps,
        incremental,
    )
    .map(|(program, _)| program)
}

pub fn elaborate_packages_with_invocation_budget_incremental_with_cache(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
    invocation_steps: &mut u64,
    incremental: &IncrementalOptions,
) -> Result<(n::Package, Option<CachedUpstreamBodies>), Error> {
    elaborate_with_attributes_incremental(
        package,
        package_identities,
        protocols,
        target,
        false,
        invocation_steps,
        incremental,
    )
    .map(|(program, _, cache, _, _)| (program, cache))
}

enum ElaborationMode<'r> {
    Full,
    InspectAttributes,
    ResolveDerivationDefaults {
        resolved_defaults: &'r mut BTreeMap<(OwnerId, u32), OwnerId>,
        validated_deriver_attrs: &'r mut BTreeSet<OwnerId>,
    },
}

fn elaborate_with_attributes(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
    inspect_attributes: bool,
    invocation_steps: &mut u64,
) -> Result<(n::Package, Vec<attributes::EvaluatedAttribute>), Error> {
    elaborate_with_attributes_incremental(
        package,
        package_identities,
        protocols,
        target,
        inspect_attributes,
        invocation_steps,
        &IncrementalOptions::default(),
    )
    .map(|(program, attrs, _, _, _)| (program, attrs))
}

/// Expand `ItemKind::Derive` items inside a closed-upstream HIR package prefix
/// while preserving all `ItemKind::Deriver` strategies so downstream packages
/// can still derive from them. Returns `Ok(None)` when the upstream prefix
/// contains no `ItemKind::Derive` items (or contains unexpanded function
/// templates that must expand against the full package).
pub fn expand_upstream_derivations<'h>(
    package: &hir::Package<'h>,
    arena: &'h hir::HirArena,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
) -> Result<Option<hir::Package<'h>>, Error> {
    let has_derive = package
        .owners()
        .any(|(_, info)| matches!(info.node.expect_item().kind, ItemKind::Derive(_)));
    if !has_derive {
        return Ok(None);
    }
    if package
        .pending_semantics
        .iter()
        .any(|(_, feature)| feature == "function template expansion")
    {
        return Ok(None);
    }
    let mut steps = default_elaboration_steps(package_identities.len());
    let invocation_steps = &mut steps;
    let has_unselected_derive = package.owners().any(|(_, info)| {
        matches!(
            &info.node.expect_item().kind,
            ItemKind::Derive(request) if request.targets.iter().any(|t| t.strategy.is_none())
        )
    });
    let has_derivation_attrs = package.definition_attributes.iter().any(|attribute| {
        let target_owner = match attribute.target {
            hir::AttributeTarget::Definition(owner) => owner,
            hir::AttributeTarget::Member(id) => id.owner,
        };
        matches!(
            package.item(target_owner).map(|item| &item.kind),
            Some(ItemKind::Deriver(_) | ItemKind::Derive(_))
        )
    });
    let mut resolved_defaults = BTreeMap::new();
    let mut validated_deriver_attrs = BTreeSet::new();
    if has_unselected_derive || has_derivation_attrs {
        elaborate_in_mode(
            package,
            package_identities,
            protocols,
            target,
            ElaborationMode::ResolveDerivationDefaults {
                resolved_defaults: &mut resolved_defaults,
                validated_deriver_attrs: &mut validated_deriver_attrs,
            },
            invocation_steps,
            &IncrementalOptions::default(),
        )?;
    }
    let mut expand_fuel = usize::try_from(*invocation_steps)
        .unwrap_or(usize::MAX)
        .min(4_000_000);
    let expanded = derivation::expand_with_options(
        package,
        arena,
        &resolved_defaults,
        &validated_deriver_attrs,
        None,
        &mut expand_fuel,
        true,
    )
    .map_err(|failure| derivation::with_context(package, failure))?;
    Ok(Some(expanded))
}

fn elaborate_with_attributes_incremental(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
    inspect_attributes: bool,
    invocation_steps: &mut u64,
    incremental: &IncrementalOptions,
) -> Result<
    (
        n::Package,
        Vec<attributes::EvaluatedAttribute>,
        Option<CachedUpstreamBodies>,
        Vec<Warning>,
        crate::materialization::PreparedCatalog,
    ),
    Error,
> {
    let _root_timing = crate::timings::root_scope();
    let mode = if inspect_attributes {
        ElaborationMode::InspectAttributes
    } else {
        ElaborationMode::Full
    };
    elaborate_in_mode(
        package,
        package_identities,
        protocols,
        target,
        mode,
        invocation_steps,
        incremental,
    )
}

fn elaborate_in_mode(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
    mode: ElaborationMode<'_>,
    invocation_steps: &mut u64,
    incremental: &IncrementalOptions,
) -> Result<
    (
        n::Package,
        Vec<attributes::EvaluatedAttribute>,
        Option<CachedUpstreamBodies>,
        Vec<Warning>,
        crate::materialization::PreparedCatalog,
    ),
    Error,
> {
    if package
        .pending_semantics
        .iter()
        .any(|(_, feature)| feature == "function template expansion")
    {
        let arena = hir::HirArena::new();
        let expanded = {
            let _t = crate::timings::phase("01.function_templates_expand");
            function_templates::expand(package, &arena)?
        };
        return elaborate_in_mode(
            &expanded,
            package_identities,
            protocols,
            target,
            mode,
            invocation_steps,
            incremental,
        );
    }
    let mut skip_verified_upstream_derivations = false;
    if matches!(mode, ElaborationMode::Full)
        && package
            .pending_semantics
            .iter()
            .any(|(_, feature)| feature == "derivation expansion")
    {
        let mut resolved_defaults = BTreeMap::new();
        let mut validated_deriver_attrs = BTreeSet::new();
        let upstream_end = world_cache::compute_upstream_owner_end(
            package,
            package_identities,
            &incremental.upstream_packages,
        );
        let world_matches_upstream = upstream_end.is_some_and(|end| {
            incremental
                .cached_upstream_bodies
                .as_ref()
                .and_then(|c| c.world_derivation_meta())
                .is_some_and(|(w_end, w_pkgs, _, _)| {
                    w_end == end && *w_pkgs == incremental.verified_upstream_packages
                })
        });
        if incremental.check_only_reachable_upstream
            && world_matches_upstream
            && let Some(end) = upstream_end
        {
            let has_any_derive_or_downstream_deriver = package.owners().any(|(owner, info)| {
                matches!(info.node.expect_item().kind, ItemKind::Derive(_))
                    || (owner.def_id.raw() >= end
                        && matches!(info.node.expect_item().kind, ItemKind::Deriver(_)))
            });
            let has_downstream_derivation_attrs =
                package.definition_attributes.iter().any(|attribute| {
                    let target_owner = match attribute.target {
                        hir::AttributeTarget::Definition(owner) => owner,
                        hir::AttributeTarget::Member(id) => id.owner,
                    };
                    target_owner.def_id.raw() >= end
                        && matches!(
                            package.item(target_owner).map(|item| &item.kind),
                            Some(ItemKind::Deriver(_) | ItemKind::Derive(_))
                        )
                });
            if !has_any_derive_or_downstream_deriver && !has_downstream_derivation_attrs {
                skip_verified_upstream_derivations = true;
            }
        }
        if !skip_verified_upstream_derivations {
            let has_unselected_derive = package.owners().any(|(_, info)| {
                matches!(
                    &info.node.expect_item().kind,
                    ItemKind::Derive(request) if request.targets.iter().any(|t| t.strategy.is_none())
                )
            });
            let has_derivation_attrs = package.definition_attributes.iter().any(|attribute| {
                let target_owner = match attribute.target {
                    hir::AttributeTarget::Definition(owner) => owner,
                    hir::AttributeTarget::Member(id) => id.owner,
                };
                matches!(
                    package.item(target_owner).map(|item| &item.kind),
                    Some(ItemKind::Deriver(_) | ItemKind::Derive(_))
                )
            });
            let reused_upstream_derivations = if let Some(end) = upstream_end
                && let Some((w_end, w_pkgs, w_defaults, w_attrs)) = incremental
                    .cached_upstream_bodies
                    .as_ref()
                    .and_then(|c| c.world_derivation_meta())
                && w_end == end
                && *w_pkgs == incremental.verified_upstream_packages
            {
                let has_downstream_unselected_derive = package.owners().any(|(owner, info)| {
                    owner.def_id.raw() >= end
                        && matches!(
                            &info.node.expect_item().kind,
                            ItemKind::Derive(request) if request.targets.iter().any(|t| t.strategy.is_none())
                        )
                });
                let has_downstream_derivation_attrs =
                    package.definition_attributes.iter().any(|attribute| {
                        let target_owner = match attribute.target {
                            hir::AttributeTarget::Definition(owner) => owner,
                            hir::AttributeTarget::Member(id) => id.owner,
                        };
                        target_owner.def_id.raw() >= end
                            && matches!(
                                package.item(target_owner).map(|item| &item.kind),
                                Some(ItemKind::Deriver(_) | ItemKind::Derive(_))
                            )
                    });
                if !has_downstream_unselected_derive && !has_downstream_derivation_attrs {
                    resolved_defaults = w_defaults.clone();
                    validated_deriver_attrs = w_attrs.clone();
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !reused_upstream_derivations && (has_unselected_derive || has_derivation_attrs) {
                let _t = crate::timings::phase("02.derivation_resolve_defaults");
                elaborate_in_mode(
                    package,
                    package_identities,
                    protocols,
                    target.clone(),
                    ElaborationMode::ResolveDerivationDefaults {
                        resolved_defaults: &mut resolved_defaults,
                        validated_deriver_attrs: &mut validated_deriver_attrs,
                    },
                    invocation_steps,
                    incremental,
                )?;
            }
            let arena = hir::HirArena::new();
            let mut expand_fuel = usize::try_from(*invocation_steps)
                .unwrap_or(usize::MAX)
                .min(4_000_000);
            let expanded = {
                let _t = crate::timings::phase("03.derivation_expand");
                let skip_verified_unused = (!incremental.verified_upstream_packages.is_empty())
                    .then_some((package_identities, &incremental.verified_upstream_packages));
                derivation::expand(
                    package,
                    &arena,
                    &resolved_defaults,
                    &validated_deriver_attrs,
                    skip_verified_unused,
                    &mut expand_fuel,
                )
                .map_err(|failure| derivation::with_context(package, failure))?
            };
            let mut full_result = elaborate_in_mode(
                &expanded,
                package_identities,
                protocols,
                target,
                ElaborationMode::Full,
                invocation_steps,
                incremental,
            )
            .map_err(|failure| derivation::with_context(package, failure))?;
            if let Some(end) = upstream_end
                && let Some(bodies) = full_result.2.as_mut()
                && let Some(world_arc) = bodies.declaration_world.as_mut()
            {
                let world = std::sync::Arc::make_mut(world_arc);
                world.derivation_defaults = resolved_defaults
                    .into_iter()
                    .filter(|((owner, _), _)| owner.def_id.raw() < end)
                    .collect();
                world.validated_deriver_attrs = validated_deriver_attrs
                    .into_iter()
                    .filter(|k| k.def_id.raw() < end)
                    .collect();
            }
            return Ok(full_result);
        }
    }
    let allow_derivation_pending =
        !matches!(mode, ElaborationMode::Full) || skip_verified_upstream_derivations;
    if let Some((span, feature)) = package.pending_semantics.iter().find(|(_, feature)| {
        !(allow_derivation_pending && feature == "derivation expansion")
            && !matches!(
                feature.as_str(),
                "definition attribute"
                    | "definition configuration"
                    | "struct member attribute"
                    | "enum variant attribute"
            )
    }) {
        return Err(error(
            *span,
            format!(
                "elaboration is not implemented for {}",
                if feature == "definition attribute" {
                    "definition attribute or modifier"
                } else {
                    feature
                }
            ),
        ));
    }
    if matches!(mode, ElaborationMode::Full) && package.definition_attributes.is_empty() {
        if let Some((span, feature)) = package.pending_semantics.iter().find(|(_, feature)| {
            matches!(
                feature.as_str(),
                "definition attribute"
                    | "definition configuration"
                    | "struct member attribute"
                    | "enum variant attribute"
            )
        }) {
            return Err(error(
                *span,
                format!("elaboration is not implemented for {feature} without structured metadata"),
            ));
        }
    }
    let mut checker = {
        let _t = crate::timings::phase("04.checker_init");
        let source_declarations = source_declarations::SourceDeclarations::new(
            package,
            package_identities,
            invocation_steps,
        )?;
        let (definition_attributes, attribute_demands) =
            attributes::index_suppliers(package, package_identities, invocation_steps)?;
        let package_metadata = build_package_metadata(package, package_identities, protocols)?;
        Box::new(Checker {
        declared_theory: source_declarations.nominal_context.clone(),
        source_declarations,
        package_metadata: CowArc::new(package_metadata),
        declaration_paths: std::sync::Arc::new(std::sync::OnceLock::new()),
        short_name_counts: std::sync::Arc::new(std::sync::OnceLock::new()),
        clause_param_names: std::sync::Arc::new(std::sync::OnceLock::new()),
        definition_identities: package
            .next_definition_index()
            .max(u32::try_from(package.num_defs()).unwrap_or(u32::MAX))
            .into(),
        delivered_types: BTreeMap::new(),
        target,
        protocols: protocols.clone(),
        comptime_callee_result: None,
        operand_scope: None,
        structural_result_context: None,
        package_identities: package_identities.clone(),
        package,
        effect_parents: CowArc::new(
            package
                .owners()
                .flat_map(|(owner, info)| match &info.node.expect_item().kind {
                    ItemKind::EffectGroup(group) => group
                        .operations
                        .iter()
                        .map(|operation| (*operation, owner))
                        .collect::<Vec<_>>(),
                    _ => Vec::new(),
                })
                .collect(),
        ),
        signatures: CowArc::default(),
        open_functions: CowArc::default(),
        open_trait_forwarders: BTreeSet::new(),
        active_open_definitions: BTreeSet::new(),
        observing_call_results: BTreeSet::new(),
        closed_const_regions: BTreeMap::new(),
        open_instantiation_depth: 0,
        open_instance: None,
        open_instance_capabilities: None,
        generated_functions: Default::default(),
        comptime_fn_local_owners: CowArc::new(local_defs::collect_comptime_fn_local_owners(package)),
        local_type_bindings: BTreeMap::new(),
        local_def_template_bindings: BTreeMap::new(),
        local_def_clause_captures: BTreeMap::new(),
        local_def_clause_capture_locals: BTreeMap::new(),
        local_def_capture_types: BTreeMap::new(),
        local_def_instantiations: Vec::new(),
        published_local_implementations: Vec::new(),
        published_local_method_templates: BTreeMap::new(),
        ordinary_behavior_functions: Vec::new(),
        checking_open_behavior: false,
        in_unreachable_open_code: false,
        checking_default_behavior: false,
        default_behavior_functions: BTreeSet::new(),
        describing_open_spread: false,
        describing_open_call: false,
        ordinary_behavior_inputs: LocalBindings::default(),
        open_loop_transfers: BTreeMap::new(),
        pending_default_stability: Vec::new(),
        pending_predicate_stability: Vec::new(),
        active_signatures: BTreeSet::new(),
        refinements: Default::default(),
        definition_refinements: Default::default(),
        refinement_subjects: Vec::new(),
        pending_refinements: Vec::new(),
        executable_refinement_owner: None,
        interface_signatures: CowArc::default(),
        self_types: CowArc::default(),
        self_containers: CowArc::default(),
        trait_memberships: CowArc::default(),
        interfaces_ready: false,
        member_phases: CowArc::default(),
        packed_structs: BTreeMap::new(),
        packed_struct_sources: BTreeMap::new(),
        bit_packed_validation_ready: false,
        validated_bit_packed_instances: std::collections::HashSet::new(),
        warned_bit_packed_instances: checking_attempts::UndoHashSet::new(),
        warned_unreachable_match_arms: checking_attempts::UndoBTreeSet::new(),
        warnings: Vec::new(),
        volatile_storage: n::VolatileStorage::default(),
        layout_alignments: n::LayoutAlignments::default(),
        match_plans: checking_attempts::UndoMatchPlans::default(),
        active_body_declaration: None,
        active_implicit_call_site: None,
        list_pattern_infos: checking_attempts::UndoBTreeMap::new(),
        range_pattern_infos: checking_attempts::UndoBTreeMap::new(),
        bitvec_pattern_infos: checking_attempts::UndoBTreeMap::new(),
        case_pattern_infos: checking_attempts::UndoBTreeMap::new(),
        pattern_stable_cases: BTreeSet::new(),
        intrinsic_enums: BTreeSet::new(),
        direct_passing_effects: BTreeMap::new(),
        inherited_pure_methods: BTreeSet::new(),
        quote_fn_template_flags: BTreeMap::new(),
        checked_quote_fn_arms: BTreeMap::new(),
        quote_fn_arms_by_template: BTreeMap::new(),
        checked_pattern_functions: BTreeMap::new(),
        active_pattern_functions: BTreeSet::new(),
        pattern_fn_arm_targets: BTreeMap::new(),
        internal_return_empty_replacements: BTreeMap::new(),
        definition_attributes,
        member_attributes: CowArc::default(),
        attribute_demands,
        allow_packed_pointer_projection: false,
        unsafe_depth: 0,
        active_early_inherent: BTreeSet::new(),
        checking_method_contract: false,
        pending_contract_projections: Vec::new(),
        checked_traits: Default::default(),
        checked_implementations: TrackedImplementations::default(),
        base_required_traits: std::sync::RwLock::new(None),
        cached_normal_forms: std::sync::RwLock::new(None),
        observed_associated_types: Default::default(),
        implementation_positions: CowArc::default(),
        associated_initializers: CowArc::default(),
        implementation_relationships: CowArc::default(),
        complementary_associated: Vec::new(),
        active_associated_values: BTreeSet::new(),
        selected_associated_initializer: None,
        active_associated_signatures: BTreeSet::new(),
        declaration_projection_depth: 0,
        associated_definition_equations: CowArc::default(),
        associated_signature_values: CowArc::default(),
        implementation_index: crate::implementation::Index::for_builtin_packages(
            target,
            protocols.builtin_implementation_packages.iter().copied(),
        ),
        named_implementations: CowArc::default(),
        mounted_named_impls: BTreeMap::new(),
        tracked_build_keys: BTreeSet::new(),
        trait_parameter_types: CowArc::default(),
        parameter_domain_owners: CowArc::default(),
        nominal_input_prefixes: BTreeMap::new(),
        inherent_index: crate::implementation::InherentIndex::for_builtin_packages(
            target,
            protocols.builtin_implementation_packages.iter().copied(),
        ),
        type_parameters: TypeParametersMap::default(),
        normal_parameters: CowArc::default(),
        normal_input_prefixes: BTreeMap::new(),
        lexical_input_domains: CowArc::default(),
        lexical_input_plans: CowArc::default(),
        lexical_source_protocols: lexical_inputs::SourceProtocolIndex::new(package),
        lexical_dependency_steps: usize::try_from(default_elaboration_steps(
            package_identities.len(),
        ))
        .unwrap_or(usize::MAX),
        callable_type_inputs: BTreeMap::new(),
        open_staged_locals: BTreeSet::new(),
        open_member_locals: BTreeSet::new(),
        open_pending_callables: BTreeMap::new(),
        pending_initializer: None,
        signature_domains: CowArc::default(),
        default_input_scope: None,
        default_input_owner: None,
        requirements: CowArc::default(),
        result_guarantees: CowArc::default(),
        program_requirements: CowArc::default(),
        program_postconditions: CowArc::default(),
        program_decreases: CowArc::default(),
        program_outcomes: CowArc::default(),
        contract_boundaries: BTreeMap::new(),
        safety_contracts: n::SafetyContracts::default(),
        in_program_predicate: 0,
        in_spec_context: 0,
        spec_functions: BTreeMap::new(),
        active_spec_functions: BTreeSet::new(),
        checked_runtime_functions: CowArc::default(),
        active_source_bodies: BTreeSet::new(),
        old_scope: None,
        tactic_frame: None,
        capabilities: CowArc::default(),
        pending_type_uses: Some(Vec::new()),
        signature_type_uses: Vec::new(),
        checking_contract: false,
        numeric_defaults: true,
        signature_owner: None,
        open_definition_needs_instance: false,
        context: crate::ptc::Context::default(),
        defaults: CowArc::default(),
        locals: LocalBindings::default(),
        code_values: LocalBindings::default(),
        any_result_code_locals: BTreeSet::new(),
        template_code_values: CowArc::default(),
        pattern_codes: LocalBindings::default(),
        pattern_quote_pending: None,
        pattern_generators: CowArc::default(),
        code_generators: CowArc::default(),
        checking_constructor_operands: None,
        data_consumers: CowArc::default(),
        data_consumer_depth: 0,
        code_method_captures: BTreeMap::new(),
        code_method_targets: BTreeMap::new(),
        code_packet_nominals: BTreeSet::new(),
        computed_scalar_packets: BTreeSet::new(),
        generator_data: BTreeMap::new(),
        generator_cells: BTreeMap::new(),
        checking_code_generator: false,
        observing_factory_bodies: BTreeSet::new(),
        generator_schema_step: None,
        generator_layouts: None,
        generator_schema_invalidated: false,
        abstract_code_dependencies: BTreeMap::new(),
        in_code_body: false,
        inline_selection: None,
        inline_match_input: None,
        in_unselected_inline: false,
        unselected_prior_negations: Vec::new(),
        in_unresolved_inline_branch: false,
        dependent_result_instantiation: false,
        dependent_signature_instantiation: false,
        quote_holes: BTreeSet::new(),
        code_construction_depth: 0,
        expansion_sources: Vec::new(),
        aliases: BTreeSet::new(),
        completed_aliases: std::collections::HashMap::new(),
        checked_alias_definitions: BTreeSet::new(),
        abstract_alias_types: Default::default(),
        alias_substitution: DeclarationBindings::default(),
        alias_value_bindings: DeclarationBindings::default(),
        default_template_inputs: DeclarationBindings::default(),
        normal_default_bindings: DeclarationBindings::default(),
        definition_inputs: BTreeMap::new(),
        prepared_template_applications: BTreeSet::new(),
        forbidden_default_inputs: BTreeSet::new(),
        next_temporary_binding: 0,
        alias_expression_budget: 16_384,
        alias_scopes: CowArc::default(),
        constants: CowArc::default(),
        active_constants: BTreeSet::new(),
        active_nominals: BTreeSet::new(),
        active_required: BTreeSet::new(),
        required_entry_call: None,
        active_contracts: BTreeSet::new(),
        active_function_defaults: BTreeSet::new(),
        active_type_defaults: BTreeSet::new(),
        default_uses: BTreeMap::new(),
        contract_uses: BTreeMap::new(),
        input_facts: Default::default(),
        required_steps: *invocation_steps,
        member_sources: CowArc::default(),
        in_required_comptime: false,
        in_staged_input: false,
        preparing_inputs: None,
        pending_spread_inputs: BTreeMap::new(),
        observing_type: false,
        control: control::Context::default(),
        optional_branch_probe_budget: 100_000,
        probing_optional_branch: false,
        optional_target_probe: None,
        effect_environment: None,
        effect_resume_result: None,
        preserve_effect_value: false,
        captures: Vec::new(),
        structs: TrackedMap::default(),
        statics: TrackedMap::default(),
        active_statics: BTreeSet::new(),
        newtypes: TrackedMap::default(),
        alias_contracts: TrackedMap::default(),
        enums: TrackedMap::default(),
        enum_sources: CowArc::default(),
        field_defaults: SourceBindings::default(),
        active_defaults: BTreeSet::new(),
        immutable: BTreeSet::new(),
        next_runtime_id: 1,
        runtime_domains: BTreeMap::new(),
        global_runtime_origin_ids: std::collections::HashMap::new(),
        global_runtime_deliveries: BTreeMap::new(),
        pending_const_addresses: Vec::new(),
        pending_const_address_ids: std::collections::HashMap::new(),
        pending_const_address_expectations: Vec::new(),
        local_runtime_origins: Default::default(),
        local_runtime_deliveries: BTreeMap::new(),
        local_write_versions: BTreeMap::new(),
        active_env_parameters: BTreeMap::new(),
        local_type_views: LocalBindings::default(),
        alias_type_views: CowArc::default(),
        reflection_spans: Default::default(),
        verified_upstream_packages: CowArc::new(incremental.verified_upstream_packages.clone()),
        cached_upstream_bodies: incremental.cached_upstream_bodies.clone(),
        incremental_jobs: incremental.jobs,
        flow_verified_required_functions: BTreeSet::new(),
        checked_required_functions: CowArc::default(),
        pre_world_pure_memo: required::PreWorldPureMemo::default(),
        open_instance_stash: std::collections::HashMap::new(),
        open_instance_stash_epoch: required::RequiredWorldEpoch::default(),
        shared_open_cache: None,
        early_inherent_index: std::sync::Arc::new(std::sync::OnceLock::new()),
        })
    };
    // Account even on unwinding, then preserve the original panic. Candidate
    // state remains private; this does not recover or reuse a panicking checker.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        elaborate_candidate(
            &mut checker,
            package,
            package_identities,
            target,
            mode,
            incremental,
        )
    }));
    *invocation_steps = checker.required_steps;
    if incremental.single_shot && matches!(result, Ok(Ok(_))) {
        std::mem::forget(checker);
    }
    match result {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

struct DeclarationPhaseResult<'h> {
    functions: Vec<(OwnerId, &'h hir::item::Item<'h>, &'h hir::item::FnSig<'h>)>,
    prepared_attributes: Vec<attributes::EvaluatedAttribute>,
    early_return: Option<n::Package>,
}

#[allow(clippy::too_many_arguments)]
fn elaborate_declaration_phase<'a, 'h>(
    checker: &mut Checker<'a, 'h>,
    package: &'a hir::Package<'h>,
    package_identities: &BTreeMap<u32, u64>,
    target: Option<nir::target::TargetData>,
    mode: ElaborationMode<'_>,
    incremental: &IncrementalOptions,
    range: world_cache::OwnerRange,
    skip_upstream_protocol_validations: bool,
) -> Result<DeclarationPhaseResult<'h>, Error> {
    let is_suffix = matches!(range, world_cache::OwnerRange::Suffix(_));
    let is_prefix = matches!(range, world_cache::OwnerRange::Prefix(_));
    let saved_interfaces_ready = checker.interfaces_ready;
    let saved_bit_packed_validation_ready = checker.bit_packed_validation_ready;
    if is_suffix {
        // Phases 10–12 register suffix telescopes, member signatures, and
        // contracts before Phase 13 builds the suffix interface world. Running
        // them with `interfaces_ready == true` from a hydrated upstream prefix
        // would eagerly prove dependent input requirements (e.g. `FieldType`)
        // before a suffix method's own contract has been registered.
        checker.interfaces_ready = false;
        checker.bit_packed_validation_ready = false;
    }
    let _t_telescopes = crate::timings::phase("10.decl.telescopes_and_self_types");
    // Register all declaration telescopes before interpreting interface arguments.
    for (owner, info) in package.owners() {
        if !range.contains(owner) || checker.comptime_fn_local_owners.contains(&owner) {
            continue;
        }
        if matches!(&info.node.expect_item().kind, ItemKind::Fn(sig, _) if sig.modifiers.is_test_template)
            || matches!(
                info.node.expect_item().kind,
                ItemKind::TestTemplateInstance { .. }
            )
        {
            checker.type_parameters.insert(owner, Vec::new());
            continue;
        }
        let clauses = match &info.node.expect_item().kind {
            ItemKind::TypeAlias(_, parameters, _) | ItemKind::Newtype(_, parameters, _) => {
                *parameters
            }
            ItemKind::Struct(def) => def.clause_params,
            ItemKind::Enum(def) => def.clause_params,
            ItemKind::Impl(def) => def.clause_params,
            ItemKind::Deriver(def) => def.clause_params,
            ItemKind::Derive(req) => req.clause_params,
            ItemKind::Trait(def) => def.clause_params,
            ItemKind::Associated(def) => def.clause_params,
            ItemKind::Effect(sig, _) => sig.clause_params,
            ItemKind::EffectGroup(group) => group.clause_params,
            ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig) => {
                sig.clause_params
            }
            _ => continue,
        };
        let parameters = clauses
            .iter()
            .filter_map(|p| match *p.kind.unquoted() {
                hir::clause::ClauseParamKind::Type(_)
                | hir::clause::ClauseParamKind::TraitBound(..)
                | hir::clause::ClauseParamKind::Optional(..) => {
                    p.definition.map(|id| DeclarationId {
                        package: semantic_package(package_identities, id.pkg),
                        local: id.index,
                    })
                }
                hir::clause::ClauseParamKind::Positional(..)
                | hir::clause::ClauseParamKind::Varadic(..)
                    if matches!(
                        info.node.expect_item().kind,
                        ItemKind::TypeAlias(..)
                            | ItemKind::Newtype(..)
                            | ItemKind::Struct(_)
                            | ItemKind::Enum(_)
                            | ItemKind::Impl(_)
                            | ItemKind::Deriver(_)
                            | ItemKind::Derive(_)
                            | ItemKind::Trait(_)
                            | ItemKind::EffectGroup(_)
                    ) || matches!(
                        &info.node.expect_item().kind,
                        ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig)
                            if sig.return_ty.is_some_and(|ty| matches!(ty.kind, H::ContextualExprType(..) | H::ContextualPatternType(..)))
                    ) || checker.is_data_consumer(owner) =>
                {
                    p.definition.map(|id| DeclarationId {
                        package: semantic_package(package_identities, id.pkg),
                        local: id.index,
                    })
                }
                _ => None,
            })
            .collect();
        checker.type_parameters.insert(owner, parameters);
    }
    checker.prepare_self_types_in_range(range)?;
    // Collect every signature before bodies: ordinary recursion does not wait
    // for a body result and declaration order does not change lookup.
    // Register generic nominal telescopes before reading any signature or field,
    // so forward references use the same rigid declaration identities.
    for (owner, info) in package.owners() {
        if !range.contains(owner) || checker.comptime_fn_local_owners.contains(&owner) {
            continue;
        }
        checker.signature_owner = Some(owner);
        let clauses = match &info.node.expect_item().kind {
            ItemKind::TypeAlias(_, parameters, _) | ItemKind::Newtype(_, parameters, _) => {
                Some(*parameters)
            }
            ItemKind::Struct(def) => Some(def.clause_params),
            ItemKind::Enum(def) => Some(def.clause_params),
            ItemKind::Impl(def) => Some(def.clause_params),
            ItemKind::Deriver(def) => Some(def.clause_params),
            ItemKind::Derive(req) => Some(req.clause_params),
            ItemKind::Trait(def) => Some(def.clause_params),
            ItemKind::EffectGroup(group) => Some(group.clause_params),
            _ => None,
        };
        if let Some(clauses) = clauses {
            let mut parameters = Vec::new();
            let mut trait_domains = Vec::new();
            for parameter in clauses {
                let is_quote = parameter.kind.is_quote();
                let unquoted = parameter.kind.unquoted();
                let trait_domain = if matches!(
                    info.node.expect_item().kind,
                    ItemKind::Trait(_)
                        | ItemKind::Struct(_)
                        | ItemKind::Enum(_)
                        | ItemKind::Newtype(..)
                        | ItemKind::TypeAlias(..)
                        | ItemKind::Impl(_)
                        | ItemKind::Deriver(_)
                        | ItemKind::Derive(_)
                        | ItemKind::EffectGroup(_)
                ) {
                    match *unquoted {
                        hir::clause::ClauseParamKind::Positional(_, ty)
                        | hir::clause::ClauseParamKind::Optional(_, ty, _)
                        | hir::clause::ClauseParamKind::Varadic(_, ty) => {
                            Some(checker.type_expr(ty)?)
                        }
                        _ => Some(p(P::Type)),
                    }
                } else {
                    None
                };
                if let Some(domain) = &trait_domain {
                    if is_quote {
                        if !matches!(
                            info.node.expect_item().kind,
                            ItemKind::Struct(_)
                                | ItemKind::Enum(_)
                                | ItemKind::Newtype(..)
                                | ItemKind::TypeAlias(..)
                                | ItemKind::Trait(_)
                                | ItemKind::Impl(_)
                                | ItemKind::Deriver(_)
                                | ItemKind::Derive(_)
                        ) || !matches!(
                            unquoted,
                            hir::clause::ClauseParamKind::Positional(..)
                                | hir::clause::ClauseParamKind::Optional(..)
                        ) {
                            return Err(error(
                                parameter.span,
                                "quote clause parameter is only supported on runtime nominal, alias, trait, or impl positional/optional clauses",
                            ));
                        }
                        if !matches!(domain, Term::Lift(_)) {
                            return Err(error(
                                parameter.span,
                                "quote clause parameter requires a lift type domain",
                            ));
                        }
                    } else if matches!(domain, Term::Lift(_)) {
                        return Err(error(
                            parameter.span,
                            "lift type domain requires a quote clause parameter",
                        ));
                    }
                    trait_domains.push(domain.clone());
                }
                let optional_type_parameter = !is_quote
                    && if let hir::clause::ClauseParamKind::Optional(_, ty, _) = *unquoted {
                        matches!(
                            info.node.expect_item().kind,
                            ItemKind::Trait(_)
                                | ItemKind::Struct(_)
                                | ItemKind::Enum(_)
                                | ItemKind::TypeAlias(..)
                                | ItemKind::Newtype(..)
                        ) && checker.type_expr(ty)? == p(P::Type)
                    } else {
                        false
                    };
                let explicit_type_parameter = !is_quote
                    && if let hir::clause::ClauseParamKind::Positional(_, ty) = *unquoted {
                        checker.type_expr(ty)? == p(P::Type)
                    } else {
                        false
                    };
                if !explicit_type_parameter
                    && !optional_type_parameter
                    && !(trait_domain.is_some()
                        && matches!(
                            *unquoted,
                            hir::clause::ClauseParamKind::Positional(..)
                                | hir::clause::ClauseParamKind::Optional(..)
                                | hir::clause::ClauseParamKind::Varadic(..)
                        ))
                    && !matches!(
                        *unquoted,
                        hir::clause::ClauseParamKind::Type(_)
                            | hir::clause::ClauseParamKind::TraitBound(..)
                    )
                {
                    return Err(error(
                        parameter.span,
                        "nominal type clause kind is not implemented",
                    ));
                }
                let id = parameter
                    .definition
                    .ok_or_else(|| error(parameter.span, "missing clause parameter identity"))?;
                let id = DeclarationId {
                    package: semantic_package(package_identities, id.pkg),
                    local: id.index,
                };
                parameters.push(id);
                if let Some(domain) = trait_domain {
                    checker
                        .implementation_index
                        .register_parameter_domain(id, domain.clone())
                        .map_err(|message| error(parameter.span, message))?;
                    checker
                        .inherent_index
                        .register_parameter_domain(id, domain.clone())
                        .map_err(|message| error(parameter.span, message))?;
                    checker.nominal_input_prefixes.insert(id, domain);
                }
                checker.prepare_parameter_capabilities_prefix(owner, clauses, false)?;
            }
            checker.prepare_parameter_capabilities_prefix(owner, clauses, true)?;
            let capabilities = checker
                .capabilities
                .get(&owner)
                .cloned()
                .unwrap_or_default();
            for parameter in &parameters {
                checker.nominal_input_prefixes.remove(parameter);
            }
            checker.type_parameters.insert(owner, parameters);
            if !trait_domains.is_empty() {
                for &id in &checker.type_parameters[&owner] {
                    checker.parameter_domain_owners.entry(id).or_insert(owner);
                }
                checker.trait_parameter_types.insert(owner, trait_domains);
            }
            if matches!(
                info.node.expect_item().kind,
                ItemKind::Struct(_) | ItemKind::Enum(_)
            ) {
                let self_ty = checker.nominal_self_type(owner);
                checker.self_types.insert(owner, self_ty.clone());
                let nested = match &info.node.expect_item().kind {
                    ItemKind::Struct(def) => &def.nested_items,
                    ItemKind::Enum(def) => &def.nested_items,
                    _ => unreachable!(),
                };
                for member in nested {
                    if checker.self_types.contains_key(member) {
                        checker.self_types.insert(*member, self_ty.clone());
                    }
                }
            }
            checker.capabilities.insert(owner, capabilities);
            // An earlier required computation may already have requested the
            // layout while clause registration was still in progress.
            if let Some(definition) =
                checker
                    .structs
                    .get_mut(&declaration(package, package_identities, owner))
            {
                definition.capabilities = checker.capabilities[&owner].clone();
                definition.parameter_types = checker
                    .trait_parameter_types
                    .get(&owner)
                    .cloned()
                    .unwrap_or_default();
            }
            if let Some(definition) =
                checker
                    .enums
                    .get_mut(&declaration(package, package_identities, owner))
            {
                definition.capabilities = checker.capabilities[&owner].clone();
                definition.parameter_types = checker
                    .trait_parameter_types
                    .get(&owner)
                    .cloned()
                    .unwrap_or_default();
            }
            let nominal_id = declaration(package, package_identities, owner);
            if checker.newtypes.contains_key(&nominal_id) {
                let parameter_types =
                    checker.nominal_parameter_types(owner, info.node.expect_item().span)?;
                let definition = checker.newtypes.get_mut(&nominal_id).unwrap();
                definition.capabilities = checker.capabilities[&owner].clone();
                definition.parameter_types = parameter_types;
            }
            if let Some(kind) = source_declarations::nominal_kind(&info.node.expect_item().kind) {
                checker.context.admit_nominal_kind(nominal_id, kind);
            }
        }
    }
    drop(_t_telescopes);
    if let ElaborationMode::ResolveDerivationDefaults {
        resolved_defaults,
        validated_deriver_attrs,
    } = mode
    {
        let _t_resolve = crate::timings::phase("10b.decl.resolve_derivation_defaults");
        checker.signature_owner = None;
        checker.context = checker.nominal_context();
        checker.resolve_derivation_defaults(resolved_defaults, validated_deriver_attrs)?;
        return Ok(DeclarationPhaseResult {
            functions: Vec::new(),
            prepared_attributes: Vec::new(),
            early_return: Some(n::Package {
                target,
                ..Default::default()
            }),
        });
    }
    let _t_iface_sigs = crate::timings::phase("11.decl.interface_sigs_and_contracts");
    // Interface selection must not wait for unrelated aliases or ordinary
    // signatures that themselves invoke an interface. Prepare just the world
    // declarations and their method contracts; their nominal/head dependencies
    // are demanded through the existing ensure_* queries.
    for (owner, info) in package.owners() {
        if !range.contains(owner) || checker.comptime_fn_local_owners.contains(&owner) {
            continue;
        }
        if checker.self_types.contains_key(&owner) || checker.self_containers.contains_key(&owner) {
            if matches!(
                info.node.expect_item().kind,
                ItemKind::Fn(..) | ItemKind::Case(..) | ItemKind::FnDeclaration(_)
            ) {
                if checker.is_data_consumer(owner) {
                    checker.ensure_data_consumer(owner, info.node.expect_item().span)?;
                } else {
                    checker.ensure_signature(owner, info.node.expect_item().span)?;
                }
            }
        }
    }
    for (owner, info) in package.owners() {
        if !range.contains(owner) || checker.comptime_fn_local_owners.contains(&owner) {
            continue;
        }
        if matches!(
            info.node.expect_item().kind,
            ItemKind::Trait(_) | ItemKind::Impl(_)
        ) || checker.self_types.contains_key(&owner)
            || checker.self_containers.contains_key(&owner)
        {
            checker.ensure_contract(owner, info.node.expect_item().span)?;
        }
    }
    drop(_t_iface_sigs);
    checker.signature_owner = None;
    checker.context = checker.nominal_context();
    let inspect_attributes = match mode {
        ElaborationMode::InspectAttributes => true,
        ElaborationMode::Full => false,
        ElaborationMode::ResolveDerivationDefaults { .. } => unreachable!(),
    };
    let prepared_attributes = {
        let _t = crate::timings::phase("12.decl.prepare_phase_attributes");
        checker.prepare_phase_attributes_in_range(inspect_attributes, range)?
    };
    if inspect_attributes
        && package
            .pending_semantics
            .iter()
            .any(|(_, feature)| feature == "derivation expansion")
    {
        // Registration must observe the original strategy targets before any
        // strategy is selected. This inspection path publishes no executable
        // package or evidence that generated implementations are valid.
        return Ok(DeclarationPhaseResult {
            functions: Vec::new(),
            prepared_attributes,
            early_return: Some(n::Package {
                target,
                ..Default::default()
            }),
        });
    }
    let need_interfaces = !is_suffix
        || package.owners().any(|(owner, info)| {
            range.contains(owner)
                && !checker.comptime_fn_local_owners.contains(&owner)
                && match &info.node.expect_item().kind {
                    ItemKind::Trait(_)
                    | ItemKind::Impl(_)
                    | ItemKind::ImplUse(_)
                    | ItemKind::Associated(_)
                    | ItemKind::FnDeclaration(_)
                    | ItemKind::Deriver(_)
                    | ItemKind::Derive(_) => true,
                    ItemKind::Struct(def) => !def.nested_items.is_empty(),
                    ItemKind::Enum(def) => !def.nested_items.is_empty(),
                    _ => false,
                }
        });
    if need_interfaces {
        let _t = crate::timings::phase("13.decl.check_interfaces");
        *checker.checked_implementations =
            checker.check_interfaces_in_range(&incremental.verified_upstream_packages, range)?;
        *checker.implementation_positions = checker
            .checked_implementations
            .iter()
            .enumerate()
            .map(|(index, implementation)| (implementation.declaration, index))
            .collect();
        for (&member, &parent) in &checker.self_containers {
            if !range.contains(member) {
                continue;
            }
            let inherited = checker.requirements[&parent].clone();
            checker
                .requirements
                .entry(member)
                .or_default()
                .extend(inherited);
            let inherited = checker
                .capabilities
                .get(&parent)
                .cloned()
                .unwrap_or_default();
            let capabilities = checker.capabilities.entry(member).or_default();
            for capability in inherited {
                if !capabilities.contains(&capability) {
                    capabilities.push(capability);
                }
            }
        }
        for interface in checker.checked_traits.iter() {
            if let Some(tr_owner) = checker.source_declarations.owner(interface.declaration)
                && !range.contains(tr_owner)
            {
                continue;
            }
            for method in &interface.methods {
                if let Some(member) = checker.source_declarations.owner(method.declaration) {
                    checker
                        .requirements
                        .entry(member)
                        .or_default()
                        .extend(interface.requirements.clone());
                }
            }
        }
        *checker.member_sources = required::MemberSources::capture(checker)?;
        checker.interfaces_ready = true;
        checker.complete_trait_program_contracts_in_range(range)?;
    } else if is_suffix {
        checker.interfaces_ready = saved_interfaces_ready;
    }
    if !skip_upstream_protocol_validations {
        let _t = crate::timings::phase("14.decl.protocol_validations");
        if let Some(id) = checker.protocols.splice {
            let span = checker
                .source_declarations
                .item(id)
                .map(|item| item.span)
                .unwrap_or(rustc_span::DUMMY_SP);
            crate::splice::protocol(&checker.checked_traits, id)
                .map_err(|reason| error(span, reason))?;
        }
        for operator in crate::arithmetic::Operator::ALL {
            if let Some(id) = checker.protocols.arithmetic[operator as usize] {
                crate::arithmetic::protocol(&checker.checked_traits, id, operator)
                    .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
            }
            if let Some(id) = checker.protocols.comptime_arithmetic[operator as usize] {
                crate::arithmetic::comptime_protocol(&checker.checked_traits, id, operator)
                    .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
            }
        }
        for operator in crate::arithmetic::CompoundOperator::ALL {
            if let Some(id) = checker.protocols.compound_arithmetic[operator as usize] {
                crate::arithmetic::compound_protocol(&checker.checked_traits, id, operator, false)
                    .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
            }
            if let Some(id) = checker.protocols.comptime_compound_arithmetic[operator as usize] {
                crate::arithmetic::compound_protocol(&checker.checked_traits, id, operator, true)
                    .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
            }
        }
        if let Some(id) = checker.protocols.index {
            crate::indexing::protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.index_mut {
            crate::indexing::index_mut_protocol(
                &checker.checked_traits,
                id,
                checker.protocols.index,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.space_apply {
            crate::indexing::space_apply_protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.comptime_index {
            crate::indexing::comptime_protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.list_pattern {
            crate::list_patterns::protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.comptime_list_pattern {
            let contract = crate::list_patterns::protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
            if !contract.comptime {
                return Err(error(
                    rustc_span::DUMMY_SP,
                    "comptime list pattern protocol requires comptime methods",
                ));
            }
        }
        if let Some(id) = checker.protocols.stable_list_pattern {
            crate::list_patterns::stable_protocol(
                &checker.checked_traits,
                id,
                checker.protocols.list_pattern,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.list_pattern_endless {
            crate::list_patterns::endless_protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.stable_list_pattern_endless {
            crate::list_patterns::stable_endless_protocol(
                &checker.checked_traits,
                id,
                checker.protocols.list_pattern_endless,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.range_end {
            let span = checker
                .source_declarations
                .item(id)
                .map(|item| item.span)
                .unwrap_or(rustc_span::DUMMY_SP);
            checker.ensure_nominal_type(
                &Term::Nominal {
                    declaration: id,
                    arguments: vec![],
                },
                span,
            )?;
            crate::range_patterns::validate_range_end(&checker.enums, id)
                .map_err(|reason| error(span, reason))?;
        }
        if let Some(id) = checker.protocols.range_pattern {
            crate::range_patterns::protocol(
                &checker.checked_traits,
                id,
                checker.protocols.range_end,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.stable_range_pattern {
            crate::range_patterns::stable_protocol(
                &checker.checked_traits,
                id,
                checker.protocols.range_pattern,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.concat_pattern {
            crate::concat_patterns::protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.stable_concat_pattern {
            crate::concat_patterns::stable_protocol(
                &checker.checked_traits,
                id,
                checker.protocols.concat_pattern,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.map_pattern {
            crate::record_patterns::map_protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.stable_map_pattern {
            crate::record_patterns::stable_map_protocol(
                &checker.checked_traits,
                id,
                checker.protocols.map_pattern,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.struct_pattern {
            crate::record_patterns::struct_protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.stable_struct_pattern {
            crate::record_patterns::stable_struct_protocol(
                &checker.checked_traits,
                id,
                checker.protocols.struct_pattern,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.type_pattern {
            crate::type_patterns::protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.literal_into {
            crate::literal_conversion::protocol(&checker.checked_traits, id)
                .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.implies {
            crate::arithmetic::binary_operator_protocol(
                &checker.checked_traits,
                id,
                "implies",
                false,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.comptime_implies {
            crate::arithmetic::binary_operator_protocol(
                &checker.checked_traits,
                id,
                "implies",
                true,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.iterator {
            checker.validate_iterator_protocol(id)?;
        }
        if let Some(id) = checker.protocols.into_iterator {
            checker.validate_into_iterator_protocol(id)?;
        }
        if let Some(id) = checker.protocols.variadic_collector {
            crate::variadic_collectors::protocol(
                &checker.checked_traits,
                id,
                crate::variadic_collectors::CollectorKind::Positional,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.try_variadic_collector {
            crate::variadic_collectors::protocol(
                &checker.checked_traits,
                id,
                crate::variadic_collectors::CollectorKind::TryPositional,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
        if let Some(id) = checker.protocols.extended_variadic_collector {
            crate::variadic_collectors::protocol(
                &checker.checked_traits,
                id,
                crate::variadic_collectors::CollectorKind::Extended,
            )
            .map_err(|reason| error(rustc_span::DUMMY_SP, reason))?;
        }
    }
    {
        let _t = crate::timings::phase("15.decl.refinements_assoc_defaults");
        checker.finish_signature_refinements()?;
        checker.associated_signature_values.clear();
        if need_interfaces {
            checker.complete_associated_values_in_range(range)?;
        }
        checker.finish_pending_const_addresses()?;
        for (owner, info) in package.owners() {
            if !range.contains(owner) || checker.comptime_fn_local_owners.contains(&owner) {
                continue;
            }
            if matches!(
                info.node.expect_item().kind,
                ItemKind::Trait(_)
                    | ItemKind::Struct(_)
                    | ItemKind::Enum(_)
                    | ItemKind::Newtype(..)
                    | ItemKind::TypeAlias(..)
            ) {
                checker.check_type_defaults(owner)?;
            }
        }
    }
    let mut functions = Vec::new();
    let mut phase_added_structs = false;
    let mut phase_added_enums = false;
    let mut phase_added_nominals_or_nf = false;
    let _t_decl_items = crate::timings::phase("16.decl.signatures_nominals_consts");
    for (owner, info) in package.owners() {
        if !range.contains(owner) || checker.comptime_fn_local_owners.contains(&owner) {
            continue;
        }
        let item = info.node.expect_item();
        checker.signature_owner = Some(owner);
        match &item.kind {
            ItemKind::TestTemplateInstance { .. } => continue,
            ItemKind::Fn(sig, _) if sig.modifiers.is_test_template => continue,
            ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig) => {
                if package.is_pattern_fn_arm(owner) {
                    continue;
                }
                if checker.is_data_consumer(owner) {
                    checker.ensure_data_consumer(owner, item.span)?;
                    continue;
                }
                if checker.is_pattern_generator(owner) {
                    checker.ensure_pattern_generator(owner, item.span)?;
                    continue;
                }
                if checker.is_code_generator(owner) {
                    checker.ensure_code_generator(owner, item.span)?;
                    continue;
                }
                let decl_has_pattern_arms = package
                    .owner_definition(owner)
                    .is_some_and(|def| package.has_pattern_fn_arms(def));
                if sig.modifiers.is_pure
                    && !sig.modifiers.is_comptime
                    && !sig.modifiers.is_function_template
                    && !decl_has_pattern_arms
                    && matches!(item.kind, ItemKind::FnDeclaration(_))
                    && !checker
                        .checked_traits
                        .iter()
                        .flat_map(|interface| &interface.methods)
                        .any(|method| {
                            method.declaration == declaration(package, package_identities, owner)
                        })
                {
                    return Err(error(
                        item.span,
                        "runtime pure declaration outside a trait requires an external behavior contract",
                    ));
                }
                if sig.modifiers.is_normal_form_head {
                    phase_added_nominals_or_nf = true;
                }
                checker.ensure_signature(owner, item.span)?;
                checker.check_type_defaults(owner)?;
                if matches!(item.kind, ItemKind::Fn(..) | ItemKind::Case(..)) {
                    functions.push((owner, item, sig));
                }
            }
            ItemKind::Effect(_, _) => {
                checker.ensure_signature(owner, item.span)?;
                checker.check_type_defaults(owner)?;
            }
            ItemKind::EffectGroup(_) => checker.check_type_defaults(owner)?,
            ItemKind::Struct(_) => {
                phase_added_structs = true;
                phase_added_nominals_or_nf = true;
                checker.ensure_nominal(owner, item.span)?;
            }
            ItemKind::Enum(_) => {
                phase_added_enums = true;
                phase_added_nominals_or_nf = true;
                checker.ensure_nominal(owner, item.span)?;
            }
            ItemKind::Newtype(..) => {
                phase_added_nominals_or_nf = true;
                checker.ensure_nominal(owner, item.span)?;
            }
            ItemKind::Mod(_)
            | ItemKind::Use(_)
            | ItemKind::ImplUse(_)
            | ItemKind::Trait(_)
            | ItemKind::Impl(_) => {}
            ItemKind::TypeAlias(value, ..) => {
                checker.check_type_defaults(owner)?;
                if checker.type_parameters[&owner].is_empty() {
                    checker.completed_alias(owner, value, &[], item.span)?;
                } else {
                    checker.check_alias_definition(owner, value, item.span)?;
                }
            }
            ItemKind::Const(..) => {
                if checker
                    .compiler_operation_binding(owner, item.span)?
                    .is_some()
                {
                    // Validate binding annotations now. Fixed callable bodies
                    // are materialized on demand by ordinary value lookup.
                } else if checker.is_build_context(owner) {
                    checker.validate_build_context(owner, item.span)?;
                } else {
                    checker.constant_value(owner, item.span)?;
                }
            }
            ItemKind::Static(..) => {
                checker.ensure_static(owner, item.span)?;
            }
            ItemKind::Associated(_) => {}
            _ => {
                return Err(error(
                    item.span,
                    "this declaration requires elaboration not yet implemented",
                ));
            }
        }
    }
    if is_suffix && phase_added_nominals_or_nf {
        checker.implementation_index.set_nominal_layouts(
            checker.structs.values_snapshot(),
            checker.enums.values_snapshot(),
            checker.newtypes.values_snapshot(),
        );
        checker.inherent_index.set_nominal_layouts(
            checker.structs.values_snapshot(),
            checker.enums.values_snapshot(),
            checker.newtypes.values_snapshot(),
        );
        let normal_forms = checker.normal_form_metadata();
        let normal_form_results = checker.normal_form_results();
        checker
            .implementation_index
            .set_normal_form_metadata(normal_forms.clone());
        checker
            .implementation_index
            .set_normal_form_results(normal_form_results.clone());
        checker
            .inherent_index
            .set_normal_form_metadata(normal_forms);
        checker
            .inherent_index
            .set_normal_form_results(normal_form_results);
    }
    checker.prepare_staged_forwarders(functions.iter().map(|(owner, _, _)| *owner))?;
    // Finish contracts not already requested by required comptime computations.
    // Formation obligations are delayed, not assumed: declarations may refer
    // forward to other constrained types. Contract operands themselves must be
    // well formed without assuming the contract they are defining.
    drop(_t_decl_items);
    let _t_contracts = crate::timings::phase("17.decl.finish_contracts");
    checker.signature_owner = None;
    checker.checking_contract = true;
    for (owner, info) in package.owners() {
        if !range.contains(owner) || checker.comptime_fn_local_owners.contains(&owner) {
            continue;
        }
        checker.signature_owner = Some(owner);
        if matches!(&info.node.expect_item().kind, ItemKind::Fn(sig, _) if sig.modifiers.is_test_template)
            || package.is_pattern_fn_arm(owner)
            || checker.is_code_generator(owner)
            || checker.is_pattern_generator(owner)
            || checker.is_data_consumer(owner)
        {
            continue;
        }
        if !matches!(
            info.node.expect_item().kind,
            ItemKind::Fn(..)
                | ItemKind::Case(..)
                | ItemKind::TypeAlias(..)
                | ItemKind::Newtype(..)
                | ItemKind::FnDeclaration(_)
                | ItemKind::Effect(..)
                | ItemKind::EffectGroup(_)
                | ItemKind::Struct(_)
                | ItemKind::Enum(_)
                | ItemKind::Impl(_)
                | ItemKind::Trait(_)
        ) {
            continue;
        }
        checker.ensure_contract(owner, info.node.expect_item().span)?;
        let requirements = checker.requirements[&owner].clone();
        if let Some(def) = checker
            .structs
            .get_mut(&declaration(package, package_identities, owner))
        {
            def.requirements = requirements.clone();
        }
        if let Some(def) = checker
            .enums
            .get_mut(&declaration(package, package_identities, owner))
        {
            def.requirements = requirements.clone();
        }
        if let Some(def) =
            checker
                .newtypes
                .get_mut(&declaration(package, package_identities, owner))
        {
            def.requirements = requirements.clone();
            def.capabilities = checker
                .capabilities
                .get(&owner)
                .cloned()
                .unwrap_or_default();
        }
        checker.requirements.insert(owner, requirements);
    }
    drop(_t_contracts);
    checker.checking_contract = false;
    checker.signature_owner = None;
    checker.context = checker.nominal_context();
    let _t_cycles = crate::timings::phase("18.decl.cycles_and_bit_packed");
    if !is_suffix || phase_added_nominals_or_nf {
        checker.check_struct_cycles(range)?;
    }
    if !is_suffix || phase_added_structs {
        checker.validate_bit_packed_structs_in_range(range)?;
    } else {
        checker.bit_packed_validation_ready = saved_bit_packed_validation_ready;
    }
    if !is_suffix || phase_added_enums {
        for ((id, _), _) in checker.protocols.host_bindings().chain(
            checker
                .protocols
                .comptime_intrinsics
                .iter()
                .map(|(tag, op)| (tag, *op)),
        ) {
            if let Some(family) = checker.enums.get(id)
                && !family.is_intrinsic
            {
                let span = checker
                    .source_declarations
                    .owner(*id)
                    .and_then(|owner| package.item(owner))
                    .map(|item| item.span)
                    .unwrap_or_default();
                return Err(error(span, "host intrinsic enum requires intrinsic_enum"));
            }
        }
    }
    drop(_t_cycles);
    // Resolve formation only after the complete concrete implementation world
    // exists. Contract operands may use binder capabilities, not their own
    // unproved requires predicates.
    let _t_formation = crate::timings::phase("19.decl.formation_requirements");
    let drained_pending = if is_prefix {
        std::mem::take(checker.pending_type_uses.as_mut().unwrap())
    } else {
        checker.pending_type_uses.take().unwrap()
    };
    for (scope, assume_requirements, target, arguments, span) in drained_pending
        .into_iter()
        .chain(std::mem::take(&mut checker.signature_type_uses))
    {
        if !incremental.verified_upstream_packages.is_empty()
            && let Some(owner) = scope
        {
            let scope_decl = declaration(package, package_identities, owner);
            let target_decl = declaration(package, package_identities, target);
            if incremental
                .verified_upstream_packages
                .contains(&scope_decl.package)
                && incremental
                    .verified_upstream_packages
                    .contains(&target_decl.package)
                && checker.source_declarations.owner(scope_decl).is_some()
                && checker.source_declarations.owner(target_decl).is_some()
            {
                continue;
            }
        }
        checker.signature_owner = scope;
        checker.context = match scope {
            Some(owner) if assume_requirements => checker.definition_context(owner),
            Some(owner) => checker.binder_context(owner),
            None => checker.nominal_context(),
        };
        if !arguments.ordinary_only {
            checker.check_formation_requirements(target, &arguments, span)?;
        }
        if arguments.ordinary_check_caps {
            checker.check_ordinary_capabilities(
                target,
                &arguments.terms,
                &arguments.ordinary_inputs,
                span,
            )?;
        }
        if arguments.ordinary_check_reqs {
            checker.check_ordinary_type_requirements(
                target,
                &arguments.terms,
                &arguments.ordinary_inputs,
                span,
            )?;
        }
        if !arguments.ordinary_only {
            checker.validate_bit_packed_type_application(target, &arguments.terms, span)?;
        }
    }
    // Early required invocations can see provisional layouts. Only now have
    // source contracts, including the formation of their operands, settled.
    if !is_suffix || phase_added_nominals_or_nf {
        use nir::normal_forms::NominalValueDeclaration as Nominal;
        for def in checker
            .structs
            .values()
            .map(Nominal::Struct)
            .chain(checker.enums.values().map(Nominal::Enum))
            .chain(checker.newtypes.values().map(Nominal::Newtype))
        {
            let (_, id) = def.identity();
            if let Some(owner) = checker.source_declarations.owner(id) {
                if !range.contains(owner) {
                    continue;
                }
                checker.required_steps =
                    checker.required_steps.checked_sub(1).ok_or_else(|| {
                        error(
                            Span::default(),
                            "nominal formation catalog budget exhausted",
                        )
                    })?;
                // A member or block-local declaration can require an enclosing
                // instance. Its own telescope alone cannot establish global formation.
                if !checker.self_containers.contains_key(&owner)
                    && !checker.package.lexical_parents.contains_key(&owner)
                    && checker.requirements.contains_key(&owner)
                    && checker
                        .program_requirements
                        .get(&owner)
                        .is_none_or(Vec::is_empty)
                {
                    checker.declared_theory.admit_checked_nominal(def);
                }
            }
        }
    }
    drop(_t_formation);
    checker.context = checker.nominal_context();
    checker.signature_owner = None;
    let _t_defaults = crate::timings::phase("20.decl.defaults_checking");
    // Definition-scope default checking precedes body checking. Only earlier
    // parameters are available; no caller-local lookup or evaluation occurs.
    for (owner, info) in package.owners() {
        if !range.contains(owner) || checker.comptime_fn_local_owners.contains(&owner) {
            continue;
        }
        if matches!(&info.node.expect_item().kind, ItemKind::Fn(sig, _) if sig.modifiers.is_test_template)
            || package.is_pattern_fn_arm(owner)
            || checker.is_code_generator(owner)
            || checker.is_pattern_generator(owner)
            || checker.is_data_consumer(owner)
        {
            continue;
        }
        if !matches!(
            info.node.expect_item().kind,
            ItemKind::Fn(..) | ItemKind::Case(..) | ItemKind::FnDeclaration(_)
        ) {
            continue;
        }
        checker.ensure_defaults(owner, info.node.expect_item().span)?;
    }
    for (owner, info) in package.owners() {
        if !range.contains(owner) || checker.comptime_fn_local_owners.contains(&owner) {
            continue;
        }
        if let ItemKind::Struct(def) = &info.node.expect_item().kind {
            for (index, field) in def.fields.iter().enumerate() {
                if field.default.is_some() {
                    checker.field_default(owner, None, index)?;
                }
            }
        }
    }
    for (owner, info) in package.owners() {
        if !range.contains(owner) || checker.comptime_fn_local_owners.contains(&owner) {
            continue;
        }
        if let ItemKind::Enum(def) = &info.node.expect_item().kind {
            let (leaves, _) = nominal::enum_leaves(def.variants)?;
            for (v, (variant, _)) in leaves.iter().enumerate() {
                if let hir::item::VariantKind::Struct(fields) = &variant.kind {
                    for (index, field) in fields.iter().enumerate() {
                        if field.default.is_some() {
                            checker.field_default(owner, Some(v), index)?;
                        }
                    }
                }
            }
        }
    }
    Ok(DeclarationPhaseResult {
        functions,
        prepared_attributes,
        early_return: None,
    })
}

fn elaborate_candidate<'a, 'h>(
    checker: &mut Checker<'a, 'h>,
    package: &'a hir::Package<'h>,
    package_identities: &BTreeMap<u32, u64>,
    target: Option<nir::target::TargetData>,
    mode: ElaborationMode<'_>,
    incremental: &IncrementalOptions,
) -> Result<
    (
        n::Package,
        Vec<attributes::EvaluatedAttribute>,
        Option<CachedUpstreamBodies>,
        Vec<Warning>,
        crate::materialization::PreparedCatalog,
    ),
    Error,
> {
    let inspect_attributes = matches!(mode, ElaborationMode::InspectAttributes);
    let upstream_owner_end = if matches!(mode, ElaborationMode::Full) {
        world_cache::compute_upstream_owner_end(
            package,
            package_identities,
            &incremental.upstream_packages,
        )
    } else {
        None
    };

    let mut recorded_world: Option<std::sync::Arc<world_cache::UpstreamDeclarationWorld>> = None;
    let (functions, prepared_attributes) = if let Some(end) = upstream_owner_end {
        // Anchor synthetic Phase A/B definition identities at a deterministic
        // high watermark strictly above all source definitions so downstream
        // item additions never shift upstream synthetic binder identities.
        const STRATIFIED_DEF_ID_BASE: u32 = 0x4000_0000;
        if checker.definition_identities.next() < STRATIFIED_DEF_ID_BASE {
            checker.definition_identities = STRATIFIED_DEF_ID_BASE.into();
        }
        let can_hydrate_world = incremental
            .cached_upstream_bodies
            .as_ref()
            .is_some_and(|c| {
                c.world_matches(checker, end, &incremental.verified_upstream_packages)
            });

        let upstream_functions = if can_hydrate_world {
            let _t = crate::timings::phase("05.world_hydrate");
            let cache = incremental
                .cached_upstream_bodies
                .as_ref()
                .expect("matched cached upstream bodies");
            let hydrated_owners = if let Some(owned_world) = cache.take_declaration_world() {
                owned_world.hydrate_owned(checker)?
            } else if let Some(shared_world) = cache.declaration_world.as_ref() {
                shared_world.hydrate(checker)?
            } else {
                unreachable!("world_matches implies takeable_world or declaration_world")
            };
            let mut up_fns = Vec::with_capacity(hydrated_owners.len());
            for owner in hydrated_owners {
                let item = package
                    .item(owner)
                    .ok_or_else(|| error(Span::default(), "hydrated function owner missing"))?;
                let sig = match &item.kind {
                    ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) => sig,
                    _ => {
                        return Err(error(
                            item.span,
                            "hydrated function owner is not a function item",
                        ));
                    }
                };
                up_fns.push((owner, item, sig));
            }
            up_fns
        } else {
            let before_phase_a_def_id = checker.definition_identities.next();
            let phase_a = elaborate_declaration_phase(
                checker,
                package,
                package_identities,
                target.clone(),
                ElaborationMode::Full,
                incremental,
                world_cache::OwnerRange::Prefix(end),
                false,
            )?;
            if !incremental.record_upstream_packages.is_empty()
                && incremental.record_upstream_packages == incremental.upstream_packages
            {
                let _t = crate::timings::phase("06.world_capture");
                let up_fn_owners = phase_a.functions.iter().map(|(o, _, _)| *o).collect();
                recorded_world = world_cache::UpstreamDeclarationWorld::capture(
                    checker,
                    end,
                    incremental.upstream_packages.clone(),
                    up_fn_owners,
                    before_phase_a_def_id,
                )
                .map(std::sync::Arc::new);
            }
            phase_a.functions
        };

        let phase_b = elaborate_declaration_phase(
            checker,
            package,
            package_identities,
            target.clone(),
            ElaborationMode::Full,
            incremental,
            world_cache::OwnerRange::Suffix(end),
            true,
        )?;
        let mut all_functions = upstream_functions;
        all_functions.extend(phase_b.functions);
        (all_functions, phase_b.prepared_attributes)
    } else {
        let phase_all = elaborate_declaration_phase(
            checker,
            package,
            package_identities,
            target.clone(),
            mode,
            incremental,
            world_cache::OwnerRange::All,
            false,
        )?;
        if let Some(early_pkg) = phase_all.early_return {
            return Ok((
                early_pkg,
                phase_all.prepared_attributes,
                None,
                Vec::new(),
                crate::materialization::PreparedCatalog::default(),
            ));
        }
        (phase_all.functions, phase_all.prepared_attributes)
    };
    let mut output = n::Package::default();
    output.target = target;
    output.builtin_implementation_packages =
        checker.protocols.builtin_implementation_packages.clone();
    output.package_metadata = (*checker.package_metadata).clone();
    output.declaration_paths = checker.declaration_paths().clone();
    for (owner, info) in package.owners() {
        if checker.comptime_fn_local_owners.contains(&owner) {
            continue;
        }
        let item = info.node.expect_item();
        match &item.kind {
            ItemKind::Fn(sig, _) if sig.modifiers.is_test => {
                output
                    .tests
                    .push(declaration(package, package_identities, owner));
            }
            ItemKind::Effect(sig, modifiers) => {
                output.effects.push(nir::effects::Declaration {
                    declaration: declaration(package, package_identities, owner),
                    group: checker
                        .effect_parents
                        .get(&owner)
                        .map(|group| declaration(package, package_identities, *group)),
                    name: item.ident.name.as_str().into(),
                    type_parameters: checker.type_parameters[&owner].clone(),
                    parameter_types: checker.type_parameters[&owner]
                        .iter()
                        .map(|id| {
                            checker
                                .trait_input_domain(*id)
                                .unwrap_or_else(|| p(P::Type))
                        })
                        .collect(),
                    signature: checker.signatures[&owner].clone(),
                    abi: if checker
                        .direct_passing_effects
                        .get(&owner)
                        .copied()
                        .unwrap_or(modifiers.is_direct_passing)
                    {
                        nir::effects::Abi::DirectPassing
                    } else if modifiers.is_async {
                        nir::effects::Abi::Async
                    } else if sig.params.iter().any(|param| param.ty.is_catch()) {
                        nir::effects::Abi::Capturing
                    } else {
                        nir::effects::Abi::Direct
                    },
                    inline: modifiers.is_inline,
                    requirements: checker.definition_requirements(owner),
                    capabilities: checker
                        .capabilities
                        .get(&owner)
                        .cloned()
                        .unwrap_or_default(),
                });
            }
            _ => {}
        }
    }
    let mut body_recorder = (!incremental.record_upstream_packages.is_empty())
        .then(|| incremental::UpstreamBodyRecorder::new(checker));
    let mut materialized_pkg: Option<hir::Package<'_>> = None;
    {
        let _t = crate::timings::phase("30.body.open_functions");
        if !parallel::elaborate_open_functions_parallel(
            checker,
            package,
            package_identities,
            incremental,
            &mut body_recorder,
            &mut materialized_pkg,
        )? {
            for owner in checker.open_functions.keys().copied().collect::<Vec<_>>() {
                let decl_id = declaration(package, package_identities, owner);
                if incremental::try_reuse_open_definition(checker, incremental, owner, decl_id) {
                    continue;
                }
                let pending = body_recorder.as_ref().and_then(|recorder| {
                    (incremental
                        .record_upstream_packages
                        .contains(&decl_id.package)
                        && checker.source_declarations.owner(decl_id) == Some(owner))
                    .then(|| recorder.begin_open(checker, owner, decl_id))
                    .flatten()
                });
                let fn_start = crate::timings::slow_fns_enabled().then(std::time::Instant::now);
                checker.check_open_definition(owner)?;
                if let Some(start) = fn_start {
                    let name = checker
                        .declaration_paths()
                        .get(&decl_id)
                        .map(|p| format!("{}.{}", p.modules.join("."), p.name))
                        .unwrap_or_else(|| format!("{decl_id}"));
                    crate::timings::record_fn_time("open", name, start.elapsed());
                }
                if let (Some(recorder), Some(pending)) = (body_recorder.as_mut(), pending) {
                    recorder.finish_open(checker, pending);
                }
            }
        }
    }
    for owner in checker.open_functions.keys().copied().collect::<Vec<_>>() {
        if checker
            .open_functions
            .get(&owner)
            .is_some_and(|def| !def.requires_open_instance())
            && !checker.default_behavior_functions.contains(&owner)
            && matches!(
                package.item(owner).map(|item| &item.kind),
                Some(ItemKind::Fn(..) | ItemKind::Case(..))
            )
        {
            if let Some(sig) = checker
                .declared_signature(owner)
                .map(|sig| sig.into_owned())
            {
                checker.signatures.entry(owner).or_insert(sig);
            }
            checker.open_functions.remove(&owner);
        }
    }
    if let Some(splice_id) = checker.protocols.splice {
        let mut splice_owners = BTreeSet::new();
        for implementation in &checker.checked_implementations {
            if implementation.interface == Some(splice_id) {
                for (_, body_id) in &implementation.methods {
                    if let Some(owner) = checker.source_declarations.owner(*body_id) {
                        splice_owners.insert(owner);
                    }
                }
            }
        }
        for trait_def in checker.checked_traits.iter() {
            if trait_def.declaration == splice_id {
                for method in &trait_def.methods {
                    if let Some(body_id) = method.default
                        && let Some(owner) = checker.source_declarations.owner(body_id)
                    {
                        splice_owners.insert(owner);
                    }
                }
            }
        }
        for &(owner, item, sig) in &functions {
            if !splice_owners.contains(&owner)
                || checker.open_functions.contains_key(&owner)
                || checker.checked_runtime_functions.contains_key(&owner)
                || checker.code_generators.contains_key(&owner)
                || checker.pattern_generators.contains_key(&owner)
                || checker.data_consumers.contains_key(&owner)
                || matches!(item.kind, ItemKind::FnDeclaration(_))
                || sig.modifiers.is_function_template
                || sig.modifiers.is_comptime
                || sig.modifiers.is_normal_form_head
                || sig.modifiers.is_spec
            {
                continue;
            }
            let decl_id = declaration(package, package_identities, owner);
            let signature = checker.signatures[&owner].clone();
            let eligible_upstream_decl = checker.source_declarations.owner(decl_id) == Some(owner);
            if incremental::try_reuse_splice_runtime_function(
                checker,
                incremental,
                owner,
                decl_id,
                &signature,
                eligible_upstream_decl,
            ) {
                continue;
            }
            let should_record = body_recorder.is_some()
                && eligible_upstream_decl
                && incremental
                    .record_upstream_packages
                    .contains(&decl_id.package);
            let pending = body_recorder
                .as_ref()
                .filter(|_| should_record)
                .map(|r| r.begin_function(checker, owner, decl_id, false, false));
            let function = checker.check_source_function(
                owner,
                signature,
                function_bodies::SourceBody::Package,
                item.span,
            )?;
            let function = std::sync::Arc::new(function);
            checker
                .checked_runtime_functions
                .insert(owner, std::sync::Arc::clone(&function));
            if let (Some(recorder), Some(pending)) = (body_recorder.as_mut(), pending) {
                recorder.finish_function(checker, pending, function);
            }
        }
    }
    let _t_generators = crate::timings::phase("31.body.generators_and_quote_arms");
    for owner in checker
        .pattern_generators
        .keys()
        .copied()
        .collect::<Vec<_>>()
    {
        let decl_id = declaration(package, package_identities, owner);
        if incremental::try_reuse_generator(
            checker,
            incremental,
            owner,
            decl_id,
            incremental::GeneratorKind::Pattern,
        ) {
            continue;
        }
        let pending = body_recorder.as_ref().and_then(|recorder| {
            (incremental
                .record_upstream_packages
                .contains(&decl_id.package)
                && checker.source_declarations.owner(decl_id) == Some(owner))
            .then(|| {
                recorder.begin_generator(
                    checker,
                    owner,
                    decl_id,
                    incremental::GeneratorKind::Pattern,
                )
            })
            .flatten()
        });
        checker.check_pattern_generator(owner)?;
        if let (Some(recorder), Some(pending)) = (body_recorder.as_mut(), pending) {
            recorder.finish_generator(checker, pending);
        }
    }
    for owner in checker.code_generators.keys().copied().collect::<Vec<_>>() {
        let decl_id = declaration(package, package_identities, owner);
        if incremental::try_reuse_generator(
            checker,
            incremental,
            owner,
            decl_id,
            incremental::GeneratorKind::Code,
        ) {
            continue;
        }
        let pending = body_recorder.as_ref().and_then(|recorder| {
            (incremental
                .record_upstream_packages
                .contains(&decl_id.package)
                && checker.source_declarations.owner(decl_id) == Some(owner))
            .then(|| {
                recorder.begin_generator(checker, owner, decl_id, incremental::GeneratorKind::Code)
            })
            .flatten()
        });
        checker.check_code_generator(owner)?;
        if let (Some(recorder), Some(pending)) = (body_recorder.as_mut(), pending) {
            recorder.finish_generator(checker, pending);
        }
    }
    for owner in checker.data_consumers.keys().copied().collect::<Vec<_>>() {
        let decl_id = declaration(package, package_identities, owner);
        if incremental::try_reuse_generator(
            checker,
            incremental,
            owner,
            decl_id,
            incremental::GeneratorKind::DataConsumer,
        ) {
            continue;
        }
        let pending = body_recorder.as_ref().and_then(|recorder| {
            (incremental
                .record_upstream_packages
                .contains(&decl_id.package)
                && checker.source_declarations.owner(decl_id) == Some(owner))
            .then(|| {
                recorder.begin_generator(
                    checker,
                    owner,
                    decl_id,
                    incremental::GeneratorKind::DataConsumer,
                )
            })
            .flatten()
        });
        checker.check_data_consumer(owner)?;
        if let (Some(recorder), Some(pending)) = (body_recorder.as_mut(), pending) {
            recorder.finish_generator(checker, pending);
        }
    }
    checker.check_all_quote_fn_arms()?;
    checker.check_all_pattern_functions()?;
    drop(_t_generators);
    let _t_source_fns = crate::timings::phase("32.body.source_functions");
    let mut deferred_upstream = BTreeMap::new();
    parallel::elaborate_source_functions_parallel(
        checker,
        &mut output,
        package,
        package_identities,
        incremental,
        &mut body_recorder,
        &mut deferred_upstream,
        functions,
        &mut materialized_pkg,
    )?;
    drop(_t_source_fns);
    let _t_post_assemble = crate::timings::phase("40.post.record_and_assemble");
    let mut recorded_bodies = body_recorder.map(|recorder| {
        let mut bodies = recorder.bodies;
        bodies.item_hashes = incremental::compute_package_item_hashes(package, package_identities);
        bodies.tracked_build_keys = checker.tracked_build_keys.clone();
        let mut max_ref_len = recorded_world.as_ref().map_or(0, |w| w.refinements.len());
        for cached in bodies.functions.values() {
            let end = cached.refinements_base as usize + cached.refinements_delta as usize;
            if end > max_ref_len {
                max_ref_len = end;
            }
        }
        bodies.body_refinements = checker.refinements.prefix(max_ref_len);
        bodies.declaration_world = recorded_world;
        bodies
    });
    let attributes = prepared_attributes;
    output
        .functions
        .extend(std::mem::take(&mut checker.checked_pattern_functions).into_values());
    checker.expand_test_templates(&mut output)?;
    output.normal_forms = checker.normal_form_metadata().into();
    output.normal_form_results = checker.normal_form_results();
    output.formed_nullary_nominals = checker.declared_theory.formed_nullary_nominals().clone();
    // Staged declaration values can remain in checked default descriptions and
    // invocation inputs even though only concrete residual bodies are emitted.
    // Identity metadata admits their phase; it never authorizes execution.
    for owner in checker.open_functions.keys().copied() {
        let ItemKind::Fn(sig, _) = &package.item(owner).unwrap().kind else {
            continue;
        };
        if sig.modifiers.is_normal_form_head {
            continue;
        }
        if sig.modifiers.is_comptime {
            let params = checker
                .type_parameters
                .get(&owner)
                .map_or(&[][..], Vec::as_slice);
            let type_parameters = checker
                .input_binders(params)
                .into_iter()
                .map(|parameter| parameter.declaration)
                .collect();
            output.open_function_identities.push(n::MethodLink {
                source: source(package.item(owner).unwrap().span),
                declaration: declaration(package, package_identities, owner),
                phase: n::FunctionPhase::Comptime,
                is_quote: sig.modifiers.is_quote,
                type_parameters,
            });
            continue;
        }
        if let Some(signature) = checker
            .declared_signature(owner)
            .map(|sig| sig.into_owned())
        {
            output
                .runtime_function_identities
                .push(checker.runtime_function_identity(owner, signature));
        }
    }
    output.function_parameters = checker.function_parameter_metadata().into();
    if deferred_upstream.is_empty() {
        output
            .functions
            .extend(std::mem::take(&mut checker.generated_functions).into_bodies());
    } else {
        let mut existing: BTreeSet<DeclarationId> =
            output.functions.iter().map(|f| f.declaration).collect();
        for gen_fn in checker.generated_functions.bodies_since(0) {
            if existing.insert(gen_fn.declaration) {
                output.functions.push(gen_fn.clone());
            }
        }
    }
    // Move finalized declaration tables out of `checker` without deep cloning.
    // Code methods belong to the elaboration world; ordinary execution keeps
    // the same trait/implementation identities without code-only member slots.
    let code_methods: BTreeSet<_> = checker
        .code_generators
        .keys()
        .chain(checker.pattern_generators.keys())
        .chain(checker.data_consumers.keys())
        .map(|owner| declaration(package, package_identities, *owner))
        .collect();
    let mut traits = std::sync::Arc::try_unwrap(std::mem::take(&mut checker.checked_traits))
        .map_or_else(|arc| arc.to_vec(), |owned| owned.into_vec());
    for interface in &mut traits {
        interface.methods.retain(|method| {
            !matches!(
                method.signature,
                nir::code_interfaces::MethodSignature::Generator(_)
                    | nir::code_interfaces::MethodSignature::PatternGenerator(_)
                    | nir::code_interfaces::MethodSignature::DataConsumer(_)
            )
        });
    }
    output.traits = traits.into();
    for (&decl_id, info) in &checker.named_implementations {
        output.set_named_implementation(decl_id, info.name.clone());
    }
    let mut implementations = std::mem::take(&mut *checker.checked_implementations);
    let published_local = std::mem::take(&mut checker.published_local_implementations);
    let had_published_local_impls = !published_local.is_empty();
    if !published_local.is_empty() {
        let mut emitted: BTreeSet<_> = implementations.iter().map(|i| i.declaration).collect();
        for imp in published_local {
            if emitted.insert(imp.declaration) {
                implementations.push(imp);
            }
        }
    }
    for implementation in &mut implementations {
        if !output.is_named_implementation(implementation.declaration)
            && let Some(trait_id) = implementation.interface
        {
            output.set_impl_slot_key(
                implementation.declaration,
                nir::ImplSlotKey::from_subject(trait_id, &implementation.subject),
            );
        }
        if !code_methods.is_empty() {
            implementation
                .methods
                .retain(|(_, body)| !code_methods.contains(body));
        }
    }
    output.implementations = implementations.into();
    output.statics = std::mem::take(&mut *checker.statics)
        .into_values()
        .collect();
    output.newtypes = std::mem::take(&mut *checker.newtypes)
        .into_values()
        .collect();
    output.structs = std::mem::take(&mut *checker.structs)
        .into_values()
        .collect();
    output.enums = std::mem::take(&mut *checker.enums).into_values().collect();
    output.alias_contracts = std::mem::take(&mut *checker.alias_contracts)
        .into_values()
        .collect();
    // Internal scalar packets use the same description publication boundary;
    // their return-transport role is metadata, not a separate enum emission path.
    output
        .internal_return_packets
        .extend(checker.computed_scalar_packets.iter().copied());
    output.internal_return_empty_replacements.extend(
        checker
            .internal_return_empty_replacements
            .iter()
            .map(|(key, value)| (*key, *value)),
    );
    output.refinements = std::mem::take(&mut checker.refinements);
    output.definition_attributes = std::mem::take(&mut checker.definition_attributes);
    output.member_attributes = std::mem::take(&mut *checker.member_attributes);
    output.volatile_storage = std::mem::take(&mut checker.volatile_storage);
    output.layout_alignments = std::mem::take(&mut checker.layout_alignments);
    let mut verified_upstream = crate::verification::flow::VerifiedUpstream::default();
    if !incremental.verified_upstream_packages.is_empty() {
        verified_upstream.packages = incremental.verified_upstream_packages.clone();
        for function in output
            .functions
            .iter()
            .chain(&checker.ordinary_behavior_functions)
        {
            if incremental
                .verified_upstream_packages
                .contains(&function.declaration.package)
                && checker
                    .source_declarations
                    .owner(function.declaration)
                    .is_some()
            {
                verified_upstream.functions.insert(function.declaration);
            }
        }
        for implementation in &output.implementations {
            if incremental
                .verified_upstream_packages
                .contains(&implementation.declaration.package)
                && checker
                    .source_declarations
                    .owner(implementation.declaration)
                    .is_some()
            {
                verified_upstream
                    .implementations
                    .insert(implementation.declaration);
            }
        }
    }
    drop(_t_post_assemble);
    let mut reachability_state = if !deferred_upstream.is_empty() {
        let _t = crate::timings::phase("41.post.hydrate_reachable");
        let state = reachability::hydrate_initial_reachable_upstream(
            checker,
            &mut output,
            incremental,
            &mut deferred_upstream,
            &mut verified_upstream,
        )?;
        verified_upstream
            .deferred_functions
            .extend(deferred_upstream.keys().copied());
        Some(state)
    } else {
        None
    };
    output.expansion_sources = std::mem::take(&mut checker.expansion_sources).into();
    output.match_plans = std::mem::take(&mut checker.match_plans).into_plans();
    output.safety_contracts = std::mem::take(&mut checker.safety_contracts);
    output.contract_boundaries = std::mem::take(&mut checker.contract_boundaries);
    let inherit_result = {
        let _t = crate::timings::phase("42.post.contracts_inherit");
        if verified_upstream.implementations.is_empty() {
            crate::verification::contracts::inherit(&mut output, &mut checker.next_temporary_binding)
        } else {
            crate::verification::contracts::inherit_incremental_skip_proofs(
                &mut output,
                &mut checker.next_temporary_binding,
                &verified_upstream,
            )
        }
    };
    inherit_result.map_err(|mut failure| {
        failure.source = failure
            .source
            .original(&output.expansion_sources)
            .unwrap_or(failure.source);
        Error {
            code: None,
            source: failure.source,
            message: failure.to_string(),
            primary_label: None,
            notes: Vec::new(),
            helps: Vec::new(),
            needs_context: false,
            needs_tactic: false,
            retry_after_capability_progress: false,
            incompatible_context: false,
        }
    })?;
    // Definition-side witnesses are analysis-only, including suppliers whose
    // inline alternatives must be checked before their inputs are supplied.
    output.runtime_domains = std::mem::take(&mut checker.runtime_domains);
    output.global_runtime_deliveries = std::mem::take(&mut checker.global_runtime_deliveries);
    output.reflection_spans = std::mem::take(&mut checker.reflection_spans);
    let (filtered_default_stability, filtered_predicate_stability) =
        if incremental.verified_upstream_packages.is_empty()
            || (checker.pending_default_stability.is_empty()
                && checker.pending_predicate_stability.is_empty())
        {
            (None, None)
        } else {
            let mut verified_spans = Vec::new();
            let mut unverified_spans = Vec::new();
            for (owner, info) in package.owners() {
                let range = source(info.node.expect_item().span);
                if range.expansion_index().is_some() || range.start >= range.end {
                    continue;
                }
                let pkg = declaration(package, package_identities, owner).package;
                if incremental.verified_upstream_packages.contains(&pkg) {
                    verified_spans.push((range.start, range.end));
                } else {
                    unverified_spans.push((range.start, range.end));
                }
            }
            let verified_spans = merge_span_intervals(verified_spans);
            let unverified_spans = merge_span_intervals(unverified_spans);
            let is_verified = |obs: &purity::StableObservation| {
                obs.source.expansion_index().is_none()
                    && obs.source.start < obs.source.end
                    && intervals_contain(&verified_spans, obs.source.start, obs.source.end)
                    && !intervals_overlap(&unverified_spans, obs.source.start, obs.source.end)
            };
            let defaults: Vec<_> = checker
                .pending_default_stability
                .iter()
                .filter(|obs| !is_verified(obs))
                .cloned()
                .collect();
            let predicates: Vec<_> = checker
                .pending_predicate_stability
                .iter()
                .filter(|obs| !is_verified(obs))
                .cloned()
                .collect();
            (Some(defaults), Some(predicates))
        };
    let default_obligations = filtered_default_stability
        .as_deref()
        .unwrap_or(&checker.pending_default_stability);
    let predicate_obligations = filtered_predicate_stability
        .as_deref()
        .unwrap_or(&checker.pending_predicate_stability);
    if !default_obligations.is_empty() || !predicate_obligations.is_empty() {
        let _t = crate::timings::phase("43.post.purity_defaults_predicates");
        purity::with_definition_bodies(
            &mut output,
            &mut checker.ordinary_behavior_functions,
            |output| {
                if !default_obligations.is_empty() {
                    purity::validate_defaults(output, default_obligations, &checker.protocols)?;
                }
                if !predicate_obligations.is_empty() {
                    purity::validate_predicates(output, predicate_obligations, &checker.protocols)?;
                }
                Ok(())
            },
        )?;
    }
    {
        let _t = crate::timings::phase("44.post.cmtt_expand_quote");
        cmtt::expand_quote_functions(
            &mut output,
            package,
            package_identities,
            &checker.protocols,
            &verified_upstream,
            &mut checker.next_temporary_binding,
            &mut checker.required_steps,
        )?;
    }
    if !incremental.verified_upstream_packages.is_empty() {
        for template in &output.quote_templates {
            if incremental
                .verified_upstream_packages
                .contains(&template.declaration.package)
                && checker
                    .source_declarations
                    .owner(template.declaration)
                    .is_some()
            {
                verified_upstream.functions.insert(template.declaration);
            }
        }
    }
    if let Some(state) = reachability_state.as_mut()
        && !deferred_upstream.is_empty()
        && !output.quote_templates.is_empty()
    {
        let newly_hydrated = reachability::hydrate_post_pass_reachable_upstream(
            state,
            checker,
            &mut output,
            incremental,
            &mut deferred_upstream,
            &mut verified_upstream,
            true,
            None,
        )?;
        if newly_hydrated > 0 {
            crate::verification::contracts::inherit_incremental_skip_proofs(
                &mut output,
                &mut checker.next_temporary_binding,
                &verified_upstream,
            )
            .map_err(|mut failure| {
                failure.source = failure
                    .source
                    .original(&output.expansion_sources)
                    .unwrap_or(failure.source);
                Error {
                    code: None,
                    source: failure.source,
                    message: failure.to_string(),
                    primary_label: None,
                    notes: Vec::new(),
                    helps: Vec::new(),
                    needs_context: false,
                    needs_tactic: false,
                    retry_after_capability_progress: false,
                    incompatible_context: false,
                }
            })?;
        }
    }
    output.quote_identity_cursor = checker.next_temporary_binding;
    output.definition_identity_cursor = checker.definition_identities.next();
    output.observed_associated_types =
        std::sync::Arc::new(std::mem::take(&mut checker.observed_associated_types));
    let mut prepared_catalog = {
        let _t = crate::timings::phase("45.post.prepared_catalog");
        if !had_published_local_impls {
            let mut index = std::mem::take(&mut checker.implementation_index);
            index.set_normal_form_metadata(output.normal_forms.clone());
            index.set_normal_form_results(output.normal_form_results.clone());
            index.sync_nominal_layouts(&output.structs, &output.enums, &output.newtypes);
            let mut domain_steps = usize::MAX / 4;
            if let Ok(domains) = output.declaration_parameter_domains_checked(&mut domain_steps) {
                let mut ok = true;
                for (&id, domain) in &domains {
                    if !index.parameter_domains().contains_key(&id)
                        && index.register_parameter_domain(id, domain.clone()).is_err()
                    {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    for (&runtime, domain) in &output.runtime_domains {
                        if index
                            .register_runtime_domain(runtime, domain.clone())
                            .is_err()
                        {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    crate::materialization::PreparedCatalog::from_index(std::sync::Arc::new(index))
                        .with_parameter_domains(std::sync::Arc::new(domains))
                } else {
                    crate::materialization::PreparedCatalog::default()
                }
            } else {
                crate::materialization::PreparedCatalog::default()
            }
        } else {
            crate::materialization::PreparedCatalog::default()
        }
    };
    if output
        .implementations
        .iter()
        .any(|i| !i.type_parameters.is_empty() || !i.requirements.is_empty())
    {
        let _t = crate::timings::phase("46.post.dispatch_instances");
        let default_dispatch_fuel = crate::ptc::Budget::default()
            .steps
            .saturating_add(output.functions.len().saturating_mul(1_000))
            .saturating_add(output.implementations.len().saturating_mul(1_000))
            .min(16_000_000);
        let allow_partial =
            incremental.check_only_reachable_upstream && !deferred_upstream.is_empty();
        let dispatch_seed = incremental
            .cached_upstream_bodies
            .as_deref()
            .and_then(|cached| cached.upstream_dispatch.as_ref());
        let seed_len = dispatch_seed.map_or(0, |d| d.instances.len());
        loop {
            let catalog = crate::materialization::BorrowedCatalog::from_prepared(
                &output,
                std::mem::take(&mut prepared_catalog),
            );
            let (dispatched, recorded_dispatch) =
                crate::materialization::dispatch_instances_incremental_with_source(
                    crate::materialization::DeclarationSource::Prepared(&catalog),
                    crate::ptc::Budget {
                        steps: checker
                            .protocols
                            .dispatch_fuel
                            .unwrap_or(default_dispatch_fuel),
                        ..crate::ptc::Budget::default()
                    },
                    &incremental.verified_upstream_packages,
                    dispatch_seed,
                    &incremental.record_upstream_packages,
                    allow_partial,
                )
                .map_err(|message| error(Span::default(), message))?;
            prepared_catalog = catalog.into_prepared();
            output.dispatch_instances = dispatched.into();
            if let (Some(bodies), Some(dispatch)) = (recorded_bodies.as_mut(), recorded_dispatch) {
                bodies.upstream_dispatch = Some(dispatch);
            }
            if let Some(state) = reachability_state.as_mut()
                && !deferred_upstream.is_empty()
            {
                let newly_hydrated = reachability::hydrate_post_pass_reachable_upstream(
                    state,
                    checker,
                    &mut output,
                    incremental,
                    &mut deferred_upstream,
                    &mut verified_upstream,
                    false,
                    Some(seed_len),
                )?;
                if newly_hydrated > 0 {
                    crate::verification::contracts::inherit_incremental_skip_proofs(
                        &mut output,
                        &mut checker.next_temporary_binding,
                        &verified_upstream,
                    )
                    .map_err(|mut failure| {
                        failure.source = failure
                            .source
                            .original(&output.expansion_sources)
                            .unwrap_or(failure.source);
                        Error {
                            code: None,
                            source: failure.source,
                            message: failure.to_string(),
                            primary_label: None,
                            notes: Vec::new(),
                            helps: Vec::new(),
                            needs_context: false,
                            needs_tactic: false,
                            retry_after_capability_progress: false,
                            incompatible_context: false,
                        }
                    })?;
                    continue;
                }
            }
            break;
        }
    }
    // Ordinary behavior witnesses cover all inline branches but are not
    // executable artifacts: their comptime inputs remain abstract.
    if !inspect_attributes {
        let _t = crate::timings::phase("47.post.purity_runtime_promises");
        purity::with_definition_bodies(
            &mut output,
            &mut checker.ordinary_behavior_functions,
            |output| {
                let catalog = crate::materialization::BorrowedCatalog::from_prepared(
                    output,
                    std::mem::take(&mut prepared_catalog),
                );
                let result = if verified_upstream.functions.is_empty() {
                    purity::validate_runtime_promises_incremental_with_catalog(
                        output,
                        &checker.protocols,
                        &crate::verification::flow::VerifiedUpstream::default(),
                        &catalog,
                    )
                } else {
                    purity::validate_runtime_promises_incremental_with_catalog(
                        output,
                        &checker.protocols,
                        &verified_upstream,
                        &catalog,
                    )
                };
                prepared_catalog = catalog.into_prepared();
                result
            },
        )?;
    }
    let flow_result = {
        let _t = crate::timings::phase("48.post.flow_validate_machine_ops");
        match incremental.jobs {
            Some(jobs) => crate::verification::flow::validate_machine_operations_with_jobs(
                &output,
                &verified_upstream,
                jobs,
            ),
            None => crate::verification::flow::validate_machine_operations_incremental(
                &output,
                &verified_upstream,
            ),
        }
    };
    flow_result.map_err(|mut failure| {
        failure.source = failure
            .source
            .original(&output.expansion_sources)
            .unwrap_or(failure.source);
        Error {
            code: None,
            source: failure.source,
            message: failure.to_string(),
            primary_label: None,
            notes: Vec::new(),
            helps: Vec::new(),
            needs_context: false,
            needs_tactic: false,
            retry_after_capability_progress: false,
            incompatible_context: false,
        }
    })?;
    if !inspect_attributes {
        let _t = crate::timings::phase("49.post.memory_effects_verify");
        let mut param_names: BTreeMap<DeclarationId, Vec<String>> = BTreeMap::new();
        for (owner, info) in checker.package.owners() {
            let sig = match &info.node.expect_item().kind {
                ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig) => sig,
                _ => continue,
            };
            let decl = declaration(checker.package, &checker.package_identities, owner);
            let names = sig
                .params
                .iter()
                .map(|p| p.name.name.as_str().to_string())
                .collect();
            param_names.insert(decl, names);
        }
        let mut memory_limits = crate::verification::Limits::default();
        memory_limits.arithmetic.steps = 2_000_000;
        crate::verification::memory_effects::verify_package_incremental_with_param_names(
            &output,
            &verified_upstream.packages,
            Some(&param_names),
            &mut memory_limits,
        )
        .map_err(|failure| {
            let src = failure
                .source
                .original(&output.expansion_sources)
                .unwrap_or(failure.source);
            let code = failure.error_code();
            let primary_label = failure.primary_label();
            let message = format!("{}: {}", failure.headline(), primary_label);
            let notes = failure
                .notes
                .into_iter()
                .map(|(note_src, message)| DiagnosticNote {
                    source: note_src
                        .original(&output.expansion_sources)
                        .unwrap_or(note_src),
                    message,
                })
                .collect();
            let helps = failure.fix_it.into_iter().collect();
            Error {
                code: Some(code),
                source: src,
                message,
                primary_label: Some(primary_label),
                notes,
                helps,
                needs_context: false,
                needs_tactic: false,
                retry_after_capability_progress: false,
                incompatible_context: false,
            }
        })?;
    }
    {
        let _t = crate::timings::phase("50.post.delivered_types_admit");
        delivered_types::admit(
            &checker.delivered_types,
            &output,
            &mut checker.required_steps,
        )?;
    }
    let warnings = std::mem::take(&mut checker.warnings);
    Ok((
        output,
        attributes,
        recorded_bodies,
        warnings,
        prepared_catalog,
    ))
}

impl Checker<'_, '_> {
    fn resolve_derivation_defaults(
        &mut self,
        resolved_defaults: &mut BTreeMap<(OwnerId, u32), OwnerId>,
        validated_deriver_attrs: &mut BTreeSet<OwnerId>,
    ) -> Result<(), Error> {
        let (evaluated, _) = self.evaluate_attributes_filtered(false, |attribute| {
            let hir::AttributeTarget::Definition(owner) = attribute.target else {
                return false;
            };
            matches!(
                self.package.item(owner).map(|item| &item.kind),
                Some(ItemKind::Deriver(_) | ItemKind::Derive(_))
            )
        })?;
        let markers = if evaluated.is_empty() {
            Vec::new()
        } else {
            let mut budget = comptime_runtime::Budget {
                steps: usize::try_from(self.required_steps).unwrap_or(usize::MAX),
                ..Default::default()
            };
            let before = budget.steps;
            let result = (|| {
                let selected = attributes::merge(&evaluated, 1024, &mut budget)?;
                let markers =
                    attributes::default_strategy_markers(self.package, &selected, &mut budget)?;
                for target in &selected {
                    let hir::AttributeTarget::Definition(owner) = target.target else {
                        continue;
                    };
                    if self
                        .package
                        .item(owner)
                        .is_some_and(|item| matches!(item.kind, ItemKind::Deriver(_)))
                        && target
                            .iter()
                            .all(|(key, _)| key == "__flurry_derivation_default")
                    {
                        validated_deriver_attrs.insert(owner);
                    }
                }
                Ok(markers)
            })();
            self.required_steps = self
                .required_steps
                .saturating_sub((before - budget.steps) as u64);
            result.map_err(|failure: attributes::MergeFailure| Error {
                code: None,
                source: failure.source,
                message: failure.message,
                primary_label: None,
                notes: Vec::new(),
                helps: Vec::new(),
                needs_context: false,
                needs_tactic: false,
                retry_after_capability_progress: false,
                incompatible_context: false,
            })?
        };

        let mut registry = crate::derivation::Registry::default();
        let mut strategy_owners = BTreeMap::new();
        let mut strategy_params: BTreeMap<DeclarationId, Vec<DeclarationId>> = BTreeMap::new();
        let mut strategy_param_types: BTreeMap<DeclarationId, Vec<Term>> = BTreeMap::new();
        let mut strategy_requirements: BTreeMap<DeclarationId, Vec<n::TypePredicate>> =
            BTreeMap::new();
        let mut default_coherence_index = crate::implementation::Index::for_builtin_packages(
            self.target,
            self.protocols
                .builtin_implementation_packages
                .iter()
                .copied(),
        );
        for (id, domain) in self.implementation_index.parameter_domains() {
            default_coherence_index
                .register_parameter_domain(*id, domain.clone())
                .map_err(|message| {
                    let span = self
                        .parameter_domain_owners
                        .get(id)
                        .and_then(|owner| self.package.item(*owner))
                        .map_or(Span::default(), |item| item.span);
                    error(span, message)
                })?;
        }
        default_coherence_index.set_normal_form_metadata(self.normal_form_metadata());
        default_coherence_index.set_normal_form_results(self.normal_form_results());
        for marker in markers {
            if !marker.enabled {
                continue;
            }
            let Some(item) = self.package.item(marker.owner) else {
                continue;
            };
            let ItemKind::Deriver(generator) = &item.kind else {
                continue;
            };
            self.ensure_contract(marker.owner, item.span)?;
            self.signature_owner = Some(marker.owner);
            self.context = self.definition_context(marker.owner);
            let subject_self = self.self_type(marker.owner, item.span)?;
            let instance =
                self.interface_expr_optional_subject(generator.trait_ref, Some(&subject_self))?;
            let decl = declaration(self.package, &self.package_identities, marker.owner);
            // Two-tier orphan ladder: `^attrs.derivation.default` default derivers
            // are locked to the trait's declaring module or its non-package-root
            // submodules (preserving Wave 0 built-in package exemption).
            let deriver_mod = self.package.owner_module(marker.owner);
            if deriver_mod != 0
                && !self
                    .protocols
                    .builtin_implementation_packages
                    .contains(&decl.package)
            {
                let in_trait_subtree = instance.declaration.package == decl.package
                    && self
                        .source_declarations
                        .owner(instance.declaration)
                        .is_some_and(|trait_owner| {
                            let trait_mod = self.package.owner_module(trait_owner);
                            trait_mod == 0
                                || self
                                    .package
                                    .is_in_non_root_module_subtree(deriver_mod, trait_mod)
                        });
                if !in_trait_subtree {
                    let mut diagnostic = error(
                        item.span,
                        "orphan default derivation strategy: `^attrs.derivation.default` deriver must be defined in the trait's declaring module or a non-package-root submodule",
                    )
                    .with_code(codes::DERIVATION);
                    if marker.source.start < marker.source.end {
                        diagnostic.source = marker.source;
                    }
                    return Err(diagnostic);
                }
            }
            registry
                .register(
                    crate::derivation::DefaultStrategy {
                        declaration: decl,
                        interface: instance.declaration,
                        interface_arguments: instance.arguments.clone(),
                    },
                    crate::ptc::Budget::default(),
                )
                .map_err(|failure| {
                    let message = match failure {
                        crate::implementation::Error::Ownership(
                            crate::implementation::OwnershipError::NoLocalIdentity,
                        ) => "default derivation strategy requires a local trait or trait argument",
                        crate::implementation::Error::Ownership(
                            crate::implementation::OwnershipError::OpenBeforeLocalIdentity,
                        ) => "default derivation strategy trait arguments must establish a local identity before open parameters",
                        crate::implementation::Error::Ownership(
                            crate::implementation::OwnershipError::InherentRequiresLocalNominal,
                        ) => "default derivation strategy ownership requires a trait or nominal identity",
                        crate::implementation::Error::DuplicateDeclaration(_) => {
                            "conflicting default derivation strategy registration"
                        }
                        crate::implementation::Error::BudgetExhausted => {
                            "default derivation strategy registration budget exhausted"
                        }
                        crate::implementation::Error::InvalidPhaseHead(_)
                        | crate::implementation::Error::AmbiguousPhaseRelationship
                        | crate::implementation::Error::UndeterminedPhaseRelationship(_) => {
                            "invalid default derivation strategy ownership"
                        }
                    };
                    let mut diagnostic = error(item.span, message);
                    if marker.source.start < marker.source.end {
                        diagnostic.source = marker.source;
                    }
                    diagnostic
                })?;
            let params = self
                .type_parameters
                .get(&marker.owner)
                .cloned()
                .unwrap_or_default();
            let param_types = self
                .trait_parameter_types
                .get(&marker.owner)
                .filter(|domains| domains.len() == params.len())
                .cloned()
                .unwrap_or_default();
            let requirements = self
                .requirements
                .get(&marker.owner)
                .cloned()
                .unwrap_or_default();
            let mut coherence_params = params.clone();
            let mut coherence_param_types = param_types.clone();
            if !coherence_params.contains(&decl) {
                coherence_params.push(decl);
                coherence_param_types.push(Term::Primitive(P::Type));
            }
            // Every default strategy uses the same fixed concrete subject so
            // coherence never introduces a precision tie-break between default
            // strategies and proves pairwise disjointness over full trait args
            // and declaration requirements in PTC.
            default_coherence_index
                .insert(
                    crate::implementation::ImplementationHead {
                        declaration: decl,
                        interface: Some(instance.declaration),
                        interface_arguments: instance.arguments,
                        subject: Term::Primitive(P::Bool),
                        type_parameters: coherence_params,
                        parameter_types: coherence_param_types,
                        requirements: requirements.clone(),
                    },
                    crate::ptc::Budget::default(),
                )
                .map_err(|failure| {
                    let mut diagnostic = error(
                        item.span,
                        format!(
                            "default derivation strategy coherence admission failed: {}",
                            self.fmt_impl_error(&failure)
                        ),
                    )
                    .with_code(codes::DERIVATION);
                    if marker.source.start < marker.source.end {
                        diagnostic.source = marker.source;
                    }
                    diagnostic
                })?;
            let mut match_params = params;
            if !match_params.contains(&decl) {
                match_params.push(decl);
            }
            strategy_owners.insert(decl, marker.owner);
            strategy_params.insert(decl, match_params);
            strategy_param_types.insert(decl, param_types);
            strategy_requirements.insert(decl, requirements);
        }

        let coherence_context = self.nominal_context();
        let default_coherence = default_coherence_index
            .check_type_coherence_by_interface(&coherence_context, crate::ptc::Budget::default());
        if !default_coherence_index.verify_type_coherence_by_interface(
            &default_coherence,
            &coherence_context,
            crate::ptc::Budget::default(),
        ) {
            let pair = default_coherence
                .pairs
                .iter()
                .find(|(_, _, result)| !result.is_proved());
            let (span, notes) = if let Some((left, right, _)) = pair {
                let right_span = strategy_owners
                    .get(right)
                    .and_then(|owner| self.package.item(*owner))
                    .map_or(Span::default(), |item| item.span);
                let mut notes = Vec::new();
                if let Some(left_item) = strategy_owners
                    .get(left)
                    .and_then(|owner| self.package.item(*owner))
                {
                    notes.push(DiagnosticNote {
                        source: source(left_item.span),
                        message: format!(
                            "conflicting default derivation strategy `{}` registered here",
                            left_item.ident.name
                        ),
                    });
                }
                (right_span, notes)
            } else {
                let first_span = strategy_owners
                    .values()
                    .next()
                    .and_then(|owner| self.package.item(*owner))
                    .map_or(Span::default(), |item| item.span);
                (first_span, Vec::new())
            };
            let mut diagnostic = error(
                span,
                format!(
                    "ambiguous default derivation strategies for trait: registration overlap is not provably disjoint{}",
                    pair.map_or_else(
                        || " (coherence budget or proof replay incomplete)".into(),
                        |(left, right, reason)| format!(
                            " between `{}` and `{}`: {reason}",
                            self.fmt_decl(*left),
                            self.fmt_decl(*right)
                        )
                    )
                ),
            )
            .with_code(codes::COHERENCE_OVERLAP)
            .with_primary_label("overlapping default derivation strategy");
            diagnostic.notes.extend(notes);
            return Err(diagnostic);
        }

        let mut select_fuel = 100_000usize;
        for (request_owner, info) in self.package.owners() {
            let item = info.node.expect_item();
            let ItemKind::Derive(request) = &item.kind else {
                continue;
            };
            if request
                .targets
                .iter()
                .all(|target| target.strategy.is_some())
            {
                continue;
            }
            self.ensure_contract(request_owner, item.span)?;
            self.signature_owner = Some(request_owner);
            self.context = self.definition_context(request_owner);
            let subject = self.type_expr(request.self_ty)?;
            let visible: BTreeSet<DeclarationId> = self
                .package
                .derive_visible_strategies
                .get(&request_owner)
                .into_iter()
                .flat_map(|defs| defs.iter())
                .filter_map(|def_id| self.package.definition_owner(*def_id))
                .map(|owner| declaration(self.package, &self.package_identities, owner))
                .collect();
            for (target_index, target) in request.targets.iter().enumerate() {
                if target.strategy.is_some() {
                    continue;
                }
                let requested = self.interface_expr_for(target.trait_ref, &subject)?;
                let selection = registry
                    .select(
                        requested.declaration,
                        &visible,
                        &mut select_fuel,
                        |candidate, fuel| {
                            if candidate.interface_arguments.len() != requested.arguments.len() {
                                return Ok(crate::derivation::Applicability::Rejected);
                            }
                            let params = strategy_params
                                .get(&candidate.declaration)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            let mut bindings = BTreeMap::new();
                            let matched = if params.is_empty() {
                                match_default_strategy_pairs(
                                    &candidate.interface_arguments,
                                    &requested.arguments,
                                    &[],
                                    &mut bindings,
                                    fuel,
                                )?
                            } else {
                                match_default_strategy_pairs(
                                    &candidate.interface_arguments,
                                    &requested.arguments,
                                    params,
                                    &mut bindings,
                                    fuel,
                                )?
                            };
                            if !matched {
                                return Ok(crate::derivation::Applicability::Rejected);
                            }
                            let reqs = strategy_requirements
                                .get(&candidate.declaration)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            if !reqs.is_empty() {
                                let param_types = strategy_param_types
                                    .get(&candidate.declaration)
                                    .map(Vec::as_slice)
                                    .unwrap_or(&[]);
                                let mut binders = Vec::new();
                                let mut replacements = Vec::new();
                                binders.push(nir::DeclarationParameter::comptime(
                                    candidate.declaration,
                                    &Term::Primitive(P::Type),
                                ));
                                replacements.push(subject.clone());
                                for (index, param) in params.iter().enumerate() {
                                    if *param == candidate.declaration {
                                        continue;
                                    }
                                    if let Some(bound) = bindings.get(param) {
                                        let domain = param_types
                                            .get(index)
                                            .cloned()
                                            .unwrap_or_else(|| Term::Primitive(P::Type));
                                        binders.push(nir::DeclarationParameter::comptime(
                                            *param, &domain,
                                        ));
                                        replacements.push(bound.clone());
                                    }
                                }
                                let mut pending = false;
                                for req in reqs {
                                    if default_strategy_predicate_has_trait(req) {
                                        continue;
                                    }
                                    let Ok(instantiated) =
                                        req.instantiate_parameters(&binders, &replacements)
                                    else {
                                        return Ok(crate::derivation::Applicability::Rejected);
                                    };
                                    let goal = crate::ptc::Formula::from_predicate(&instantiated);
                                    match self.context.prove(goal, crate::ptc::Budget::default()) {
                                        crate::ptc::Outcome::Entailed(_) => {}
                                        crate::ptc::Outcome::NotEntailed(_)
                                        | crate::ptc::Outcome::IllFormed(_) => {
                                            return Ok(crate::derivation::Applicability::Rejected);
                                        }
                                        crate::ptc::Outcome::Unknown { .. } => {
                                            pending = true;
                                        }
                                    }
                                }
                                if pending {
                                    return Ok(crate::derivation::Applicability::Pending);
                                }
                            }
                            Ok(crate::derivation::Applicability::Applicable)
                        },
                    )
                    .map_err(|failure| {
                        let message = match failure {
                            crate::implementation::Error::BudgetExhausted => {
                                "default derivation strategy selection budget exhausted"
                            }
                            _ => "default derivation strategy selection failed",
                        };
                        error(target.trait_ref.span, message)
                    })?;
                match selection {
                    crate::derivation::Selection::Unique(decl) => {
                        resolved_defaults
                            .insert((request_owner, target_index as u32), strategy_owners[&decl]);
                    }
                    crate::derivation::Selection::Missing => {
                        return Err(error(
                            target.trait_ref.span,
                            "no applicable default derivation strategy found",
                        ));
                    }
                    crate::derivation::Selection::Ambiguous(_) => {
                        return Err(error(
                            target.trait_ref.span,
                            "ambiguous default derivation strategies for trait",
                        ));
                    }
                    crate::derivation::Selection::Pending { .. } => {
                        return Err(error(
                            target.trait_ref.span,
                            "default derivation strategy applicability could not be resolved",
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

const DEFAULT_STRATEGY_MATCH_MAX_DEPTH: usize = 128;

fn default_strategy_predicate_has_trait(predicate: &n::TypePredicate) -> bool {
    let mut stack = vec![predicate];
    while let Some(current) = stack.pop() {
        match current {
            n::TypePredicate::Trait(_) => return true,
            n::TypePredicate::Not(inner) => stack.push(inner),
            n::TypePredicate::And(parts) | n::TypePredicate::Or(parts) => stack.extend(parts),
            n::TypePredicate::Bool(_)
            | n::TypePredicate::Equal(..)
            | n::TypePredicate::IntLe(..)
            | n::TypePredicate::Kind(..)
            | n::TypePredicate::NotSized(..)
            | n::TypePredicate::HasField { .. }
            | n::TypePredicate::InUniverse(..)
            | n::TypePredicate::Qualified(..)
            | n::TypePredicate::HasSlot { .. }
            | n::TypePredicate::Matches { .. }
            | n::TypePredicate::Compatible { .. }
            | n::TypePredicate::Subtype { .. }
            | n::TypePredicate::BvUnsignedLe { .. }
            | n::TypePredicate::BvSignedLe { .. }
            | n::TypePredicate::HasHeadShape { .. }
            | n::TypePredicate::IntCongruent { .. }
            | n::TypePredicate::RowContains { .. }
            | n::TypePredicate::RowSubset { .. }
            | n::TypePredicate::RowDisjoint { .. }
            | n::TypePredicate::PredicateCall { .. } => {}
        }
    }
    false
}

#[derive(Clone)]
enum DefaultStrategyMatch<'a> {
    Term(&'a Term, &'a Term, usize),
    ErrorSet {
        pat_errors: &'a [Term],
        pat_result: &'a Term,
        act_errors: &'a [Term],
        act_result: &'a Term,
        depth: usize,
    },
    EffectRow {
        pat_effects: &'a [nir::effects::Operation],
        pat_result: &'a Term,
        act_effects: &'a [nir::effects::Operation],
        act_result: &'a Term,
        depth: usize,
    },
}

fn match_default_strategy_pairs(
    patterns: &[Term],
    actuals: &[Term],
    params: &[DeclarationId],
    bindings: &mut BTreeMap<DeclarationId, Term>,
    fuel: &mut usize,
) -> Result<bool, crate::implementation::Error> {
    if patterns.len() != actuals.len() {
        return Ok(false);
    }
    let mut obligations: Vec<_> = patterns
        .iter()
        .zip(actuals)
        .rev()
        .map(|(pattern, actual)| DefaultStrategyMatch::Term(pattern, actual, 0))
        .collect();
    match_default_strategy_obligations(&mut obligations, params, bindings, fuel)
}

fn match_default_strategy_obligations(
    obligations: &mut Vec<DefaultStrategyMatch<'_>>,
    params: &[DeclarationId],
    bindings: &mut BTreeMap<DeclarationId, Term>,
    fuel: &mut usize,
) -> Result<bool, crate::implementation::Error> {
    while let Some(obligation) = obligations.pop() {
        *fuel = fuel
            .checked_sub(1)
            .ok_or(crate::implementation::Error::BudgetExhausted)?;
        match obligation {
            DefaultStrategyMatch::Term(pattern, actual, depth) => {
                if depth > DEFAULT_STRATEGY_MATCH_MAX_DEPTH {
                    return Err(crate::implementation::Error::BudgetExhausted);
                }
                if !push_default_strategy_term_step(
                    pattern,
                    actual,
                    params,
                    bindings,
                    obligations,
                    fuel,
                    depth,
                )? {
                    return Ok(false);
                }
            }
            DefaultStrategyMatch::ErrorSet {
                pat_errors,
                pat_result,
                act_errors,
                act_result,
                depth,
            } => {
                if depth > DEFAULT_STRATEGY_MATCH_MAX_DEPTH {
                    return Err(crate::implementation::Error::BudgetExhausted);
                }
                let mut covered = vec![false; act_errors.len()];
                return match_default_strategy_error_set(
                    pat_errors,
                    0,
                    pat_result,
                    act_errors,
                    act_result,
                    &mut covered,
                    obligations,
                    params,
                    bindings,
                    fuel,
                    depth,
                );
            }
            DefaultStrategyMatch::EffectRow {
                pat_effects,
                pat_result,
                act_effects,
                act_result,
                depth,
            } => {
                if depth > DEFAULT_STRATEGY_MATCH_MAX_DEPTH {
                    return Err(crate::implementation::Error::BudgetExhausted);
                }
                if pat_effects.len() > act_effects.len() {
                    return Ok(false);
                }
                let mut consumed = vec![false; act_effects.len()];
                return match_default_strategy_effect_row(
                    pat_effects,
                    0,
                    pat_result,
                    act_effects,
                    act_result,
                    &mut consumed,
                    obligations,
                    params,
                    bindings,
                    fuel,
                    depth,
                );
            }
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn match_default_strategy_error_set(
    pat_errors: &[Term],
    index: usize,
    pat_result: &Term,
    act_errors: &[Term],
    act_result: &Term,
    covered: &mut [bool],
    rest: &[DefaultStrategyMatch<'_>],
    params: &[DeclarationId],
    bindings: &mut BTreeMap<DeclarationId, Term>,
    fuel: &mut usize,
    depth: usize,
) -> Result<bool, crate::implementation::Error> {
    if depth > DEFAULT_STRATEGY_MATCH_MAX_DEPTH {
        return Err(crate::implementation::Error::BudgetExhausted);
    }
    *fuel = fuel
        .checked_sub(1)
        .ok_or(crate::implementation::Error::BudgetExhausted)?;
    if index == pat_errors.len() {
        let uncovered: Vec<Term> = act_errors
            .iter()
            .zip(covered.iter())
            .filter_map(|(err, &used)| (!used).then(|| err.clone()))
            .collect();
        // If pat_result is already bound to an ErrorResult whose labels lie
        // inside act_errors and cover all uncovered labels, idempotence of
        // error label sets makes the combined result equal to act_errors ! act_result.
        if let Term::Rigid { declaration, .. } = pat_result
            && params.contains(declaration)
            && let Some(Term::ErrorResult {
                errors: bound_errors,
                result: bound_result,
            }) = bindings.get(declaration)
        {
            let labels_match = bound_errors.iter().all(|e| act_errors.contains(e))
                && uncovered.iter().all(|e| bound_errors.contains(e));
            if labels_match {
                let mut next_obligations = rest.to_vec();
                let mut closed_bindings = BTreeMap::new();
                if match_default_strategy_pairs(
                    std::slice::from_ref(bound_result.as_ref()),
                    std::slice::from_ref(act_result),
                    &[],
                    &mut closed_bindings,
                    fuel,
                )? && match_default_strategy_obligations(
                    &mut next_obligations,
                    params,
                    bindings,
                    fuel,
                )? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        let residual = if uncovered.is_empty() {
            act_result.clone()
        } else {
            Term::error_result(uncovered, act_result.clone())
        };
        let mut next_obligations = rest.to_vec();
        next_obligations.push(DefaultStrategyMatch::Term(pat_result, &residual, depth + 1));
        return match_default_strategy_obligations(&mut next_obligations, params, bindings, fuel);
    }
    let pat_label = &pat_errors[index];
    for (act_index, act_label) in act_errors.iter().enumerate() {
        *fuel = fuel
            .checked_sub(1)
            .ok_or(crate::implementation::Error::BudgetExhausted)?;
        let mut branch_bindings = bindings.clone();
        let mut label_obligations =
            vec![DefaultStrategyMatch::Term(pat_label, act_label, depth + 1)];
        if !match_default_strategy_obligations(
            &mut label_obligations,
            params,
            &mut branch_bindings,
            fuel,
        )? {
            continue;
        }
        let prev_covered = covered[act_index];
        covered[act_index] = true;
        if match_default_strategy_error_set(
            pat_errors,
            index + 1,
            pat_result,
            act_errors,
            act_result,
            covered,
            rest,
            params,
            &mut branch_bindings,
            fuel,
            depth + 1,
        )? {
            *bindings = branch_bindings;
            return Ok(true);
        }
        covered[act_index] = prev_covered;
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn match_default_strategy_effect_row(
    pat_effects: &[nir::effects::Operation],
    index: usize,
    pat_result: &Term,
    act_effects: &[nir::effects::Operation],
    act_result: &Term,
    consumed: &mut [bool],
    rest: &[DefaultStrategyMatch<'_>],
    params: &[DeclarationId],
    bindings: &mut BTreeMap<DeclarationId, Term>,
    fuel: &mut usize,
    depth: usize,
) -> Result<bool, crate::implementation::Error> {
    if depth > DEFAULT_STRATEGY_MATCH_MAX_DEPTH {
        return Err(crate::implementation::Error::BudgetExhausted);
    }
    *fuel = fuel
        .checked_sub(1)
        .ok_or(crate::implementation::Error::BudgetExhausted)?;
    if index == pat_effects.len() {
        let remaining: Vec<nir::effects::Operation> = act_effects
            .iter()
            .zip(consumed.iter())
            .filter_map(|(op, &used)| (!used).then(|| op.clone()))
            .collect();
        let residual = if remaining.is_empty() {
            act_result.clone()
        } else {
            Term::computation(remaining, act_result.clone())
        };
        let mut next_obligations = rest.to_vec();
        next_obligations.push(DefaultStrategyMatch::Term(pat_result, &residual, depth + 1));
        return match_default_strategy_obligations(&mut next_obligations, params, bindings, fuel);
    }
    let pat_op = &pat_effects[index];
    for (act_index, act_op) in act_effects.iter().enumerate() {
        *fuel = fuel
            .checked_sub(1)
            .ok_or(crate::implementation::Error::BudgetExhausted)?;
        if consumed[act_index]
            || pat_op.declaration != act_op.declaration
            || pat_op.arguments.len() != act_op.arguments.len()
        {
            continue;
        }
        // Skip duplicate identical unconsumed effect entries to avoid redundant branches.
        if act_effects[..act_index]
            .iter()
            .enumerate()
            .any(|(prev_idx, prev_op)| !consumed[prev_idx] && prev_op == act_op)
        {
            continue;
        }
        let mut branch_bindings = bindings.clone();
        let mut op_obligations: Vec<_> = pat_op
            .arguments
            .iter()
            .zip(&act_op.arguments)
            .rev()
            .map(|(p, a)| DefaultStrategyMatch::Term(p, a, depth + 1))
            .collect();
        if !match_default_strategy_obligations(
            &mut op_obligations,
            params,
            &mut branch_bindings,
            fuel,
        )? {
            continue;
        }
        consumed[act_index] = true;
        if match_default_strategy_effect_row(
            pat_effects,
            index + 1,
            pat_result,
            act_effects,
            act_result,
            consumed,
            rest,
            params,
            &mut branch_bindings,
            fuel,
            depth + 1,
        )? {
            *bindings = branch_bindings;
            return Ok(true);
        }
        consumed[act_index] = false;
    }
    Ok(false)
}

fn push_default_strategy_pairs<'a>(
    patterns: &'a [Term],
    actuals: &'a [Term],
    obligations: &mut Vec<DefaultStrategyMatch<'a>>,
    depth: usize,
) -> bool {
    if patterns.len() != actuals.len() {
        return false;
    }
    obligations.extend(
        patterns
            .iter()
            .zip(actuals)
            .rev()
            .map(|(p, a)| DefaultStrategyMatch::Term(p, a, depth)),
    );
    true
}

fn push_default_strategy_term_step<'a>(
    pattern: &'a Term,
    actual: &'a Term,
    params: &[DeclarationId],
    bindings: &mut BTreeMap<DeclarationId, Term>,
    obligations: &mut Vec<DefaultStrategyMatch<'a>>,
    fuel: &mut usize,
    depth: usize,
) -> Result<bool, crate::implementation::Error> {
    if let Term::Rigid { declaration, sort } = pattern
        && params.contains(declaration)
    {
        if actual.sort() != *sort {
            return Ok(false);
        }
        return match bindings.get(declaration) {
            Some(previous) => {
                if previous == actual {
                    Ok(true)
                } else {
                    let mut closed = BTreeMap::new();
                    match_default_strategy_pairs(
                        std::slice::from_ref(previous),
                        std::slice::from_ref(actual),
                        &[],
                        &mut closed,
                        fuel,
                    )
                }
            }
            None => {
                bindings.insert(*declaration, actual.clone());
                Ok(true)
            }
        };
    }
    let next_depth = depth + 1;
    match (pattern, actual) {
        (
            Term::Nominal {
                declaration: a_decl,
                arguments: a_args,
            },
            Term::Nominal {
                declaration: b_decl,
                arguments: b_args,
            },
        ) => Ok(a_decl == b_decl
            && push_default_strategy_pairs(a_args, b_args, obligations, next_depth)),
        (
            Term::NormalForm {
                head: a_head,
                sort: a_sort,
                arguments: a_args,
            },
            Term::NormalForm {
                head: b_head,
                sort: b_sort,
                arguments: b_args,
            },
        ) => Ok(a_head == b_head
            && a_sort == b_sort
            && push_default_strategy_pairs(a_args, b_args, obligations, next_depth)),
        (Term::Tuple(a), Term::Tuple(b))
        | (Term::TupleValue(a), Term::TupleValue(b))
        | (Term::ClosureContextValue(a), Term::ClosureContextValue(b)) => {
            Ok(push_default_strategy_pairs(a, b, obligations, next_depth))
        }
        (
            Term::ListConcat {
                ty: a_ty,
                parts: a_parts,
            },
            Term::ListConcat {
                ty: b_ty,
                parts: b_parts,
            },
        ) => {
            if !push_default_strategy_pairs(a_parts, b_parts, obligations, next_depth) {
                return Ok(false);
            }
            obligations.push(DefaultStrategyMatch::Term(a_ty, b_ty, next_depth));
            Ok(true)
        }
        (Term::Record(a), Term::Record(b)) | (Term::RecordValue(a), Term::RecordValue(b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            for ((a_name, a_val), (b_name, b_val)) in a.iter().zip(b).rev() {
                if a_name != b_name {
                    return Ok(false);
                }
                obligations.push(DefaultStrategyMatch::Term(a_val, b_val, next_depth));
            }
            Ok(true)
        }
        (
            Term::NominalValue {
                ty: a_ty,
                variant: a_var,
                fields: a_fields,
            },
            Term::NominalValue {
                ty: b_ty,
                variant: b_var,
                fields: b_fields,
            },
        ) => {
            if a_var != b_var
                || !push_default_strategy_pairs(a_fields, b_fields, obligations, next_depth)
            {
                return Ok(false);
            }
            obligations.push(DefaultStrategyMatch::Term(a_ty, b_ty, next_depth));
            Ok(true)
        }
        (
            Term::OptionalValue {
                ty: a_ty,
                value: a_val,
            },
            Term::OptionalValue {
                ty: b_ty,
                value: b_val,
            },
        ) => {
            match (a_val, b_val) {
                (None, None) => {}
                (Some(a), Some(b)) => {
                    obligations.push(DefaultStrategyMatch::Term(a, b, next_depth));
                }
                _ => return Ok(false),
            }
            obligations.push(DefaultStrategyMatch::Term(a_ty, b_ty, next_depth));
            Ok(true)
        }
        (
            Term::ErrorValue {
                ty: a_ty,
                label: a_lbl,
                value: a_val,
            },
            Term::ErrorValue {
                ty: b_ty,
                label: b_lbl,
                value: b_val,
            },
        ) => {
            match (a_lbl, b_lbl) {
                (None, None) => {}
                (Some(a), Some(b)) => {
                    obligations.push(DefaultStrategyMatch::Term(a, b, next_depth));
                }
                _ => return Ok(false),
            }
            obligations.push(DefaultStrategyMatch::Term(a_val, b_val, next_depth));
            obligations.push(DefaultStrategyMatch::Term(a_ty, b_ty, next_depth));
            Ok(true)
        }
        (Term::RuntimeField { base: a, index: i }, Term::RuntimeField { base: b, index: j }) => {
            if i != j {
                return Ok(false);
            }
            obligations.push(DefaultStrategyMatch::Term(a, b, next_depth));
            Ok(true)
        }
        (Term::Optional(a), Term::Optional(b))
        | (Term::Pointer(a), Term::Pointer(b))
        | (Term::Lift(a), Term::Lift(b))
        | (Term::ComptimeFunction(a), Term::ComptimeFunction(b))
        | (Term::UnsafeFunction(a), Term::UnsafeFunction(b))
        | (Term::PureFunction(a), Term::PureFunction(b)) => {
            obligations.push(DefaultStrategyMatch::Term(a, b, next_depth));
            Ok(true)
        }
        (Term::NormalFormFunction(a_sig, a_idx), Term::NormalFormFunction(b_sig, b_idx)) => {
            if a_idx != b_idx {
                return Ok(false);
            }
            obligations.push(DefaultStrategyMatch::Term(a_sig, b_sig, next_depth));
            Ok(true)
        }
        (
            Term::ErrorResult {
                errors: a_err,
                result: a_res,
            },
            Term::ErrorResult {
                errors: b_err,
                result: b_res,
            },
        ) => {
            obligations.push(DefaultStrategyMatch::ErrorSet {
                pat_errors: a_err,
                pat_result: a_res,
                act_errors: b_err,
                act_result: b_res,
                depth: next_depth,
            });
            Ok(true)
        }
        (
            Term::Computation {
                effects: a_eff,
                result: a_res,
            },
            Term::Computation {
                effects: b_eff,
                result: b_res,
            },
        ) => {
            obligations.push(DefaultStrategyMatch::EffectRow {
                pat_effects: a_eff,
                pat_result: a_res,
                act_effects: b_eff,
                act_result: b_res,
                depth: next_depth,
            });
            Ok(true)
        }
        (
            Term::AssociatedType {
                origin: a_orig,
                arguments: a_args,
                subject: a_subj,
            },
            Term::AssociatedType {
                origin: b_orig,
                arguments: b_args,
                subject: b_subj,
            },
        ) => {
            if a_orig != b_orig {
                return Ok(false);
            }
            obligations.push(DefaultStrategyMatch::Term(a_subj, b_subj, next_depth));
            Ok(push_default_strategy_pairs(
                a_args,
                b_args,
                obligations,
                next_depth,
            ))
        }
        (
            Term::ContextualClosure {
                context: a_ctx,
                signature: a_sig,
            },
            Term::ContextualClosure {
                context: b_ctx,
                signature: b_sig,
            },
        ) => {
            obligations.push(DefaultStrategyMatch::Term(a_sig, b_sig, next_depth));
            obligations.push(DefaultStrategyMatch::Term(a_ctx, b_ctx, next_depth));
            Ok(true)
        }
        (
            Term::Closure {
                environment: a_env,
                signature: a_sig,
            },
            Term::Closure {
                environment: b_env,
                signature: b_sig,
            },
        ) => {
            obligations.push(DefaultStrategyMatch::Term(a_sig, b_sig, next_depth));
            Ok(push_default_strategy_pairs(
                a_env,
                b_env,
                obligations,
                next_depth,
            ))
        }
        (
            Term::Function {
                parameters: a_params,
                result: a_res,
            },
            Term::Function {
                parameters: b_params,
                result: b_res,
            },
        ) => {
            if a_params.len() != b_params.len() {
                return Ok(false);
            }
            obligations.push(DefaultStrategyMatch::Term(a_res, b_res, next_depth));
            for (ap, bp) in a_params.iter().zip(b_params).rev() {
                if ap.sort != bp.sort {
                    return Ok(false);
                }
                obligations.push(DefaultStrategyMatch::Term(&ap.ty, &bp.ty, next_depth));
            }
            Ok(true)
        }
        (
            Term::FunctionValue {
                declaration: a_decl,
                arguments: a_args,
            },
            Term::FunctionValue {
                declaration: b_decl,
                arguments: b_args,
            },
        ) => Ok(a_decl == b_decl
            && push_default_strategy_pairs(a_args, b_args, obligations, next_depth)),
        (
            Term::ClosureSnapshot {
                factory: a_fac,
                arguments: a_args,
            },
            Term::ClosureSnapshot {
                factory: b_fac,
                arguments: b_args,
            },
        ) => {
            Ok(a_fac == b_fac
                && push_default_strategy_pairs(a_args, b_args, obligations, next_depth))
        }
        (
            Term::ClosureValue {
                ty: a_ty,
                body: a_body,
                captures: a_captures,
            },
            Term::ClosureValue {
                ty: b_ty,
                body: b_body,
                captures: b_captures,
            },
        ) => {
            if a_body != b_body || a_captures.len() != b_captures.len() {
                return Ok(false);
            }
            obligations.push(DefaultStrategyMatch::Term(a_ty, b_ty, next_depth));
            Ok(push_default_strategy_pairs(
                a_captures,
                b_captures,
                obligations,
                next_depth,
            ))
        }
        (Term::MethodValue(a), Term::MethodValue(b)) => {
            if a.member != b.member || a.interface.declaration != b.interface.declaration {
                return Ok(false);
            }
            if !push_default_strategy_pairs(
                &a.method_arguments,
                &b.method_arguments,
                obligations,
                next_depth,
            ) {
                return Ok(false);
            }
            obligations.push(DefaultStrategyMatch::Term(
                &a.subject, &b.subject, next_depth,
            ));
            Ok(push_default_strategy_pairs(
                &a.interface.arguments,
                &b.interface.arguments,
                obligations,
                next_depth,
            ))
        }
        (
            Term::Primitive(_)
            | Term::ClosureContextType
            | Term::EffectRowType
            | Term::ErrorRowType
            | Term::ReachabilityType
            | Term::AnyType
            | Term::Hole { .. }
            | Term::Bound { .. }
            | Term::Rigid { .. }
            | Term::Runtime(_)
            | Term::Unit
            | Term::Bool(_)
            | Term::Char(_)
            | Term::BitVec(_)
            | Term::Float16(_)
            | Term::BFloat16(_)
            | Term::Float32(_)
            | Term::Float64(_)
            | Term::String(_)
            | Term::Symbol(_)
            | Term::Integer(_)
            | Term::Float(_)
            | Term::Value { .. },
            _,
        ) => Ok(pattern == actual),
        _ => Ok(false),
    }
}

#[cfg(test)]
mod default_strategy_matching_tests {
    use super::*;

    fn id(local: u32) -> DeclarationId {
        DeclarationId { package: 7, local }
    }

    fn nominal(local: u32) -> Term {
        Term::Nominal {
            declaration: id(local),
            arguments: vec![],
        }
    }

    fn rigid(local: u32) -> Term {
        Term::Rigid {
            declaration: id(local),
            sort: nir::Sort::Type,
        }
    }

    #[test]
    fn error_result_matching_treats_error_labels_as_unordered_sets() {
        let err_a = nominal(1);
        let err_b = nominal(2);
        let param_e = id(100);
        let bool_ty = Term::Primitive(P::Bool);
        let pattern = Term::ErrorResult {
            errors: vec![rigid(100), err_a.clone()],
            result: Box::new(bool_ty.clone()),
        };
        let actual_ab = Term::ErrorResult {
            errors: vec![err_a.clone(), err_b.clone()],
            result: Box::new(bool_ty.clone()),
        };
        let actual_ba = Term::ErrorResult {
            errors: vec![err_b.clone(), err_a.clone()],
            result: Box::new(bool_ty.clone()),
        };
        for actual in [&actual_ab, &actual_ba] {
            let mut bindings = BTreeMap::new();
            let mut fuel = 10_000;
            assert!(
                match_default_strategy_pairs(
                    std::slice::from_ref(&pattern),
                    std::slice::from_ref(actual),
                    &[param_e],
                    &mut bindings,
                    &mut fuel,
                )
                .unwrap()
            );
            assert_eq!(bindings.get(&param_e), Some(&err_b));
        }

        // Unmatched concrete error label must still fail.
        let err_c = nominal(3);
        let actual_bc = Term::ErrorResult {
            errors: vec![err_b, err_c],
            result: Box::new(bool_ty),
        };
        let mut bindings = BTreeMap::new();
        let mut fuel = 10_000;
        assert!(
            !match_default_strategy_pairs(
                std::slice::from_ref(&pattern),
                std::slice::from_ref(&actual_bc),
                &[param_e],
                &mut bindings,
                &mut fuel,
            )
            .unwrap()
        );
    }

    #[test]
    fn computation_effects_substitute_bound_params_and_commute_distinct_operations() {
        let eff_a = id(10);
        let eff_b = id(11);
        let param_t = id(100);
        let param_u = id(101);
        let bool_ty = Term::Primitive(P::Bool);
        let u32_ty = Term::Primitive(P::U32);
        let pattern = Term::Computation {
            effects: vec![
                nir::effects::Operation {
                    declaration: eff_a,
                    arguments: vec![rigid(100)],
                },
                nir::effects::Operation {
                    declaration: eff_b,
                    arguments: vec![rigid(101)],
                },
            ],
            result: Box::new(bool_ty.clone()),
        };
        let actual = Term::Computation {
            effects: vec![
                nir::effects::Operation {
                    declaration: eff_b,
                    arguments: vec![u32_ty.clone()],
                },
                nir::effects::Operation {
                    declaration: eff_a,
                    arguments: vec![bool_ty.clone()],
                },
            ],
            result: Box::new(bool_ty.clone()),
        };
        let mut bindings = BTreeMap::new();
        let mut fuel = 10_000;
        assert!(
            match_default_strategy_pairs(
                std::slice::from_ref(&pattern),
                std::slice::from_ref(&actual),
                &[param_t, param_u],
                &mut bindings,
                &mut fuel,
            )
            .unwrap()
        );
        assert_eq!(bindings.get(&param_t), Some(&bool_ty));
        assert_eq!(bindings.get(&param_u), Some(&u32_ty));
    }

    #[test]
    fn deep_nesting_hits_explicit_depth_guard_before_stack_overflow() {
        let mut deep = Term::Primitive(P::Bool);
        for _ in 0..140 {
            deep = Term::Optional(Box::new(deep));
        }
        let mut bindings = BTreeMap::new();
        let mut fuel = 100_000;
        let result = match_default_strategy_pairs(
            std::slice::from_ref(&deep),
            std::slice::from_ref(&deep),
            &[],
            &mut bindings,
            &mut fuel,
        );
        assert_eq!(result, Err(crate::implementation::Error::BudgetExhausted));
    }
}

#[derive(Clone)]
struct CaptureFrame {
    const_regions: ClosureConstRegions,
    site: n::LocalId,
    addresses: BTreeMap<nir::RuntimeId, n::LocalId>,
    operational_runtime_envs: BTreeMap<nir::RuntimeId, (n::LocalId, Option<n::LocalId>, n::Expr)>,
    operational_rigid_envs: BTreeMap<DeclarationId, (n::LocalId, Term)>,
    comptime: bool,
    outer: BTreeSet<n::LocalId>,
    values: Vec<n::Capture>,
}

#[derive(Clone, Debug)]
struct FormationInputs {
    terms: Vec<Term>,
    // Executable type constructors retain deferred contracts for invocation.
    deferred: BTreeSet<DeclarationId>,
    environment: DeclarationBindings<Term>,
    // Ordinary call arguments whose dependent requirements/capabilities are
    // deferred alongside signature formation until Phase 19.
    ordinary_inputs: Vec<Option<Term>>,
    // Whether the deferred ordinary inputs observed capabilities / requirements
    // that were already registered at the call site.
    ordinary_check_caps: bool,
    ordinary_check_reqs: bool,
    // When true, this deferred entry came from an ordinary call site that only
    // checks ordinary capabilities/type requirements (not nominal/type-arg
    // formation).
    ordinary_only: bool,
}

impl FormationInputs {
    fn ready(terms: &[Term]) -> Self {
        Self {
            terms: terms.to_vec(),
            deferred: BTreeSet::new(),
            environment: DeclarationBindings::default(),
            ordinary_inputs: Vec::new(),
            ordinary_check_caps: false,
            ordinary_check_reqs: false,
            ordinary_only: false,
        }
    }
}

struct OldScope {
    owner: OwnerId,
    active: bool,
    bindings: BTreeMap<n::LocalId, n::LocalId>,
}

#[derive(Clone)]
enum GeneratorCell {
    Owned(comptime_interpretor::Storage),
    Reference(comptime_interpretor::ValueReference),
}

impl GeneratorCell {
    fn owned(value: comptime_interpretor::Value) -> Self {
        Self::Owned(comptime_interpretor::Storage::new(value))
    }

    fn live(value: comptime_interpretor::Value) -> Self {
        match value {
            comptime_interpretor::Value::ComptimeReference(reference) => Self::Reference(reference),
            value => Self::owned(value),
        }
    }

    fn value(&self) -> comptime_interpretor::Value {
        match self {
            Self::Owned(cell) => comptime_interpretor::Value::Storage(cell.clone()),
            Self::Reference(reference) => {
                comptime_interpretor::Value::ComptimeReference(reference.clone())
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallUse {
    Invocation,
    DefinitionBehavior,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum GlobalRuntimeOrigin {
    DefaultParam {
        owner: OwnerId,
        param: DeclarationId,
        prefix_args: Vec<Term>,
    },
    ConstAddress {
        declaration: DeclarationId,
        ty: Term,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum LocalRuntimeOrigin {
    AddressOf {
        base: n::LocalId,
        closure: Option<n::LocalId>,
    },
    LocalValue {
        binding: n::LocalId,
        epoch: u64,
    },
    Ephemeral {
        occurrence: u32,
        site: n::LocalId,
    },
}

#[derive(Clone, Debug)]
struct LocalRuntimeDelivery {
    address_owner: Option<n::LocalId>,
    producer_site: Option<n::LocalId>,
    expr: n::Expr,
    checked_epoch: Option<(n::LocalId, u64)>,
}

#[derive(Clone)]
struct PendingConstAddress {
    id: nir::RuntimeId,
    declaration: DeclarationId,
    ref_span: Span,
    inner_hir_id: hir::HirId,
    inner_span: Span,
    const_expr: n::Expr,
}

/// Copy-on-write `Arc` wrapper so large read-only declaration tables share
/// memory across parallel worker `Checker`s with O(1) fork cost and zero
/// overhead during single-threaded declaration phases (refcount == 1).
#[derive(Debug)]
pub(super) struct CowArc<T>(std::sync::Arc<T>);

impl<T: Default> Default for CowArc<T> {
    fn default() -> Self {
        Self(std::sync::Arc::new(T::default()))
    }
}

impl<T> Clone for CowArc<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self(std::sync::Arc::clone(&self.0))
    }
}

impl<T> CowArc<T> {
    #[inline]
    pub(super) fn new(value: T) -> Self {
        Self(std::sync::Arc::new(value))
    }

    #[inline]
    pub(super) fn ptr_eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T> std::ops::Deref for CowArc<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> std::ops::DerefMut for CowArc<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        std::sync::Arc::make_mut(&mut self.0)
    }
}

impl<'a, T> IntoIterator for &'a CowArc<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        (&*self.0).into_iter()
    }
}

impl<T, Idx> std::ops::Index<Idx> for CowArc<T>
where
    T: std::ops::Index<Idx>,
{
    type Output = T::Output;

    #[inline]
    fn index(&self, index: Idx) -> &Self::Output {
        &self.0[index]
    }
}

impl<T, Idx> std::ops::IndexMut<Idx> for CowArc<T>
where
    T: Clone + std::ops::IndexMut<Idx>,
{
    #[inline]
    fn index_mut(&mut self, index: Idx) -> &mut Self::Output {
        &mut std::sync::Arc::make_mut(&mut self.0)[index]
    }
}

/// Owner -> type-parameter list paired with an O(log N) reverse membership
/// multiset so `contains_declaration` never linearly scans all owners.
#[derive(Clone, Default)]
pub(super) struct TypeParametersMap {
    by_owner: CowArc<BTreeMap<OwnerId, Vec<DeclarationId>>>,
    counts: CowArc<BTreeMap<DeclarationId, usize>>,
}

impl TypeParametersMap {
    pub(super) fn from_map(by_owner: BTreeMap<OwnerId, Vec<DeclarationId>>) -> Self {
        let mut counts = BTreeMap::new();
        for params in by_owner.values() {
            for &id in params {
                *counts.entry(id).or_insert(0) += 1;
            }
        }
        Self {
            by_owner: CowArc::new(by_owner),
            counts: CowArc::new(counts),
        }
    }

    pub(super) fn ptr_eq(&self, other: &Self) -> bool {
        self.by_owner.ptr_eq(&other.by_owner)
    }

    pub(super) fn insert(
        &mut self,
        owner: OwnerId,
        parameters: Vec<DeclarationId>,
    ) -> Option<Vec<DeclarationId>> {
        for &id in &parameters {
            *self.counts.entry(id).or_insert(0) += 1;
        }
        let previous = self.by_owner.insert(owner, parameters);
        if let Some(prev) = &previous {
            for &id in prev {
                Self::decrement_count(&mut self.counts, id);
            }
        }
        previous
    }

    pub(super) fn remove(&mut self, owner: &OwnerId) -> Option<Vec<DeclarationId>> {
        let previous = self.by_owner.remove(owner);
        if let Some(prev) = &previous {
            for &id in prev {
                Self::decrement_count(&mut self.counts, id);
            }
        }
        previous
    }

    pub(super) fn push(&mut self, owner: OwnerId, id: DeclarationId) {
        self.by_owner.entry(owner).or_default().push(id);
        *self.counts.entry(id).or_insert(0) += 1;
    }

    pub(super) fn push_unique(&mut self, owner: OwnerId, id: DeclarationId) {
        let entry = self.by_owner.entry(owner).or_default();
        if !entry.contains(&id) {
            entry.push(id);
            *self.counts.entry(id).or_insert(0) += 1;
        }
    }

    pub(super) fn ensure_owner(&mut self, owner: OwnerId) {
        self.by_owner.entry(owner).or_default();
    }

    #[inline]
    pub(super) fn contains_declaration(&self, id: &DeclarationId) -> bool {
        self.counts.contains_key(id)
    }

    #[inline]
    fn decrement_count(counts: &mut BTreeMap<DeclarationId, usize>, id: DeclarationId) {
        if let Some(count) = counts.get_mut(&id) {
            if *count <= 1 {
                counts.remove(&id);
            } else {
                *count -= 1;
            }
        }
    }
}

impl std::ops::Deref for TypeParametersMap {
    type Target = BTreeMap<OwnerId, Vec<DeclarationId>>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.by_owner
    }
}

struct Checker<'a, 'h> {
    // Declaration authority only. Lexical premises never enter this shared root.
    declared_theory: crate::ptc::Context,
    source_declarations: source_declarations::SourceDeclarations<'a, 'h>,
    definition_identities: crate::definitions::DefinitionIdentities,
    delivered_types: BTreeMap<n::LocalId, (std::sync::Arc<Term>, Span)>,
    target: Option<nir::target::TargetData>,
    protocols: Protocols,
    /// Only this expression's result is being used as a callee. Argument and
    /// callback expressions keep their own phase and conversion boundaries.
    comptime_callee_result: Option<hir::HirId>,
    operand_scope: Option<scoped_operands::Scope>,
    /// Partial result information belongs only to this exact call expression.
    structural_result_context: Option<(hir::HirId, crate::calls::InputContext)>,
    package_identities: BTreeMap<u32, u64>,
    package: &'a hir::Package<'h>,
    effect_parents: CowArc<BTreeMap<OwnerId, OwnerId>>,
    signatures: CowArc<BTreeMap<OwnerId, Term>>,
    open_functions: CowArc<BTreeMap<OwnerId, open_functions::Definition>>,
    open_trait_forwarders: BTreeSet<OwnerId>,
    active_open_definitions: BTreeSet<OwnerId>,
    observing_call_results: BTreeSet<OwnerId>,
    closed_const_regions: BTreeMap<OwnerId, open_functions::CheckedRegions>,
    open_instantiation_depth: usize,
    open_instance: Option<std::sync::Arc<generated_functions::InstanceKey>>,
    open_instance_capabilities: Option<Vec<n::TraitRequirement>>,
    generated_functions: generated_functions::GeneratedFunctions,
    comptime_fn_local_owners: CowArc<BTreeSet<OwnerId>>,
    local_type_bindings: BTreeMap<OwnerId, n::LocalId>,
    local_def_template_bindings: BTreeMap<n::LocalId, OwnerId>,
    local_def_clause_captures: BTreeMap<n::LocalId, DeclarationId>,
    local_def_clause_capture_locals: BTreeMap<DeclarationId, n::LocalId>,
    local_def_capture_types: BTreeMap<n::LocalId, Term>,
    local_def_instantiations: Vec<local_defs::LocalDefInstantiation>,
    published_local_implementations: Vec<n::Implementation>,
    published_local_method_templates: BTreeMap<DeclarationId, OwnerId>,
    ordinary_behavior_functions: Vec<n::Function>,
    checking_open_behavior: bool,
    in_unreachable_open_code: bool,
    checking_default_behavior: bool,
    default_behavior_functions: BTreeSet<OwnerId>,
    describing_open_spread: bool,
    describing_open_call: bool,
    ordinary_behavior_inputs: LocalBindings<Term>,
    open_loop_transfers: BTreeMap<n::LocalId, open_functions::LoopTransfers>,
    pending_default_stability: Vec<purity::StableObservation>,
    pending_predicate_stability: Vec<purity::StableObservation>,
    active_signatures: BTreeSet<OwnerId>,
    refinements: nir::refinements::Refinements,
    definition_refinements: refinements::DefinitionRefinements,
    refinement_subjects: Vec<Term>,
    pending_refinements: Vec<refinements::Pending>,
    executable_refinement_owner: Option<OwnerId>,
    interface_signatures: CowArc<BTreeMap<OwnerId, Term>>,
    self_types: CowArc<BTreeMap<OwnerId, Term>>,
    self_containers: CowArc<BTreeMap<OwnerId, OwnerId>>,
    trait_memberships: CowArc<std::collections::HashMap<OwnerId, Vec<OwnerId>>>,
    interfaces_ready: bool,
    member_phases: CowArc<BTreeMap<OwnerId, n::TraitPhase>>,
    packed_structs: BTreeMap<OwnerId, n::PackedMode>,
    packed_struct_sources: BTreeMap<OwnerId, n::SourceRange>,
    bit_packed_validation_ready: bool,
    validated_bit_packed_instances: std::collections::HashSet<(DeclarationId, Vec<Term>)>,
    warned_bit_packed_instances: checking_attempts::UndoHashSet<(DeclarationId, Vec<Term>)>,
    warned_unreachable_match_arms:
        checking_attempts::UndoBTreeSet<(Option<DeclarationId>, n::SourceRange)>,
    warnings: Vec<Warning>,
    volatile_storage: n::VolatileStorage,
    layout_alignments: n::LayoutAlignments,
    match_plans: checking_attempts::UndoMatchPlans,
    active_body_declaration: Option<DeclarationId>,
    active_implicit_call_site: Option<comptime_interpretor::ImplicitCallSite>,
    list_pattern_infos: checking_attempts::UndoBTreeMap<n::LocalId, crate::automata::ListPatternInfo>,
    range_pattern_infos:
        checking_attempts::UndoBTreeMap<n::LocalId, crate::automata::RangePatternInfo>,
    bitvec_pattern_infos:
        checking_attempts::UndoBTreeMap<n::LocalId, crate::automata::BitVecPatternInfo>,
    case_pattern_infos: checking_attempts::UndoBTreeMap<n::LocalId, crate::automata::CasePatternInfo>,
    pattern_stable_cases: BTreeSet<OwnerId>,
    intrinsic_enums: BTreeSet<OwnerId>,
    direct_passing_effects: BTreeMap<OwnerId, bool>,
    inherited_pure_methods: BTreeSet<OwnerId>,
    quote_fn_template_flags: BTreeMap<OwnerId, attributes::QuoteFnTemplateFlags>,
    checked_quote_fn_arms: BTreeMap<OwnerId, CheckedQuoteFnArm>,
    quote_fn_arms_by_template: BTreeMap<OwnerId, Vec<OwnerId>>,
    checked_pattern_functions: BTreeMap<OwnerId, n::Function>,
    active_pattern_functions: BTreeSet<OwnerId>,
    pattern_fn_arm_targets: BTreeMap<OwnerId, OwnerId>,
    internal_return_empty_replacements: BTreeMap<(u32, u32), DeclarationId>,
    definition_attributes: n::DefinitionAttributes,
    member_attributes: CowArc<n::MemberAttributes>,
    attribute_demands: attributes::Demands,
    allow_packed_pointer_projection: bool,
    unsafe_depth: usize,
    active_early_inherent: BTreeSet<String>,
    checking_method_contract: bool,
    pending_contract_projections: Vec<interfaces::PendingProjection>,
    checked_traits: std::sync::Arc<interfaces::CheckedTraits>,
    checked_implementations: TrackedImplementations,
    base_required_traits: std::sync::RwLock<
        Option<(
            std::sync::Weak<interfaces::CheckedTraits>,
            nir::SharedVec<n::Trait>,
        )>,
    >,
    cached_normal_forms: std::sync::RwLock<Option<nir::SharedVec<nir::normal_forms::Head>>>,
    observed_associated_types: n::ObservedAssociatedTypes,
    implementation_positions: CowArc<BTreeMap<DeclarationId, usize>>,
    associated_initializers: CowArc<BTreeMap<(DeclarationId, DeclarationId), interfaces::AssociatedRecipe>>,
    implementation_relationships: CowArc<BTreeMap<DeclarationId, DeclarationId>>,
    complementary_associated: Vec<((DeclarationId, DeclarationId), interfaces::AssociatedRecipe)>,
    active_associated_values: BTreeSet<(DeclarationId, DeclarationId)>,
    selected_associated_initializer: Option<(DeclarationId, DeclarationId)>,
    active_associated_signatures: BTreeSet<OwnerId>,
    declaration_projection_depth: usize,
    associated_definition_equations: CowArc<BTreeMap<DeclarationId, Vec<(Term, Term)>>>,
    associated_signature_values: CowArc<BTreeMap<OwnerId, n::Expr>>,
    implementation_index: crate::implementation::Index,
    named_implementations: CowArc<BTreeMap<DeclarationId, NamedImplInfo>>,
    mounted_named_impls: BTreeMap<DeclarationId, String>,
    tracked_build_keys: BTreeSet<String>,
    trait_parameter_types: CowArc<BTreeMap<OwnerId, Vec<Term>>>,
    parameter_domain_owners: CowArc<std::collections::HashMap<DeclarationId, OwnerId>>,
    nominal_input_prefixes: BTreeMap<DeclarationId, Term>,
    inherent_index: crate::implementation::InherentIndex,
    type_parameters: TypeParametersMap,
    normal_parameters: CowArc<BTreeMap<OwnerId, Vec<(DeclarationId, n::LocalId, Term)>>>,
    // Active signature prefixes are not completed head metadata and must never
    // be copied into required-invocation packages.
    normal_input_prefixes: BTreeMap<OwnerId, Vec<(DeclarationId, n::LocalId, Term)>>,
    lexical_input_domains: CowArc<BTreeMap<DeclarationId, Term>>,
    lexical_input_plans: CowArc<BTreeMap<OwnerId, lexical_inputs::LexicalInputPlan>>,
    lexical_source_protocols: lexical_inputs::SourceProtocolIndex<'a, 'h>,
    lexical_dependency_steps: usize,
    callable_type_inputs: BTreeMap<n::LocalId, Option<function_types::StagedParameter>>,
    // Description-only provenance; never authorizes executable code capture.
    open_staged_locals: BTreeSet<n::LocalId>,
    // Pending member results, not Type identities or permission evidence.
    open_member_locals: BTreeSet<n::LocalId>,
    // Arity and return domain of open local callables with deferred parameter types.
    open_pending_callables: BTreeMap<n::LocalId, (usize, Option<Term>)>,
    // Active initializer observation. A checked domain can precede value formation.
    pending_initializer: Option<(OwnerId, bool)>,
    signature_domains: CowArc<BTreeMap<OwnerId, Vec<(Sort, Option<Term>)>>>,
    default_input_scope: Option<lexical_domains::RetainedDomains>,
    default_input_owner: Option<OwnerId>,
    requirements: CowArc<BTreeMap<OwnerId, Vec<n::TypePredicate>>>,
    result_guarantees: CowArc<BTreeMap<OwnerId, (DeclarationId, Vec<n::TypePredicate>)>>,
    program_requirements: CowArc<BTreeMap<OwnerId, Vec<&'h Expr<'h>>>>,
    program_postconditions: CowArc<BTreeMap<OwnerId, Vec<&'h Expr<'h>>>>,
    program_decreases: CowArc<BTreeMap<OwnerId, Vec<&'h Expr<'h>>>>,
    program_outcomes: CowArc<BTreeMap<OwnerId, (hir::OutcomeExpr<'h>, Span)>>,
    contract_boundaries: BTreeMap<DeclarationId, n::ContractBoundary>,
    safety_contracts: n::SafetyContracts,
    in_program_predicate: usize,
    in_spec_context: usize,
    spec_functions: BTreeMap<OwnerId, n::Function>,
    active_spec_functions: BTreeSet<OwnerId>,
    checked_runtime_functions: CowArc<BTreeMap<OwnerId, std::sync::Arc<n::Function>>>,
    active_source_bodies: BTreeSet<OwnerId>,
    old_scope: Option<OldScope>,
    tactic_frame: Option<(n::SourceRange, Vec<hir::HirId>, bool)>,
    capabilities: CowArc<BTreeMap<OwnerId, Vec<n::TraitRequirement>>>,
    pending_type_uses: Option<Vec<(Option<OwnerId>, bool, OwnerId, FormationInputs, Span)>>,
    signature_type_uses: Vec<(Option<OwnerId>, bool, OwnerId, FormationInputs, Span)>,
    checking_contract: bool,
    // Final literal defaulting also settles an otherwise unconstrained Symbol;
    // speculative attempts must leave room for a later enum target.
    numeric_defaults: bool,
    signature_owner: Option<OwnerId>,
    open_definition_needs_instance: bool,
    context: crate::ptc::Context,
    defaults: CowArc<BTreeMap<OwnerId, Vec<Option<n::Expr>>>>,
    locals: LocalBindings<Term>,
    code_values: LocalBindings<cmtt::ExpressionCode>,
    any_result_code_locals: BTreeSet<n::LocalId>,
    template_code_values: CowArc<BTreeMap<(u32, u32), std::sync::Arc<cmtt::ExpressionCode>>>,
    pattern_codes: LocalBindings<cmtt::patterns::PatternCode>,
    pattern_quote_pending: Option<bool>,
    pattern_generators: CowArc<BTreeMap<OwnerId, cmtt::patterns::PatternGenerator>>,
    code_generators: CowArc<BTreeMap<OwnerId, cmtt::Generator>>,
    checking_constructor_operands: Option<(OwnerId, SourceBindings<()>)>,
    data_consumers: CowArc<BTreeMap<OwnerId, cmtt::Generator<Term>>>,
    data_consumer_depth: usize,
    // Invocation-local environments; recursive calls restore the previous entry.
    // The shared generator declaration cache always remains unspecialized.
    code_method_captures: BTreeMap<OwnerId, Vec<(DeclarationId, Term)>>,
    code_method_targets: BTreeMap<OwnerId, OwnerId>,
    code_packet_nominals: BTreeSet<DeclarationId>,
    computed_scalar_packets: BTreeSet<DeclarationId>,
    generator_data: BTreeMap<n::LocalId, Option<n::Expr>>,
    generator_cells: BTreeMap<n::LocalId, (n::Expr, GeneratorCell)>,
    checking_code_generator: bool,
    // Active source-body queries. Nested generator checking can request the
    // same declaration before its first structural observation is ready.
    observing_factory_bodies: BTreeSet<OwnerId>,
    generator_schema_step: Option<constants::SchemaStep>,
    generator_layouts: Option<BTreeMap<DeclarationId, n::Struct>>,
    // Propagates a potential write through nested symbolic data frames while
    // their original snapshots are temporarily outside the active local map.
    generator_schema_invalidated: bool,
    abstract_code_dependencies: BTreeMap<n::LocalId, BTreeSet<n::LocalId>>,
    in_code_body: bool,
    inline_selection: Option<(hir::HirId, usize)>,
    inline_match_input: Option<(hir::HirId, n::Expr, Term)>,
    in_unselected_inline: bool,
    unselected_prior_negations: Vec<crate::ptc::Formula>,
    in_unresolved_inline_branch: bool,
    dependent_result_instantiation: bool,
    dependent_signature_instantiation: bool,
    quote_holes: BTreeSet<n::LocalId>,
    code_construction_depth: usize,
    expansion_sources: Vec<n::ExpansionSource>,
    aliases: BTreeSet<OwnerId>,
    completed_aliases:
        std::collections::HashMap<aliases::Application, std::sync::Arc<CompletedType>>,
    checked_alias_definitions: BTreeSet<OwnerId>,
    abstract_alias_types: BTreeSet<DeclarationId>,
    alias_scopes: CowArc<BTreeMap<OwnerId, Option<OwnerId>>>,
    alias_substitution: DeclarationBindings<Term>,
    alias_value_bindings: DeclarationBindings<n::LocalId>,
    // Local reads retain their values; annotations in a default template can
    // refer to these same inputs by the receiving plan's declaration identity.
    default_template_inputs: DeclarationBindings<n::LocalId>,
    normal_default_bindings: DeclarationBindings<(n::LocalId, Term)>,
    definition_inputs: BTreeMap<DeclarationId, n::Expr>,
    prepared_template_applications: BTreeSet<OwnerId>,
    forbidden_default_inputs: BTreeSet<DeclarationId>,
    next_temporary_binding: u32,
    alias_expression_budget: usize,
    constants: CowArc<BTreeMap<OwnerId, n::Expr>>,
    active_constants: BTreeSet<OwnerId>,
    active_nominals: BTreeSet<OwnerId>,
    active_required: BTreeSet<(n::LocalId, required::RootKind)>,
    required_entry_call: Option<(hir::HirId, Span)>,
    active_contracts: BTreeSet<OwnerId>,
    active_function_defaults: BTreeSet<(OwnerId, usize)>,
    active_type_defaults: BTreeSet<(OwnerId, usize)>,
    default_uses:
        BTreeMap<(OwnerId, usize), Vec<(Option<OwnerId>, bool, OwnerId, FormationInputs, Span)>>,
    contract_uses: BTreeMap<OwnerId, Vec<(Option<OwnerId>, bool, OwnerId, FormationInputs, Span)>>,
    required_steps: u64,
    member_sources: CowArc<required::MemberSources>,
    input_facts: input_facts::State,
    in_required_comptime: bool,
    in_staged_input: bool,
    preparing_inputs: Option<arguments::InputPreparation>,
    pending_spread_inputs: BTreeMap<n::LocalId, spreads::PendingPacket>,
    observing_type: bool,
    control: control::Context,
    optional_branch_probe_budget: usize,
    probing_optional_branch: bool,
    optional_target_probe: Option<hir::HirId>,
    effect_environment: Option<Vec<nir::effects::Operation>>,
    effect_resume_result: Option<Term>,
    preserve_effect_value: bool,
    captures: Vec<CaptureFrame>,
    structs: TrackedMap<DeclarationId, n::Struct>,
    statics: TrackedMap<OwnerId, n::Static>,
    active_statics: BTreeSet<OwnerId>,
    newtypes: TrackedMap<DeclarationId, nir::newtypes::Newtype>,
    alias_contracts: TrackedMap<DeclarationId, nir::type_aliases::Contract>,
    enums: TrackedMap<DeclarationId, n::Enum>,
    enum_sources: CowArc<BTreeMap<DeclarationId, Vec<&'h hir::item::Variant<'h>>>>,
    field_defaults: SourceBindings<n::Expr>,
    active_defaults: BTreeSet<(OwnerId, Option<usize>, usize)>,
    immutable: BTreeSet<n::LocalId>,
    next_runtime_id: u32,
    runtime_domains: BTreeMap<nir::RuntimeId, Term>,
    global_runtime_origin_ids: std::collections::HashMap<GlobalRuntimeOrigin, nir::RuntimeId>,
    global_runtime_deliveries: BTreeMap<nir::RuntimeId, n::Expr>,
    pending_const_addresses: Vec<PendingConstAddress>,
    pending_const_address_ids: std::collections::HashMap<(DeclarationId, Term), nir::RuntimeId>,
    pending_const_address_expectations: Vec<(nir::RuntimeId, Term, Span)>,
    local_runtime_origins: runtime_origins::LocalOrigins,
    local_runtime_deliveries: BTreeMap<nir::RuntimeId, LocalRuntimeDelivery>,
    local_write_versions: BTreeMap<n::LocalId, u64>,
    active_env_parameters: BTreeMap<DeclarationId, (n::LocalId, Term)>,
    package_metadata: CowArc<BTreeMap<u64, n::PackageMetadata>>,
    declaration_paths: std::sync::Arc<
        std::sync::OnceLock<std::sync::Arc<BTreeMap<DeclarationId, n::CanonicalDeclarationPath>>>,
    >,
    short_name_counts: std::sync::Arc<std::sync::OnceLock<BTreeMap<String, usize>>>,
    clause_param_names: std::sync::Arc<std::sync::OnceLock<BTreeMap<DeclarationId, (String, Span)>>>,
    local_type_views: LocalBindings<Vec<Term>>,
    alias_type_views: CowArc<BTreeMap<OwnerId, Vec<Term>>>,
    reflection_spans: n::ReflectionSpans,
    verified_upstream_packages: CowArc<BTreeSet<u64>>,
    cached_upstream_bodies: Option<std::sync::Arc<incremental::CachedUpstreamBodies>>,
    incremental_jobs: Option<usize>,
    flow_verified_required_functions: BTreeSet<DeclarationId>,
    checked_required_functions:
        CowArc<std::collections::HashMap<(OwnerId, bool, bool), required::CachedRequiredFunction>>,
    pre_world_pure_memo: required::PreWorldPureMemo,
    open_instance_stash:
        std::collections::HashMap<std::sync::Arc<generated_functions::InstanceKey>, StashedOpenBundle>,
    open_instance_stash_epoch: required::RequiredWorldEpoch,
    shared_open_cache: Option<std::sync::Arc<std::sync::RwLock<parallel::SharedOpenCache>>>,
    early_inherent_index: std::sync::Arc<std::sync::OnceLock<EarlyInherentIndex>>,
}

#[derive(Clone)]
pub(super) struct StashedOpenBundle {
    pub(super) root_id: DeclarationId,
    pub(super) base_bodies_len: usize,
    pub(super) base_last_decl: Option<DeclarationId>,
    pub(super) reservations: Vec<(
        std::sync::Arc<generated_functions::InstanceKey>,
        nir::function_parameters::Declaration,
    )>,
    pub(super) bodies: Vec<n::Function>,
    pub(super) safety_levels: Vec<(DeclarationId, n::SafetyLevel)>,
    pub(super) safety_decreases: Vec<(DeclarationId, Vec<n::Expr>)>,
    pub(super) contract_boundaries: Vec<(DeclarationId, n::ContractBoundary)>,
    pub(super) match_plans: Vec<(n::MatchPlanKey, n::MatchPlan)>,
    pub(super) steps_spent: u64,
}

pub(super) struct EarlyInherentIndex {
    pub(super) inherent_const_impls: std::collections::HashMap<String, Vec<OwnerId>>,
    pub(super) inherent_method_containers: std::collections::HashMap<String, Vec<OwnerId>>,
    pub(super) unnamed_trait_impls: Vec<OwnerId>,
}

static NEXT_TRACKED_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[inline]
fn next_tracked_version() -> u64 {
    NEXT_TRACKED_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Map wrapper that caches a `SharedVec<V>` snapshot of its values in sorted
/// key order and automatically invalidates the snapshot on any `DerefMut` access.
pub(super) struct TrackedMap<K, V> {
    map: std::sync::Arc<BTreeMap<K, V>>,
    values_snapshot: std::sync::OnceLock<nir::SharedVec<V>>,
    version: u64,
}

impl<K, V> Default for TrackedMap<K, V> {
    fn default() -> Self {
        Self {
            map: std::sync::Arc::new(BTreeMap::new()),
            values_snapshot: std::sync::OnceLock::new(),
            version: next_tracked_version(),
        }
    }
}

impl<K, V> TrackedMap<K, V> {
    #[inline]
    pub(super) fn version(&self) -> u64 {
        self.version
    }

    #[inline]
    pub(super) fn map_ptr_eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.map, &other.map)
    }

    pub(super) fn fork_shared(&self) -> Self {
        let values_snapshot = std::sync::OnceLock::new();
        if let Some(existing) = self.values_snapshot.get() {
            let _ = values_snapshot.set(existing.clone());
        }
        Self {
            map: std::sync::Arc::clone(&self.map),
            values_snapshot,
            version: self.version,
        }
    }
}

impl<K, V> std::ops::Deref for TrackedMap<K, V> {
    type Target = BTreeMap<K, V>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl<K: Clone, V: Clone> std::ops::DerefMut for TrackedMap<K, V> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.values_snapshot.take();
        self.version = next_tracked_version();
        std::sync::Arc::make_mut(&mut self.map)
    }
}

impl<K, V: Clone> TrackedMap<K, V> {
    pub(super) fn values_snapshot(&self) -> nir::SharedVec<V> {
        self.values_snapshot
            .get_or_init(|| nir::SharedVec::from_vec(self.map.values().cloned().collect()))
            .clone()
    }
}

/// Cached filtered required-world snapshot keyed by retained trait methods,
/// retained associated initializers, and retained default-method definitions.
/// Sharing the resulting `SharedVec` handles keeps downstream `Weak` caches
/// (`nir::phases::declarations`, `comptime_interpretor`, `implementation::Index`)
/// warm across repeated comptime evaluations.
pub(super) struct FilteredRequiredEntry {
    pub(super) traits_weak: std::sync::Weak<interfaces::CheckedTraits>,
    pub(super) retained_methods: Vec<DeclarationId>,
    pub(super) retained_assoc_inits: Vec<(DeclarationId, DeclarationId)>,
    pub(super) retained_default_defs: Vec<DeclarationId>,
    pub(super) traits: nir::SharedVec<n::Trait>,
    pub(super) implementations: nir::SharedVec<n::Implementation>,
    pub(super) targets: Vec<DeclarationId>,
    pub(super) total_inits: usize,
}

/// Implementation list wrapper that caches the method- and initializer-stripped
/// `SharedVec<n::Implementation>` snapshot for required-world captures and
/// automatically invalidates it on any `DerefMut` access.
pub(super) struct TrackedImplementations {
    items: std::sync::Arc<Vec<n::Implementation>>,
    base_required: std::sync::OnceLock<(nir::SharedVec<n::Implementation>, usize)>,
    pub(super) filtered_required: std::sync::RwLock<Vec<FilteredRequiredEntry>>,
    version: u64,
}

impl Default for TrackedImplementations {
    fn default() -> Self {
        Self {
            items: std::sync::Arc::new(Vec::new()),
            base_required: std::sync::OnceLock::new(),
            filtered_required: std::sync::RwLock::new(Vec::new()),
            version: next_tracked_version(),
        }
    }
}

impl TrackedImplementations {
    #[inline]
    pub(super) fn version(&self) -> u64 {
        self.version
    }

    #[inline]
    pub(super) fn items_ptr_eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.items, &other.items)
    }

    pub(super) fn fork_shared(&self) -> Self {
        let base_required = std::sync::OnceLock::new();
        if let Some(existing) = self.base_required.get() {
            let _ = base_required.set(existing.clone());
        }
        Self {
            items: std::sync::Arc::clone(&self.items),
            base_required,
            filtered_required: std::sync::RwLock::new(Vec::new()),
            version: self.version,
        }
    }
}

impl std::ops::Deref for TrackedImplementations {
    type Target = Vec<n::Implementation>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.items
    }
}

impl std::ops::DerefMut for TrackedImplementations {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.base_required.take();
        self.filtered_required.get_mut().unwrap().clear();
        self.version = next_tracked_version();
        std::sync::Arc::make_mut(&mut self.items)
    }
}

impl<'a> IntoIterator for &'a TrackedImplementations {
    type Item = &'a n::Implementation;

    type IntoIter = std::slice::Iter<'a, n::Implementation>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

impl<'a> IntoIterator for &'a mut TrackedImplementations {
    type Item = &'a mut n::Implementation;

    type IntoIter = std::slice::IterMut<'a, n::Implementation>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.base_required.take();
        self.filtered_required.get_mut().unwrap().clear();
        self.version = next_tracked_version();
        std::sync::Arc::make_mut(&mut self.items).iter_mut()
    }
}

impl TrackedImplementations {
    pub(super) fn base_required_snapshot(&self) -> (nir::SharedVec<n::Implementation>, usize) {
        self.base_required
            .get_or_init(|| {
                let mut init_count = 0usize;
                let stripped = self
                    .items
                    .iter()
                    .map(|row| {
                        init_count = init_count.saturating_add(row.associated_initializers.len());
                        n::Implementation {
                            declaration: row.declaration,
                            interface: row.interface,
                            phases: row.phases,
                            interface_arguments: row.interface_arguments.clone(),
                            type_parameters: row.type_parameters.clone(),
                            parameter_types: row.parameter_types.clone(),
                            requirements: row.requirements.clone(),
                            capabilities: row.capabilities.clone(),
                            subject: row.subject.clone(),
                            associated: row.associated.clone(),
                            associated_initializers: Vec::new(),
                            methods: Vec::new(),
                        }
                    })
                    .collect();
                (nir::SharedVec::from_vec(stripped), init_count)
            })
            .clone()
    }
}

impl Checker<'_, '_> {
    pub(super) fn base_required_traits(&self) -> nir::SharedVec<n::Trait> {
        if let Ok(guard) = self.base_required_traits.read()
            && let Some((weak, snapshot)) = guard.as_ref()
            && std::ptr::eq(weak.as_ptr(), std::sync::Arc::as_ptr(&self.checked_traits))
            && weak.strong_count() > 0
        {
            return snapshot.clone();
        }
        let stripped = self
            .checked_traits
            .iter()
            .map(|interface| n::Trait {
                declaration: interface.declaration,
                name: interface.name.clone(),
                comptime_only: interface.comptime_only,
                self_parameter: interface.self_parameter,
                type_parameters: interface.type_parameters.clone(),
                parameter_types: interface.parameter_types.clone(),
                parents: interface.parents.clone(),
                requirements: interface.requirements.clone(),
                capabilities: interface.capabilities.clone(),
                associated: interface.associated.clone(),
                methods: Vec::new(),
            })
            .collect();
        let snapshot = nir::SharedVec::from_vec(stripped);
        if let Ok(mut guard) = self.base_required_traits.write() {
            *guard = Some((
                std::sync::Arc::downgrade(&self.checked_traits),
                snapshot.clone(),
            ));
        }
        snapshot
    }
}

fn build_short_name_counts(
    declaration_paths: &BTreeMap<DeclarationId, n::CanonicalDeclarationPath>,
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for path in declaration_paths.values() {
        if !path.name.starts_with("impl#") {
            *counts.entry(path.name.clone()).or_insert(0) += 1;
        }
    }
    counts
}

fn build_clause_param_names(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
) -> BTreeMap<DeclarationId, (String, Span)> {
    let mut names = BTreeMap::new();
    for (_owner, info) in package.owners() {
        let item = info.node.expect_item();
        for param in hir::definitions::declared_clause_parameters(item) {
            if let Some(def_id) = param.definition {
                let decl_id = DeclarationId {
                    package: semantic_package(package_identities, def_id.pkg),
                    local: def_id.index,
                };
                names.insert(decl_id, (param.name.name.as_str().to_string(), param.span));
            }
        }
    }
    names
}

fn unwrap_normal_form_variadic_index(mut ty: &Term) -> Option<usize> {
    loop {
        match ty {
            Term::PureFunction(inner)
            | Term::UnsafeFunction(inner)
            | Term::ComptimeFunction(inner) => ty = inner,
            Term::NormalFormFunction(_, variadic_idx) => return *variadic_idx,
            _ => return None,
        }
    }
}

impl Checker<'_, '_> {
    pub(super) fn declaration_paths(
        &self,
    ) -> &std::sync::Arc<BTreeMap<DeclarationId, n::CanonicalDeclarationPath>> {
        self.declaration_paths.get_or_init(|| {
            std::sync::Arc::new(build_declaration_paths(
                self.package,
                &self.package_identities,
            ))
        })
    }

    fn short_name_counts(&self) -> &BTreeMap<String, usize> {
        self.short_name_counts
            .get_or_init(|| build_short_name_counts(self.declaration_paths()))
    }

    fn clause_param_names(&self) -> &BTreeMap<DeclarationId, (String, Span)> {
        self.clause_param_names
            .get_or_init(|| build_clause_param_names(self.package, &self.package_identities))
    }
}

impl nir::surface_fmt::SurfaceNames for Checker<'_, '_> {
    fn declaration_name(&self, id: DeclarationId) -> Option<String> {
        if let Some((name, _)) = self.clause_param_names().get(&id) {
            return Some(name.clone());
        }
        let path = self.declaration_paths().get(&id)?;
        if path.name.starts_with("impl#") {
            return Some(path.name.clone());
        }
        if self
            .short_name_counts()
            .get(&path.name)
            .copied()
            .unwrap_or(0)
            <= 1
        {
            return Some(path.name.clone());
        }
        if !path.modules.is_empty() {
            return Some(format!("{}.{}", path.modules.join("."), path.name));
        }
        if let Some(meta) = self.package_metadata.get(&path.package)
            && !meta.name.is_empty()
        {
            return Some(format!("{}.{}", meta.name, path.name));
        }
        Some(path.name.clone())
    }

    fn is_variadic_param(&self, head: DeclarationId, arg_index: usize) -> bool {
        if let Some(owner) = self.source_declarations.owner(head) {
            if let Some(item) = self.package.item(owner) {
                let clauses = hir::definitions::declared_clause_parameters(item);
                if let Some(param) = clauses.get(arg_index)
                    && matches!(
                        param.kind.unquoted(),
                        hir::clause::ClauseParamKind::Varadic(..)
                    )
                {
                    return true;
                }
            }
            if let Some(constant) = self.constants.get(&owner)
                && unwrap_normal_form_variadic_index(&constant.ty) == Some(arg_index)
            {
                return true;
            }
            if let Some(sig) = self.signatures.get(&owner)
                && unwrap_normal_form_variadic_index(sig) == Some(arg_index)
            {
                return true;
            }
        }
        self.constants.values().any(|constant| {
            matches!(constant.kind, n::ExprKind::Function(id) if id == head)
                && unwrap_normal_form_variadic_index(&constant.ty) == Some(arg_index)
        })
    }

    fn variant_name(&self, decl: DeclarationId, index: u32) -> Option<String> {
        if let Some(variants) = self.enum_sources.get(&decl)
            && let Some(variant) = variants.get(index as usize)
        {
            return Some(variant.ident.name.as_str().to_string());
        }
        let owner = self.source_declarations.owner(decl)?;
        let item = self.package.item(owner)?;
        let ItemKind::Enum(def) = &item.kind else {
            return None;
        };
        def.variants
            .get(index as usize)
            .map(|variant| variant.ident.name.as_str().to_string())
    }
}

impl Checker<'_, '_> {
    pub(crate) fn fmt_term(&self, term: &Term) -> String {
        nir::surface_fmt::fmt_term(term, self)
    }

    pub(crate) fn fmt_decl(&self, id: DeclarationId) -> String {
        nir::surface_fmt::fmt_decl(id, self)
    }

    pub(crate) fn fmt_interface(&self, interface: &n::InterfaceInstance) -> String {
        let name = self.fmt_decl(interface.declaration);
        if interface.arguments.is_empty() {
            name
        } else {
            let args: Vec<String> = interface
                .arguments
                .iter()
                .map(|arg| self.fmt_term(arg))
                .collect();
            format!("{name}<{}>", args.join(", "))
        }
    }

    pub(crate) fn fmt_predicate(&self, pred: &n::TypePredicate) -> String {
        nir::surface_fmt::fmt_predicate(pred, self)
    }

    #[allow(dead_code)]
    pub(crate) fn fmt_pattern(&self, pat: &n::Pattern) -> String {
        nir::surface_fmt::fmt_pattern(pat, self)
    }

    pub(crate) fn fmt_unknown_reason(reason: &crate::ptc::UnknownReason) -> String {
        match reason {
            crate::ptc::UnknownReason::BudgetExhausted => {
                "type constraint solver reached its reasoning budget".to_string()
            }
            crate::ptc::UnknownReason::UnvalidatedModel => {
                "type equality could not be proved from the current type constraints".to_string()
            }
            crate::ptc::UnknownReason::ArithmeticRange => {
                "integer arithmetic constraint is outside the solver's supported range".to_string()
            }
            crate::ptc::UnknownReason::UnresolvedPrerequisite(msg) => {
                if msg.is_empty() {
                    "a required type prerequisite could not be resolved".to_string()
                } else {
                    format!("a required type prerequisite could not be resolved: {msg}")
                }
            }
        }
    }

    pub(crate) fn fmt_outcome(&self, outcome: &crate::ptc::Outcome) -> String {
        match outcome {
            crate::ptc::Outcome::Entailed(_) => "entailed".to_string(),
            crate::ptc::Outcome::NotEntailed(_) => "not satisfied".to_string(),
            crate::ptc::Outcome::Unknown { reason, .. } => Self::fmt_unknown_reason(reason),
            crate::ptc::Outcome::IllFormed(reason) => format!("ill-formed constraint: {reason}"),
        }
    }

    pub(crate) fn fmt_selection(&self, selection: &crate::implementation::Selection) -> String {
        use crate::implementation::Selection as S;
        match selection {
            S::StaleIndex => "implementation index is stale".to_string(),
            S::UnresolvedInterface => "trait interface is unresolved".to_string(),
            S::Selected(id) => format!("selected `{}`", self.fmt_decl(*id)),
            S::Conflict(ids) => {
                let names = ids
                    .iter()
                    .map(|id| format!("`{}`", self.fmt_decl(*id)))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("conflicting implementations: {names}")
            }
            S::Deferred {
                applicable,
                pending,
            } => format!(
                "deferred ({} applicable, {} pending)",
                applicable.len(),
                pending.len()
            ),
            S::NoApplicableCandidate => "no applicable implementation found".to_string(),
            S::InvalidCandidate(id) => format!("invalid candidate `{}`", self.fmt_decl(*id)),
        }
    }

    pub(crate) fn fmt_impl_error(&self, err: &crate::implementation::Error) -> String {
        use crate::implementation::Error as E;
        match err {
            E::BudgetExhausted => "implementation resolution budget exhausted".to_string(),
            E::DuplicateDeclaration(id) => {
                format!(
                    "duplicate implementation declaration `{}`",
                    self.fmt_decl(*id)
                )
            }
            E::Ownership(ownership) => format!("orphan/ownership check failed: {ownership:?}"),
            E::InvalidPhaseHead(msg) => format!("invalid trait phase head: {msg}"),
            E::AmbiguousPhaseRelationship => "ambiguous trait phase relationship".to_string(),
            E::UndeterminedPhaseRelationship(msg) => {
                format!("undetermined trait phase relationship: {msg}")
            }
        }
    }

    pub(crate) fn rigid_param_note(&self, term: &Term) -> Option<DiagnosticNote> {
        let Term::Rigid { declaration, sort } = term else {
            return None;
        };
        let (name, span) = self.clause_param_names().get(declaration)?;
        if span.is_dummy() {
            return None;
        }
        let kind = if *sort == Sort::Type {
            "type parameter"
        } else {
            "parameter"
        };
        Some(DiagnosticNote {
            source: source(*span),
            message: format!("{kind} `{name}` declared here"),
        })
    }
}

fn build_package_metadata(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
) -> Result<BTreeMap<u64, n::PackageMetadata>, Error> {
    let mut ids: BTreeSet<u64> = package_identities.values().copied().collect();
    ids.extend(protocols.package_names.keys().copied());
    ids.extend(protocols.package_versions.keys().copied());
    ids.extend(protocols.builtin_implementation_packages.iter().copied());
    let mut package_spans: BTreeMap<u64, Span> = BTreeMap::new();
    for (owner, info) in package.owners() {
        if let Some(def_id) = package.owner_definition(owner)
            && let Some(&identity) = package_identities.get(&def_id.pkg)
        {
            package_spans
                .entry(identity)
                .or_insert_with(|| info.node.expect_item().span);
        }
    }
    let mut result = BTreeMap::new();
    for id in ids {
        let name = protocols
            .package_names
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let version = match protocols.package_versions.get(&id) {
            Some(ver) => {
                if !n::is_valid_semver(ver) {
                    return Err(error(
                        package_spans.get(&id).copied().unwrap_or_default(),
                        format!(
                            "package {id} (`{name}`) declares invalid SemVer 2.0.0 version `{ver}`"
                        ),
                    ));
                }
                ver.clone()
            }
            None => "0.0.0".to_string(),
        };
        result.insert(id, n::PackageMetadata { name, version });
    }
    Ok(result)
}

fn build_declaration_paths(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
) -> BTreeMap<DeclarationId, n::CanonicalDeclarationPath> {
    build_declaration_paths_range(package, package_identities, world_cache::OwnerRange::All)
}

fn build_declaration_paths_range(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    range: world_cache::OwnerRange,
) -> BTreeMap<DeclarationId, n::CanonicalDeclarationPath> {
    let mut paths = BTreeMap::new();
    extend_declaration_paths_range(package, package_identities, range, &mut paths);
    paths
}

fn extend_declaration_paths_range(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    range: world_cache::OwnerRange,
    paths: &mut BTreeMap<DeclarationId, n::CanonicalDeclarationPath>,
) {
    let mut contained = BTreeSet::new();
    let mut children: BTreeMap<OwnerId, &[OwnerId]> = BTreeMap::new();
    for (owner, info) in package.owners() {
        if !range.contains(owner) {
            continue;
        }
        let slice = match &info.node.expect_item().kind {
            ItemKind::Mod(item) => item.items.as_slice(),
            ItemKind::Struct(item) => item.nested_items.as_slice(),
            ItemKind::Enum(item) => item.nested_items.as_slice(),
            ItemKind::Trait(item) => item.items.as_slice(),
            ItemKind::Impl(item) => item.items.as_slice(),
            _ => continue,
        };
        contained.extend(slice.iter().copied());
        children.insert(owner, slice);
    }

    let mut roots = Vec::new();
    for (owner, info) in package.owners() {
        if !range.contains(owner) {
            continue;
        }
        if matches!(info.node.expect_item().kind, ItemKind::Mod(_)) && !contained.contains(&owner) {
            if let Some(def_id) = package.owner_definition(owner) {
                roots.push((def_id.pkg, def_id.index, owner));
            }
        }
    }
    roots.sort_by_key(|&(pkg, index, _)| (pkg, index));

    let mut visited_owners = BTreeSet::new();

    #[allow(clippy::too_many_arguments)]
    fn visit_owner(
        package: &hir::Package<'_>,
        package_identities: &BTreeMap<u32, u64>,
        children: &BTreeMap<OwnerId, &[OwnerId]>,
        owner: OwnerId,
        is_root_mod: bool,
        modules: &mut Vec<String>,
        impl_ordinal: Option<usize>,
        paths: &mut BTreeMap<DeclarationId, n::CanonicalDeclarationPath>,
        visited_owners: &mut BTreeSet<OwnerId>,
    ) {
        if !visited_owners.insert(owner) {
            return;
        }
        let Some(item) = package.item(owner) else {
            return;
        };
        let decl_id = declaration(package, package_identities, owner);
        let item_name = if let Some(ord) = impl_ordinal {
            format!("impl#{ord}")
        } else {
            item.ident.name.as_str().to_string()
        };
        paths.insert(
            decl_id,
            n::CanonicalDeclarationPath {
                package: decl_id.package,
                modules: modules.clone(),
                name: item_name.clone(),
            },
        );
        let Some(&child_slice) = children.get(&owner) else {
            return;
        };
        let push_segment = match &item.kind {
            ItemKind::Mod(_) => !is_root_mod,
            ItemKind::Struct(_) | ItemKind::Enum(_) | ItemKind::Trait(_) | ItemKind::Impl(_) => {
                true
            }
            _ => false,
        };
        if push_segment {
            modules.push(item_name);
        }
        let mut child_impl_ordinal = 0usize;
        for &child in child_slice {
            let next_impl_ordinal = if package
                .item(child)
                .is_some_and(|it| matches!(it.kind, ItemKind::Impl(_)))
            {
                let ord = child_impl_ordinal;
                child_impl_ordinal += 1;
                Some(ord)
            } else {
                None
            };
            visit_owner(
                package,
                package_identities,
                children,
                child,
                false,
                modules,
                next_impl_ordinal,
                paths,
                visited_owners,
            );
        }
        if push_segment {
            modules.pop();
        }
    }

    for (_, _, root) in roots {
        let mut modules = Vec::new();
        visit_owner(
            package,
            package_identities,
            &children,
            root,
            true,
            &mut modules,
            None,
            paths,
            &mut visited_owners,
        );
    }

    // Cover any remaining owners (e.g. declarations inside bodies) via lexical_parents.
    for (owner, info) in package.owners() {
        if !range.contains(owner) || visited_owners.contains(&owner) {
            continue;
        }
        let item = info.node.expect_item();
        let decl_id = declaration(package, package_identities, owner);
        let mut chain = Vec::new();
        let mut cursor = package.lexical_parents.get(&owner).copied();
        let mut guard = 0usize;
        while let Some(parent) = cursor {
            guard += 1;
            if guard > 256 {
                break;
            }
            let parent_decl = declaration(package, package_identities, parent);
            if let Some(parent_path) = paths.get(&parent_decl) {
                let mut full = parent_path.modules.clone();
                if !parent_path.name.is_empty() {
                    full.push(parent_path.name.clone());
                }
                chain.reverse();
                full.extend(chain);
                chain = full;
                break;
            }
            if let Some(p_item) = package.item(parent) {
                chain.push(p_item.ident.name.as_str().to_string());
            }
            cursor = package.lexical_parents.get(&parent).copied();
        }
        paths.insert(
            decl_id,
            n::CanonicalDeclarationPath {
                package: decl_id.package,
                modules: chain,
                name: item.ident.name.as_str().to_string(),
            },
        );
    }
}

impl Checker<'_, '_> {
    fn intern_runtime_id(&mut self, domain: Term, span: Span) -> Result<nir::RuntimeId, Error> {
        let local_id = self.next_runtime_id;
        self.next_runtime_id = local_id
            .checked_add(1)
            .ok_or_else(|| error(span, "runtime dependency identity space exhausted"))?;
        let id = nir::RuntimeId {
            instance: 0,
            local: local_id,
        };
        self.implementation_index
            .register_runtime_domain(id, domain.clone())
            .map_err(|message| error(span, message))?;
        self.inherent_index
            .register_runtime_domain(id, domain.clone())
            .map_err(|message| error(span, message))?;
        self.runtime_domains.insert(id, domain);
        Ok(id)
    }

    fn record_runtime_expr_captures(&mut self, expr: &n::Expr, span: Span) -> Result<(), Error> {
        let mut work = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let before = work;
        let free = nir::free_bindings::collect(expr, &mut work);
        self.required_steps = self.required_steps.saturating_sub((before - work) as u64);
        let free = free.map_err(|reason| error(span, reason.to_string()))?;
        for binding in free {
            let Some(ty) = self.locals.get(&binding).cloned() else {
                return Err(error(
                    span,
                    "runtime dependency refers to a local binding that is no longer in scope",
                ));
            };
            for frame in &mut self.captures {
                if frame.outer.contains(&binding)
                    && !frame
                        .values
                        .iter()
                        .any(|capture| capture.binding == binding)
                {
                    frame.values.push(n::Capture {
                        value: None,
                        binding,
                        ty: ty.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    fn deliver_runtime_dependency(
        &mut self,
        term: &Term,
        expected_inner: &Term,
        span: Span,
    ) -> Result<n::Expr, Error> {
        match term {
            Term::Rigid {
                declaration,
                sort: Sort::Runtime,
            } => {
                let Some((binding, inner_ty)) =
                    self.active_env_parameters.get(declaration).cloned()
                else {
                    return Err(error(
                        span,
                        "runtime quote dependency is not available in this function scope",
                    ));
                };
                self.require_expression(&inner_ty, expected_inner, span)?;
                if let Some(frame) = self.captures.last_mut()
                    && !frame.comptime
                    && frame.outer.contains(&binding)
                {
                    frame
                        .operational_rigid_envs
                        .entry(*declaration)
                        .or_insert_with(|| (binding, inner_ty.clone()));
                    return Ok(n::Expr {
                        source: source(span),
                        ty: inner_ty,
                        kind: K::Local(binding),
                    });
                }
                let expr = n::Expr {
                    source: source(span),
                    ty: inner_ty,
                    kind: K::Local(binding),
                };
                self.record_runtime_expr_captures(&expr, span)?;
                Ok(expr)
            }
            Term::RuntimeField { .. } => {
                let value = self.deliver_runtime_field(term, span)?;
                self.require_expression(&value.ty, expected_inner, span)?;
                Ok(value)
            }
            Term::Runtime(id) => {
                let delivered = if let Some(entry) = self.local_runtime_deliveries.get(id) {
                    if let Some((binding, epoch)) = entry.checked_epoch {
                        let current = self
                            .local_write_versions
                            .get(&binding)
                            .copied()
                            .unwrap_or(0);
                        if current != epoch {
                            return Err(error(
                                span,
                                "runtime dependency binding was modified after capture",
                            ));
                        }
                    }
                    constants::charge_copy(&entry.expr, &mut self.required_steps, span)?;
                    let owner = entry.address_owner;
                    let operand = entry.expr.clone();
                    if id.instance == 0 && self.captures.last().is_some_and(|frame| !frame.comptime)
                    {
                        let mut work = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                        let before = work;
                        let free = nir::free_bindings::collect(&operand, &mut work);
                        self.required_steps =
                            self.required_steps.saturating_sub((before - work) as u64);
                        let free = free.map_err(|reason| error(span, reason.to_string()))?;
                        for binding in &free {
                            if !self.locals.contains_key(binding) {
                                return Err(error(
                                    span,
                                    "runtime dependency refers to a local binding that is no longer in scope",
                                ));
                            }
                        }
                        if matches!(operand.kind, K::AddressOf(ref place) if matches!(place.kind, K::Local(_)))
                            && let Some(owner_site) = owner
                            && !self.captures.iter().any(|frame| frame.site == owner_site)
                        {
                            return Err(error(
                                span,
                                "runtime address belongs to a closure that is no longer in scope",
                            ));
                        }
                        let frame = self.captures.last().unwrap();
                        let is_enclosing = free.iter().any(|b| frame.outer.contains(b))
                            && owner != Some(frame.site);
                        if is_enclosing {
                            let ty = declaration_inputs::copy_input_domain(
                                &operand.ty,
                                &mut self.required_steps,
                                span,
                            )?;
                            let op_binding = n::LocalId {
                                owner: n::IMPLICIT_RUNTIME_ENV_OWNER,
                                index: id.local,
                            };
                            self.captures
                                .last_mut()
                                .unwrap()
                                .operational_runtime_envs
                                .entry(*id)
                                .or_insert_with(|| (op_binding, owner, operand));
                            n::Expr {
                                source: source(span),
                                ty,
                                kind: K::Local(op_binding),
                            }
                        } else {
                            self.capture_runtime_operand(*id, owner, operand, span)?
                        }
                    } else {
                        self.capture_runtime_operand(*id, owner, operand, span)?
                    }
                } else if let Some(global_expr) = self.global_runtime_deliveries.get(id) {
                    constants::charge_copy(global_expr, &mut self.required_steps, span)?;
                    global_expr.clone()
                } else {
                    return Err(error(
                        span,
                        "runtime dependency is not deliverable in this scope",
                    ));
                };
                self.require_expression(&delivered.ty, expected_inner, span)?;
                Ok(delivered)
            }
            _ => Err(error(span, "invalid runtime dependency argument")),
        }
    }

    fn integer_layout(&self, primitive: P) -> Option<(bool, u32)> {
        self.target.map_or_else(
            || primitive.fixed_integer_layout(),
            |target| target.integer_layout(primitive),
        )
    }

    /// Resolve signature dependencies on demand, retaining only completed
    /// signatures. Recursive value bodies do not require recursive signatures;
    /// cycles through type observations are diagnosed explicitly.
    fn validate_comptime_receiver(&self, owner: OwnerId) -> Result<(), Error> {
        let Some(
            ItemKind::Fn(signature, _)
            | ItemKind::Case(signature, _)
            | ItemKind::FnDeclaration(signature),
        ) = self.package.item(owner).map(|item| &item.kind)
        else {
            return Ok(());
        };
        if signature.modifiers.is_comptime {
            if let Some(receiver) = signature
                .params
                .iter()
                .find(|parameter| matches!(parameter.ty.kind, TyParamKind::Itself { is_ref: true }))
            {
                return Err(error(
                    receiver.span,
                    "comptime methods use value-reference self; replace *self with self",
                ));
            }
        }
        Ok(())
    }

    /// Constraint 1 (Public Interface Self-Containment):
    /// `pub fn`, `open fn` base declarations, and `trait` method declarations
    /// must declare complete explicit parameter and return types without `_`
    /// placeholders or body-driven signature inference. Private functions and
    /// closures retain module-local inference.
    fn check_public_interface_self_containment(
        &self,
        owner: OwnerId,
        item: &hir::Item<'_>,
        sig: &hir::FnSig<'_>,
    ) -> Result<(), Error> {
        if sig.modifiers.is_function_template
            || sig.modifiers.is_test_template
            || self.pattern_fn_arm_targets.contains_key(&owner)
            || self.package.is_pattern_fn_arm(owner)
        {
            return Ok(());
        }
        let is_trait_member = self
            .self_containers
            .get(&owner)
            .and_then(|parent| self.package.item(*parent))
            .is_some_and(|parent| matches!(parent.kind, ItemKind::Trait(_)));
        let is_open_fn_base = matches!(item.kind, ItemKind::FnDeclaration(_))
            && self
                .package
                .owner_definition(owner)
                .is_some_and(|def| self.package.has_pattern_fn_arms(def));
        let is_public_boundary = self.package.is_public(owner)
            || is_trait_member
            || is_open_fn_base
            || matches!(item.kind, ItemKind::FnDeclaration(_));
        if !is_public_boundary {
            return Ok(());
        }
        let boundary_kind = if is_trait_member {
            "trait method"
        } else if is_open_fn_base {
            "open fn"
        } else if self.package.is_public(owner) {
            "pub fn"
        } else {
            "function declaration"
        };
        for param in sig.params {
            let ty_expr = match param.ty.kind {
                TyParamKind::Positional(ty)
                | TyParamKind::PositionalDependencyCatched(_, ty)
                | TyParamKind::Optional(_, ty, _)
                | TyParamKind::Varadic(_, ty) => Some(ty),
                TyParamKind::Itself { .. } | TyParamKind::Case(_) => None,
            };
            if ty_expr.is_some_and(hir_type_contains_placeholder) {
                return Err(error(
                    param.span,
                    format!(
                        "{boundary_kind} `{}` must have an explicit parameter type: public interfaces do not allow body-driven signature inference",
                        item.ident.name
                    ),
                ));
            }
        }
        if let Some(ret_ty) = sig.return_ty
            && hir_type_contains_placeholder(ret_ty)
        {
            return Err(error(
                ret_ty.span,
                format!(
                    "{boundary_kind} `{}` must have an explicit return type: public interfaces do not allow body-driven signature inference",
                    item.ident.name
                ),
            ));
        }
        Ok(())
    }

    fn ensure_signature(&mut self, owner: OwnerId, span: Span) -> Result<(), Error> {
        self.validate_comptime_receiver(owner)?;
        if self.builtin_normal_form_constant(owner, span)?.is_some() {
            return Ok(());
        }
        if self.package.item(owner).is_some_and(
            |item| matches!(&item.kind, ItemKind::Fn(sig, _) if sig.modifiers.is_test_template),
        ) {
            return Err(error(
                span,
                "test templates are instantiated with `test ... use`, not called as functions",
            ));
        }
        self.validate_quote_function(owner, span)?;
        if self.is_data_consumer(owner) {
            return Err(error(
                span,
                "contextual data consumers are invoked at comptime construction boundaries, not as ordinary function values",
            ));
        }
        if self.is_pattern_generator(owner) {
            return self.ensure_pattern_generator(owner, span);
        }
        if self.is_code_generator(owner) {
            return self.ensure_code_generator(owner, span);
        }
        if self.signatures.contains_key(&owner)
            || self.interface_signatures.contains_key(&owner)
            || self.open_functions.contains_key(&owner)
        {
            return Ok(());
        }
        if self.active_signatures.len() >= 64 {
            return Err(error(
                span,
                "function signature dependency depth limit exceeded",
            ));
        }
        if !self.active_signatures.insert(owner) {
            return Err(error(span, "cyclic function signature dependency"));
        }
        let checked = self.in_declaration_scope(owner, |this| this.form_signature(owner, span));
        self.active_signatures.remove(&owner);
        if checked.is_ok() {
            self.publish_normal_head(owner);
        } else {
            // A recursive signature check can see the staged telescope. Once
            // formation fails its provisional constructor evidence expires.
            self.normal_parameters.remove(&owner);
        }
        checked
    }

    fn form_signature(&mut self, owner: OwnerId, span: Span) -> Result<(), Error> {
        self.context = self.nominal_context();
        // Declaration obligations survive a failed caller-side inference probe;
        // keep them separate from the caller's speculative obligations.
        let saved_pending = self.pending_type_uses.replace(Vec::new());
        let package = self.package;
        let saved_capabilities = self.capabilities.get(&owner).cloned();
        let had_contract = self.requirements.contains_key(&owner);
        let checked = (|| {
            let item = package
                .item(owner)
                .ok_or_else(|| error(span, "missing function declaration"))?;
            let (ItemKind::Fn(sig, _)
            | ItemKind::Case(sig, _)
            | ItemKind::FnDeclaration(sig)
            | ItemKind::Effect(sig, _)) = &item.kind
            else {
                return Err(error(span, "declaration is not a supported callable"));
            };
            self.check_public_interface_self_containment(owner, item, sig)?;
            if let Some(parent) = self.effect_parents.get(&owner).copied() {
                self.ensure_contract(parent, span)?;
            }
            let lexical_inputs = self.lexical_input_plan(owner, span)?;
            let mut type_parameters = if let Some(parent) = self
                .effect_parents
                .get(&owner)
                .or_else(|| self.self_containers.get(&owner))
            {
                self.type_parameters[parent]
                    .iter()
                    .copied()
                    .chain(self.nominal_capture_ids(*parent))
                    .collect()
            } else if package.lexical_parents.contains_key(&owner) {
                lexical_inputs.declarations().collect()
            } else {
                match self.self_types.get(&owner) {
                    Some(Term::Rigid {
                        declaration: interface,
                        ..
                    }) => {
                        let parent = self.source_declarations.owner(*interface).unwrap();
                        std::iter::once(*interface)
                            .chain(self.type_parameters[&parent].iter().copied())
                            .collect()
                    }
                    _ => Vec::new(),
                }
            };
            self.prepare_template_application(owner)?;
            let parent = self
                .effect_parents
                .get(&owner)
                .or_else(|| self.self_containers.get(&owner))
                .or_else(|| package.lexical_parents.get(&owner))
                .copied()
                .or_else(|| {
                    let Some(Term::Rigid {
                        declaration: interface,
                        ..
                    }) = self.self_types.get(&owner)
                    else {
                        return None;
                    };
                    self.source_declarations.owner(*interface)
                });
            let mut capabilities = parent
                .and_then(|parent| self.capabilities.get(&parent))
                .cloned()
                .unwrap_or_default();
            if let Some(parent) = package.lexical_parents.get(&owner).copied() {
                for capability in &mut capabilities {
                    capability.subject =
                        self.lift_lexical_type(parent, &capability.subject, span)?;
                    for argument in &mut capability.interface_arguments {
                        *argument = self.lift_lexical_type(parent, argument, span)?;
                    }
                }
            }
            self.capabilities.insert(owner, capabilities.clone());
            let parameter_subjects = required::parameter_capability_subjects(sig.clause_params)?;
            let mut pending_capabilities = Vec::new();
            for (subject, bound) in &parameter_subjects {
                let atom = Expr {
                    kind: H::TraitBound(subject, bound),
                    ..subject.clone()
                };
                let mut atoms = Vec::new();
                required::signature_capability_atoms(&atom, &mut atoms, 0)?;
                pending_capabilities.extend(atoms.into_iter().map(|atom| (atom, false)));
            }
            let inherited = type_parameters.len();
            if (sig.modifiers.is_comptime
                || sig.modifiers.is_normal_form_head
                || sig.modifiers.is_quote
                || sig.modifiers.is_function_template
                || matches!(item.kind, ItemKind::Effect(..)))
                && type_parameters[..inherited].iter().any(|id| {
                    self.trait_input_domain(*id)
                        .is_some_and(|domain| matches!(domain, Term::Lift(_)))
                })
            {
                return Err(error(
                    item.span,
                    "comptime, normal-form, quote, template, or effect functions cannot inherit quote runtime dependencies",
                ));
            }
            let mut local_sorts = BTreeMap::new();
            self.normal_input_prefixes.entry(owner).or_default();
            let mut deferred_variadic_checks = Vec::new();
            let mut pending_clause_declarations: BTreeSet<DeclarationId> = sig
                .clause_params
                .iter()
                .filter_map(|parameter| {
                    parameter.definition.map(|definition| DeclarationId {
                        package: semantic_package(&self.package_identities, definition.pkg),
                        local: definition.index,
                    })
                })
                .collect();
            let mut assumed_constraints = BTreeSet::new();
            for (slot, parameter) in sig.clause_params.iter().enumerate() {
                use hir::clause::ClauseParamKind as Clause;
                if let Some(prev_def) = slot
                    .checked_sub(1)
                    .and_then(|prev| sig.clause_params[prev].definition)
                {
                    pending_clause_declarations.remove(&DeclarationId {
                        package: semantic_package(&self.package_identities, prev_def.pkg),
                        local: prev_def.index,
                    });
                }
                self.assume_ready_signature_constraints(
                    owner,
                    sig.clause_constraints,
                    &pending_clause_declarations,
                    &mut assumed_constraints,
                )?;
                self.ready_signature_capabilities_entries(
                    owner,
                    &mut pending_capabilities,
                    false,
                    true,
                )?;
                let is_quote = parameter.kind.is_quote();
                let unquoted = parameter.kind.unquoted();
                let domain = if is_quote {
                    if matches!(item.kind, ItemKind::Effect(..))
                        || sig.modifiers.is_comptime
                        || sig.modifiers.is_normal_form_head
                        || sig.modifiers.is_quote
                        || sig.modifiers.is_function_template
                    {
                        return Err(error(
                            parameter.span,
                            "quote clause parameter is only supported on ordinary runtime functions",
                        ));
                    }
                    let (Clause::Positional(_, declared) | Clause::Optional(_, declared, _)) =
                        *unquoted
                    else {
                        return Err(error(
                            parameter.span,
                            "quote clause parameter must be positional or optional",
                        ));
                    };
                    let domain = self.type_expr(declared)?;
                    if !matches!(domain, Term::Lift(_)) {
                        return Err(error(
                            parameter.span,
                            "quote clause parameter requires a lift type domain",
                        ));
                    }
                    if !self.normal_input_domain_supported(
                        &domain,
                        &type_parameters[..inherited],
                        &local_sorts,
                        parameter.span,
                    )? {
                        return Err(error(
                            parameter.span,
                            "quote clause parameter type is not yet supported",
                        ));
                    }
                    domain
                } else {
                    let domain = match *unquoted {
                        Clause::Type(_) | Clause::TraitBound(..) => p(P::Type),
                        Clause::Varadic(_, declared) => {
                            let domain = self.type_expr(declared)?;
                            if slot + 1 != sig.clause_params.len() {
                                return Err(error(
                                    parameter.span,
                                    "variadic clause input must be the final parameter",
                                ));
                            }
                            if self.list_element_type(&domain).is_none() {
                                if !self.normal_input_domain_supported(
                                    &domain,
                                    &type_parameters[..inherited],
                                    &local_sorts,
                                    parameter.span,
                                )? {
                                    return Err(error(
                                        parameter.span,
                                        "normal-form parameter type is not yet supported",
                                    ));
                                }
                                if self.protocols.variadic_collector.is_none()
                                    && self.protocols.try_variadic_collector.is_none()
                                    && !self.is_default_collection_shape(
                                        &domain,
                                        false,
                                        parameter.span,
                                    )?
                                {
                                    return Err(error(
                                        parameter.span,
                                        "variadic clause input requires a bound meta.List<T> or VariadicCollector",
                                    ));
                                }
                                if local_sorts.keys().any(|id| domain.mentions_rigid(*id)) {
                                    deferred_variadic_checks.push((
                                        domain.clone(),
                                        sig.modifiers.is_comptime,
                                        parameter.span,
                                    ));
                                } else {
                                    self.check_variadic_collection_domain(
                                        &domain,
                                        false,
                                        sig.modifiers.is_comptime,
                                        parameter.span,
                                    )?;
                                }
                            }
                            domain
                        }
                        Clause::Positional(_, declared) | Clause::Optional(_, declared, _) => {
                            let domain = self.type_expr(declared)?;
                            if !self.normal_input_domain_supported(
                                &domain,
                                &type_parameters[..inherited],
                                &local_sorts,
                                parameter.span,
                            )? {
                                return Err(error(
                                    parameter.span,
                                    "normal-form parameter type is not yet supported",
                                ));
                            }
                            domain
                        }
                        Clause::Quote(_) => unreachable!(),
                    };
                    if matches!(domain, Term::Lift(_)) {
                        return Err(error(
                            parameter.span,
                            "lift type domain requires a quote clause parameter",
                        ));
                    }
                    domain
                };
                let definition = parameter
                    .definition
                    .ok_or_else(|| error(parameter.span, "missing clause parameter identity"))?;
                let id = DeclarationId {
                    package: semantic_package(&self.package_identities, definition.pkg),
                    local: definition.index,
                };
                let sort = Sort::of_comptime_domain(&domain);
                local_sorts.insert(id, sort);
                self.record_clause_input(owner, id, local(parameter.hir_id), domain);
                if !sig.modifiers.is_normal_form_head || sort == Sort::Type {
                    if sig.modifiers.is_normal_form_head {
                        // Publish each Type binder for the next domain check.
                        if type_parameters.len() == inherited {
                            self.type_parameters.insert(owner, type_parameters.clone());
                        }
                        self.type_parameters.push(owner, id);
                    } else if sort == Sort::Type {
                        self.type_parameters.push_unique(owner, id);
                    }
                    type_parameters.push(id);
                }
            }
            let normal_parameters = &self.normal_input_prefixes[&owner];
            capabilities = self.capabilities.get(&owner).cloned().unwrap_or_default();
            if had_contract {
                for requirement in saved_capabilities.iter().flatten() {
                    if !capabilities.contains(requirement) {
                        capabilities.push(requirement.clone());
                    }
                }
            }
            self.capabilities.insert(owner, capabilities);
            if !sig.modifiers.is_normal_form_head {
                let domains: Vec<_> = type_parameters[..inherited]
                    .iter()
                    .map(|id| self.trait_input_domain(*id).unwrap_or_else(|| p(P::Type)))
                    .chain(normal_parameters.iter().map(|(_, _, ty)| ty.clone()))
                    .collect();
                for (id, domain) in type_parameters.iter().zip(&domains) {
                    self.implementation_index
                        .register_parameter_domain(*id, domain.clone())
                        .map_err(|message| error(span, message))?;
                    self.inherent_index
                        .register_parameter_domain(*id, domain.clone())
                        .map_err(|message| error(span, message))?;
                }
                for &id in &type_parameters {
                    self.parameter_domain_owners.entry(id).or_insert(owner);
                }
                self.trait_parameter_types.insert(owner, domains);
            }
            self.type_parameters.insert(owner, type_parameters);
            let mut parameters = normal_parameters
                .iter()
                .filter(|(_, _, ty)| sig.modifiers.is_normal_form_head && *ty != p(P::Type))
                .map(|(_, _, ty)| Parameter {
                    sort: Sort::ComptimeValue,
                    ty: ty.clone(),
                })
                .collect::<Vec<_>>();
            if sig.modifiers.is_normal_form_head {
                self.normal_parameters
                    .insert(owner, normal_parameters.clone());
            }
            pending_clause_declarations.clear();
            self.assume_ready_signature_constraints(
                owner,
                sig.clause_constraints,
                &pending_clause_declarations,
                &mut assumed_constraints,
            )?;
            for clause in sig.clause_constraints {
                if let hir::clause::ClauseConstraintKind::Requires(value) = clause.kind {
                    let mut atoms = Vec::new();
                    required::signature_capability_atoms(value, &mut atoms, 0)?;
                    pending_capabilities.extend(atoms.into_iter().map(|atom| (atom, true)));
                }
            }
            self.ready_signature_capabilities_entries(
                owner,
                &mut pending_capabilities,
                false,
                true,
            )?;
            for (domain, comptime, var_span) in deferred_variadic_checks {
                self.check_variadic_collection_domain(&domain, false, comptime, var_span)?;
            }
            if let ItemKind::Effect(_, modifiers) = &item.kind {
                let is_direct_passing = self
                    .direct_passing_effects
                    .get(&owner)
                    .copied()
                    .unwrap_or(modifiers.is_direct_passing);
                if is_direct_passing && (modifiers.is_async || !sig.params.is_empty()) {
                    return Err(error(
                        item.span,
                        "direct passing effects must be synchronous and have no parameters",
                    ));
                }
            }
            let is_quote_fn = matches!(
                &item.kind,
                ItemKind::Fn(sig, _) | ItemKind::FnDeclaration(sig) if sig.modifiers.is_quote
            );
            let mut annotations = Vec::new();
            for (parameter_index, parameter) in sig.params.iter().enumerate() {
                if !annotations.is_empty() {
                    let scope = vec![annotations.iter().map(|(sort, _)| *sort).collect()];
                    let scoped = self.context.theory_in_scope(scope);
                    let prev = std::mem::replace(&mut self.context, scoped);
                    for assumption in prev.assumptions() {
                        self.context.assume(assumption.clone());
                    }
                    self.assume_ready_signature_constraints(
                        owner,
                        sig.clause_constraints,
                        &BTreeSet::new(),
                        &mut assumed_constraints,
                    )?;
                }
                self.ready_signature_capabilities_entries(
                    owner,
                    &mut pending_capabilities,
                    false,
                    true,
                )?;
                if parameter.ty.is_catch() {
                    let ItemKind::Effect(_, modifiers) = &item.kind else {
                        return Err(error(
                            parameter.span,
                            "catch parameters require continuation binding, which is only supported on effect declarations",
                        ));
                    };
                    if modifiers.is_async {
                        return Err(error(
                            parameter.span,
                            "async effects cannot declare catch continuation parameters",
                        ));
                    }
                    if parameter.ty.flags != hir::common::TPARAM_CATCH
                        || !matches!(parameter.ty.kind, TyParamKind::Positional(_))
                    {
                        return Err(error(
                            parameter.span,
                            "catch parameter cannot be combined with other parameter markers",
                        ));
                    }
                    if parameter_index + 1 != sig.params.len() {
                        return Err(error(
                            parameter.span,
                            "catch parameter must be the trailing parameter of an effect operation",
                        ));
                    }
                    let TyParamKind::Positional(ty) = parameter.ty.kind else {
                        unreachable!()
                    };
                    let annotation = self.signature_annotation(ty)?;
                    self.check_template_parameter_annotation(parameter, &annotation)?;
                    let open_functions::Annotation::Known(ty) = annotation else {
                        return Err(error(
                            parameter.span,
                            "catch parameter must have concrete type builtin.Continuation",
                        ));
                    };
                    if ty != p(P::Continuation) {
                        return Err(error(
                            parameter.span,
                            "catch parameter must have type builtin.Continuation",
                        ));
                    }
                    // The continuation handle is supplied by the control backend
                    // at the handler boundary, not by operation request sites.
                    continue;
                }
                if matches!(item.kind, ItemKind::Effect(..))
                    && !matches!(parameter.ty.kind, TyParamKind::Positional(_))
                {
                    return Err(error(
                        parameter.span,
                        "effect parameter protocol is not yet implemented",
                    ));
                }
                let is_contextual_quote = is_quote_fn
                    && parameter.ty.is_implicit()
                    && parameter.ty.is_quote()
                    && !parameter.ty.is_comptime()
                    && !parameter.ty.is_lambda()
                    && matches!(parameter.ty.kind, TyParamKind::Positional(_));
                let is_comptime_quote = sig.modifiers.is_comptime
                    && parameter.ty.is_quote()
                    && !parameter.ty.is_comptime()
                    && !parameter.ty.is_lambda()
                    && matches!(
                        parameter.ty.kind,
                        TyParamKind::Positional(_) | TyParamKind::Optional(..)
                    );
                let allowed_flags = if is_contextual_quote || is_comptime_quote {
                    hir::common::TPARAM_IMPLICIT
                        | hir::common::TPARAM_LAMBDA
                        | hir::common::TPARAM_COMPTIME
                        | hir::common::TPARAM_QUOTE
                } else {
                    hir::common::TPARAM_IMPLICIT
                        | hir::common::TPARAM_LAMBDA
                        | hir::common::TPARAM_COMPTIME
                };
                if parameter.ty.flags & !allowed_flags != 0 {
                    return Err(error(
                        parameter.span,
                        "parameter protocols are not implemented",
                    ));
                }
                if (parameter.ty.is_implicit() || parameter.ty.is_lambda())
                    && (matches!(item.kind, ItemKind::Effect(..))
                        || !matches!(
                            parameter.ty.kind,
                            TyParamKind::Positional(_)
                                | TyParamKind::PositionalDependencyCatched(..)
                        ))
                {
                    return Err(error(
                        parameter.span,
                        "this parameter marker combination is not yet implemented",
                    ));
                }
                let annotation = match parameter.ty.kind {
                    TyParamKind::Itself { is_ref } => {
                        if parameter_index != 0 {
                            return Err(error(parameter.span, "self must be the first parameter"));
                        }
                        let subject = self.self_type(owner, parameter.span)?;
                        if is_ref {
                            open_functions::Annotation::Known(Term::Pointer(Box::new(subject)))
                        } else {
                            open_functions::Annotation::Known(subject)
                        }
                    }
                    TyParamKind::Positional(ty)
                        if matches!(ty.kind, hir::ExprKind::TyPlaceholder)
                            && self.pattern_fn_arm_targets.contains_key(&owner) =>
                    {
                        open_functions::Annotation::Known(self.pattern_fn_arm_parameter_type(
                            owner,
                            parameter_index,
                            parameter.span,
                        )?)
                    }
                    TyParamKind::Optional(_, ty, _)
                    | TyParamKind::Positional(ty)
                    | TyParamKind::PositionalDependencyCatched(_, ty)
                    | TyParamKind::Varadic(_, ty) => self.signature_annotation(ty)?,
                    TyParamKind::Case(_) => {
                        if self.pattern_fn_arm_targets.contains_key(&owner) {
                            open_functions::Annotation::Known(self.pattern_fn_arm_parameter_type(
                                owner,
                                parameter_index,
                                parameter.span,
                            )?)
                        } else {
                            return Err(error(
                                parameter.span,
                                "case parameters are only valid on quote function template arm instances",
                            ));
                        }
                    }
                };
                self.check_template_parameter_annotation(parameter, &annotation)?;
                if annotation.needs_instance() {
                    // This records staging only. A pending comptime domain is
                    // not yet known to be Type; invocation determines that sort
                    // before publishing a concrete function signature.
                    let phase = if parameter.ty.is_comptime() {
                        Sort::ComptimeValue
                    } else {
                        Sort::Runtime
                    };
                    annotations.push((phase, annotation));
                    self.signature_domains
                        .entry(owner)
                        .or_default()
                        .push((phase, None));
                    continue;
                }
                let open_functions::Annotation::Known(ty) = annotation else {
                    unreachable!()
                };
                let ty = if parameter.ty.is_comptime() {
                    self.signature_parameter_domain(
                        owner,
                        ty,
                        sig.clause_constraints,
                        parameter.span,
                    )?
                } else {
                    ty
                };
                if is_contextual_quote
                    && (ty == p(P::Type)
                        || ty.is_comptime_callable()
                        || ty.is_normal_form_callable()
                        || matches!(ty, Term::Primitive(P::Integer | P::Float)))
                {
                    return Err(error(
                        parameter.span,
                        "contextual quote input must have a runtime value type",
                    ));
                }
                let parameter_type = Parameter {
                    sort: if parameter.ty.is_comptime() {
                        if ty == p(P::Type) {
                            Sort::Type
                        } else {
                            Sort::ComptimeValue
                        }
                    } else {
                        Sort::Runtime
                    },
                    ty,
                };
                // Ordinary inputs of a comptime function are available to
                // deferred signature computations without changing their sort.
                if sig.modifiers.is_comptime {
                    if parameter_type.sort == Sort::Runtime && parameter.ty.is_quote() {
                        self.input_facts.parameters.bind_runtime(
                            local(parameter.hir_id),
                            parameter_index,
                            &parameter_type.ty,
                        );
                        let inner = match &parameter_type.ty {
                            Term::Lift(inner) => (**inner).clone(),
                            other => other.clone(),
                        };
                        self.locals.insert(local(parameter.hir_id), inner);
                    } else {
                        self.locals
                            .insert(local(parameter.hir_id), parameter_type.ty.clone());
                    }
                }
                annotations.push((
                    parameter_type.sort,
                    open_functions::Annotation::Known(parameter_type.ty.clone()),
                ));
                self.signature_domains
                    .entry(owner)
                    .or_default()
                    .push((parameter_type.sort, Some(parameter_type.ty.clone())));
                self.input_facts.parameters.bind(
                    local(parameter.hir_id),
                    parameter_index,
                    parameter_type.sort,
                    &parameter_type.ty,
                );
                if parameters.len() == parameter_index {
                    parameters.push(parameter_type);
                }
            }
            if !annotations.is_empty() {
                let scope = vec![annotations.iter().map(|(sort, _)| *sort).collect()];
                let scoped = self.context.theory_in_scope(scope);
                let prev = std::mem::replace(&mut self.context, scoped);
                for assumption in prev.assumptions() {
                    self.context.assume(assumption.clone());
                }
            }
            self.assume_ready_signature_constraints(
                owner,
                sig.clause_constraints,
                &BTreeSet::new(),
                &mut assumed_constraints,
            )?;
            self.ready_signature_capabilities_entries(
                owner,
                &mut pending_capabilities,
                true,
                true,
            )?;
            let result_annotation = if let Some(ty) = sig.return_ty {
                self.signature_annotation(ty)?
            } else {
                open_functions::Annotation::Known(p(P::Void))
            };
            // A closed signature does not complete staged body inputs. Runtime
            // free functions also receive inputs through declaration clauses.
            // Comptime bodies already execute local constants per invocation;
            // receiver definitions retain their separate checking path.
            let has_bound_type_call = |ty: &Term| {
                ty.structural_terms().any(|term| {
                    matches!(
                        term,
                        Term::AssociatedTypeCall(call)
                            if call.call_arguments.iter().any(|arg| {
                                arg.check_scope(&[]).is_err()
                                    || nir::type_computations::has_rigid_parameters_bounded(
                                        arg,
                                        &mut 10_000,
                                    )
                                    .unwrap_or(true)
                            })
                    )
                })
            };
            let is_method =
                self.self_containers.contains_key(&owner) || self.self_types.contains_key(&owner);
            let result_has_bound_type_call = matches!(
                &result_annotation,
                open_functions::Annotation::Known(ty) if has_bound_type_call(ty)
            );
            let staged_body = !sig.modifiers.is_normal_form_head
                && (!is_method || matches!(item.kind, ItemKind::Fn(..)))
                && (result_has_bound_type_call
                    || (((parameters
                        .iter()
                        .any(|parameter| parameter.sort != Sort::Runtime)
                        || (!sig.modifiers.is_comptime
                            && !self.type_parameters[&owner].is_empty()))
                        && self.has_staged_body_work(owner)?)
                        || (sig.modifiers.is_comptime
                            && !self.type_parameters[&owner].is_empty()
                            && self.has_open_tuple_iteration(owner)?)));
            if result_annotation.needs_instance()
                || annotations
                    .iter()
                    .any(|(_, annotation)| annotation.needs_instance())
                || staged_body
            {
                let all_known = !result_annotation.needs_instance()
                    && annotations
                        .iter()
                        .all(|(_, annotation)| !annotation.needs_instance());
                self.register_open_function(
                    owner,
                    annotations,
                    result_annotation.clone(),
                    item.span,
                )?;
                if is_method && all_known {
                    let open_functions::Annotation::Known(result) = result_annotation else {
                        unreachable!()
                    };
                    self.signatures.insert(
                        owner,
                        Term::Function {
                            parameters,
                            result: Box::new(result),
                        },
                    );
                }
                return Ok(());
            }
            let open_functions::Annotation::Known(result) = result_annotation else {
                unreachable!()
            };
            let signatures = if matches!(item.kind, ItemKind::FnDeclaration(_))
                && !package
                    .owner_definition(owner)
                    .is_some_and(|def| package.has_pattern_fn_arms(def))
            {
                &mut self.interface_signatures
            } else {
                &mut self.signatures
            };
            signatures.insert(
                owner,
                Term::Function {
                    parameters,
                    result: Box::new(result),
                },
            );
            Ok(())
        })();
        let signature_pending =
            std::mem::replace(&mut self.pending_type_uses, saved_pending).unwrap();
        if checked.is_ok() {
            self.signature_type_uses.extend(signature_pending);
        }
        self.normal_input_prefixes.remove(&owner);
        self.signature_domains.remove(&owner);
        if checked.is_err() {
            self.lexical_input_plans.remove(&owner);
            self.pending_refinements
                .retain(|pending| pending.owner != owner);
            match saved_capabilities {
                Some(capabilities) => {
                    self.capabilities.insert(owner, capabilities);
                }
                None => {
                    self.capabilities.remove(&owner);
                }
            }
        }
        checked
    }

    fn optional_payload(&self, ty: &Term, span: Span) -> Result<Term, Error> {
        match self.type_identity_view(ty, span)? {
            Term::Optional(payload) => Ok(*payload),
            _ => Err(error(span, "optional operation requires an optional type")),
        }
    }

    fn variant_target(
        &mut self,
        callee: &Expr<'_>,
        expected: Option<&Term>,
    ) -> Result<Option<(Term, usize)>, Error> {
        let Some((ty, name)) = self.observed_enum_member_reference(callee, expected)? else {
            return Ok(None);
        };
        let Term::Nominal { declaration, .. } = &ty else {
            return Ok(None);
        };
        let Some(definition) = self.enums.get(declaration) else {
            return Ok(None);
        };
        let index = definition
            .variants
            .iter()
            .position(|variant| variant.name == name.as_str());
        match index {
            Some(index) => Ok(Some((ty, index))),
            None if definition.groups.contains(&name) => Err(error(
                callee.span,
                "enum group is a pattern set, not a constructible value",
            )),
            // A qualified enum member may be an inherent method. Keep symbol
            // construction diagnostics, but let ordinary member lookup decide.
            None if matches!(callee.kind, H::Projection(..)) => Ok(None),
            None => Err(error(callee.span, "unknown enum variant")),
        }
    }

    fn construct_named_variant(
        &mut self,
        expr: &Expr<'_>,
        ty: Term,
        index: usize,
        args: &[Arg<'_>],
        expected: Option<&Term>,
    ) -> Result<n::Expr, Error> {
        let Term::Nominal {
            declaration: id,
            arguments,
        } = &ty
        else {
            unreachable!()
        };
        let id = *id;
        let variant = self
            .instantiated_variants(&ty, expr.span)?
            .into_iter()
            .nth(index)
            .ok_or_else(|| error(expr.span, "enum variant index out of bounds"))?;
        let n::VariantShape::Named(names) = &variant.shape else {
            return Err(error(expr.span, "enum variant does not have named fields"));
        };
        let routed = variant_fields::named_inputs(names, args, expr.span)?;
        let mut supplied = vec![None; names.len()];
        let mut order = Vec::with_capacity(routed.len());
        for (slot, value) in routed {
            supplied[slot] = Some(self.expr(value, Some(&variant.fields[slot]))?);
            order.push(slot);
        }
        let owner = self.source_declarations.owner(id);
        let mut fields = Vec::with_capacity(names.len());
        for (slot, value) in supplied.into_iter().enumerate() {
            fields.push(if let Some(value) = value {
                value
            } else {
                let owner = owner.ok_or_else(|| {
                    error(
                        expr.span,
                        format!("missing required enum payload field {}", names[slot]),
                    )
                })?;
                let default = self.field_default(owner, Some(index), slot)?;
                let frames = self.call_input_frames();
                nominal_fields::metered(&mut self.required_steps, |fuel| {
                    default.instantiate_declaration_parameters_bounded(
                        &self.enums[&id].type_parameters,
                        &self.enums[&id].parameter_types,
                        arguments,
                        &frames,
                        fuel,
                    )
                })
                .map_err(|e| error(expr.span, e.to_string()))?
            });
        }
        let value = self.finish_variant_fields(expr.span, ty, id, index, fields, &order)?;
        if let Some(expected) = expected {
            self.require(&value.ty, expected, expr.span)?;
        }
        Ok(value)
    }

    /// Infer a contextual enum payload without publishing candidate-local holes.
    fn infer_contextual_variant(
        &mut self,
        expr: &Expr<'_>,
        id: nir::DeclarationId,
        name: &str,
        args: &[Arg<'_>],
        context: &crate::calls::InputContext,
    ) -> Result<n::Expr, Error> {
        let definition = self
            .enums
            .get(&id)
            .ok_or_else(|| error(expr.span, "variant requires an enum type"))?
            .clone();
        let index = definition
            .variants
            .iter()
            .position(|variant| variant.name == name)
            .ok_or_else(|| error(expr.span, format!("unknown enum variant {name}")))?;
        let variant = &definition.variants[index];
        let owner = self
            .source_declarations
            .owner(id)
            .ok_or_else(|| error(expr.span, "enum declaration owner is unavailable"))?;
        let binders = definition
            .parameter_binders()
            .map_err(|e| error(expr.span, e.to_string()))?;
        let mut open_binders = Vec::new();
        let mut supplied = Vec::new();
        for (slot, binder) in binders.iter().enumerate() {
            let domain = definition
                .parameter_types
                .get(slot)
                .cloned()
                .unwrap_or(p(P::Type));
            let domain = self.instantiate_input_types(
                &domain,
                &definition.type_parameters[..slot],
                &supplied,
                expr.span,
            )?;
            let sort = Sort::of_comptime_domain(&domain);
            let value = match context {
                crate::calls::InputContext::Nominal {
                    declaration,
                    arguments,
                } if *declaration == id => match arguments.get(slot) {
                    Some(crate::calls::InputContext::Known(value)) => Some(value),
                    _ => None,
                },
                crate::calls::InputContext::Known(Term::Nominal {
                    declaration,
                    arguments,
                }) if *declaration == id => arguments.get(slot),
                _ => None,
            }
            .filter(|value| value.sort() == sort);
            if let Some(value) = value {
                supplied.push(self.copy_alias_type(value, expr.span)?);
            } else {
                open_binders.push(nir::DeclarationParameter {
                    declaration: binder.declaration,
                    sort,
                });
                supplied.push(Term::Rigid {
                    declaration: binder.declaration,
                    sort,
                });
            }
        }
        let result = Term::Nominal {
            declaration: id,
            arguments: supplied.clone(),
        };
        let signature = Term::Function {
            parameters: variant
                .fields
                .iter()
                .map(|ty| {
                    Ok(Parameter {
                        sort: Sort::Runtime,
                        ty: self.instantiate_input_types(
                            ty,
                            &definition.type_parameters,
                            &supplied,
                            expr.span,
                        )?,
                    })
                })
                .collect::<Result<Vec<_>, Error>>()?,
            result: Box::new(
                result
                    .abstract_parameters(&[])
                    .map_err(|e| error(expr.span, e.to_string()))?,
            ),
        }
        .abstract_parameters(&open_binders)
        .map_err(|e| error(expr.span, e.to_string()))?;
        let scheme = crate::calls::Scheme {
            parameter_sorts: open_binders.iter().map(|binder| binder.sort).collect(),
            type_parameters: open_binders.len(),
            signature,
        };
        let mut inputs = vec![None; variant.fields.len()];
        let mut defaults = vec![None; variant.fields.len()];
        let mut explicit_order = Vec::with_capacity(args.len());
        match (&variant.shape, &expr.kind) {
            (n::VariantShape::Tuple, H::Application(..)) => {
                if args.iter().any(|arg| matches!(arg, Arg::Expand(_))) {
                    let mut checked = BTreeMap::new();
                    let mut prepared_packets = BTreeMap::new();
                    let candidate = self.infer_enum_spread_inputs(
                        &scheme,
                        variant.fields.len(),
                        args,
                        context,
                        expr.span,
                        &mut checked,
                        &mut prepared_packets,
                    )?;
                    let fields = (0..variant.fields.len())
                        .map(|slot| {
                            candidate
                                .parameter_input_context(slot)
                                .map_err(|e| call_inference_error(expr.span, e))
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    let mut widths = BTreeMap::new();
                    for (index, packet) in &prepared_packets {
                        if let Term::Tuple(fields) = self.structural_type(&packet.ty, expr.span)? {
                            widths.insert(*index, fields.len());
                        }
                    }
                    let packets = self
                        .spread_packet_layout_with_widths(args, &fields, expr.span, &widths)?
                        .into_iter()
                        .map(|fields| {
                            fields.map(|fields| match self.protocols.tuple {
                                Some(head) => crate::calls::InputContext::NormalTuple {
                                    head,
                                    fields,
                                    list_domain: self.bound_tuple_list_domain(),
                                },
                                None => crate::calls::InputContext::Tuple(fields),
                            })
                        })
                        .collect::<Vec<_>>();
                    return self.prepare_spreads_with_input(
                        expr,
                        args,
                        &packets,
                        checked,
                        prepared_packets,
                        |this, inputs| {
                            this.infer_contextual_variant(expr, id, name, inputs, context)
                        },
                    );
                }
                if args.len() != inputs.len() {
                    return Err(error(expr.span, "enum payload argument count mismatch"));
                }
                for (slot, arg) in args.iter().enumerate() {
                    let Arg::Positional(value) = arg else {
                        return Err(error(
                            expr.span,
                            "positional enum payload requires positional arguments",
                        ));
                    };
                    inputs[slot] = Some(*value);
                    explicit_order.push(slot);
                }
            }
            (n::VariantShape::Named(names), H::ExtendedApplication(..)) => {
                for (slot, value) in variant_fields::named_inputs(names, args, expr.span)? {
                    inputs[slot] = Some(value);
                    explicit_order.push(slot);
                }
                for (slot, input) in inputs.iter().enumerate() {
                    if input.is_none() {
                        defaults[slot] = Some(self.field_default(owner, Some(index), slot)?);
                    }
                }
            }
            _ => {
                return Err(error(
                    expr.span,
                    "enum construction syntax does not match the variant payload",
                ));
            }
        }
        let scope = self.call_inference_domains();
        let mut checked: Vec<Option<n::Expr>> = vec![None; inputs.len()];
        let instance = loop {
            let actual = checked
                .iter()
                .map(|value| value.as_ref().and_then(arguments::inference_type).cloned())
                .collect::<Vec<_>>();
            let mut candidate = scheme
                .infer_sparse_scoped_types(
                    &actual,
                    None,
                    &self.context,
                    crate::ptc::Budget::default(),
                    &scope,
                )
                .map_err(|e| call_inference_error(expr.span, e))?;
            candidate
                .constrain_result_context(context, crate::ptc::Budget::default())
                .map_err(|e| call_inference_error(expr.span, e))?;
            self.refine_call_views(&mut candidate, expr.span)?;
            if checked
                .iter()
                .zip(&inputs)
                .all(|(value, input)| value.is_some() || input.is_none())
            {
                break candidate
                    .finish()
                    .map_err(|e| call_inference_error(expr.span, e))?;
            }
            let mut progress = false;
            for defaults in [false, true] {
                if defaults && (!self.numeric_defaults || progress) {
                    break;
                }
                for &slot in &explicit_order {
                    let input = inputs[slot].expect("routed explicit variant payload");
                    if checked[slot].is_some() {
                        continue;
                    }
                    let input_context = candidate
                        .parameter_input_context(slot)
                        .map_err(|e| call_inference_error(input.span, e))?;
                    let expected = candidate
                        .parameter_type(slot)
                        .map_err(|e| call_inference_error(input.span, e))?;
                    checked[slot] = self.argument_attempt_with_input(
                        input,
                        expected.as_ref(),
                        None,
                        defaults,
                        Some(&input_context),
                    )?;
                    if checked[slot].is_some() {
                        progress = true;
                        // Rebuild constraints before another payload can default.
                        break;
                    }
                }
                if progress {
                    break;
                }
            }
            if !progress {
                return Err(context_error(
                    expr.span,
                    "enum payload inference needs more type information",
                ));
            }
        };
        let complete_arguments = supplied
            .iter()
            .map(|value| {
                value
                    .instantiate_parameters(&open_binders, &instance.type_arguments)
                    .map_err(|e| error(expr.span, e.to_string()))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        self.check_type_application(owner, &complete_arguments, expr.span)?;
        let variants = self.instantiated_variants(&instance.result, expr.span)?;
        let mut fields = Vec::with_capacity(checked.len());
        for (slot, (value, default)) in checked.into_iter().zip(defaults).enumerate() {
            let value = match value {
                Some(value) => value,
                None => {
                    let frames = self.call_input_frames();
                    nominal_fields::metered(&mut self.required_steps, |fuel| {
                        default
                            .expect("omitted payload has a checked default")
                            .instantiate_declaration_parameters_bounded(
                                &definition.type_parameters,
                                &definition.parameter_types,
                                &complete_arguments,
                                &frames,
                                fuel,
                            )
                    })
                    .map_err(|e| error(expr.span, e.to_string()))?
                }
            };
            self.require(&value.ty, &variants[index].fields[slot], expr.span)?;
            fields.push(value);
        }
        self.finish_variant_fields(
            expr.span,
            instance.result,
            id,
            index,
            fields,
            &explicit_order,
        )
    }

    fn construct_variant(
        &mut self,
        expr: &Expr<'_>,
        ty: Term,
        index: usize,
        args: &[Arg<'_>],
        expected: Option<&Term>,
    ) -> Result<n::Expr, Error> {
        let Term::Nominal { declaration, .. } = &ty else {
            unreachable!()
        };
        let declaration = *declaration;
        let variant = self
            .instantiated_variants(&ty, expr.span)?
            .into_iter()
            .nth(index)
            .ok_or_else(|| error(expr.span, "enum variant index out of bounds"))?;
        if variant.shape != n::VariantShape::Tuple {
            return Err(error(
                expr.span,
                "unit enum variant does not take arguments",
            ));
        }
        if args.iter().any(|arg| matches!(arg, Arg::Expand(_))) {
            let contexts = self.spread_packet_contexts(args, &variant.fields, expr.span)?;
            return self.prepare_spreads(expr, args, &contexts, |this, inputs, diverges| {
                this.construct_variant(expr, ty, index, inputs, expected.filter(|_| !diverges))
            });
        }
        if args.len() != variant.fields.len() {
            return Err(error(expr.span, "enum payload argument count mismatch"));
        }
        let mut fields = Vec::new();
        for (arg, ty) in args.iter().zip(&variant.fields) {
            let Arg::Positional(value) = arg else {
                return Err(error(
                    expr.span,
                    "positional enum payload requires positional arguments",
                ));
            };
            fields.push(self.expr(value, Some(ty))?);
        }
        let ty = if fields.iter().any(|field| is_never(&field.ty)) {
            p(P::Never)
        } else {
            ty
        };
        if let Some(expected) = expected {
            self.require(&ty, expected, expr.span)?;
        }
        Ok(n::Expr {
            ty,
            source: source(expr.span),
            kind: K::Variant {
                declaration,
                index,
                fields,
            },
        })
    }

    fn enum_variant(&mut self, ty: &Term, name: &str, span: Span) -> Result<n::Expr, Error> {
        let shape = self.structural_type(ty, span)?;
        let ty = &shape;
        let Term::Nominal { declaration, .. } = ty else {
            return Err(incompatible_context(
                span,
                "variant requires a nominal enum context",
            ));
        };
        self.validate_enum_payloads(ty, span)?;
        let definition = self
            .enums
            .get(declaration)
            .ok_or_else(|| error(span, "variant requires an enum type"))?;
        let index = definition
            .unit_variant_index(name, &mut self.required_steps)
            .map_err(|reason| error(span, reason.to_string()))?;
        Ok(n::Expr {
            ty: ty.clone(),
            source: source(span),
            kind: K::Variant {
                declaration: *declaration,
                index,
                fields: Vec::new(),
            },
        })
    }

    fn bound_tuple_metadata(&self) -> Option<nir::normal_forms::Head> {
        let identity = self.protocols.tuple?;
        let owner = self.source_declarations.owner(identity)?;
        self.normal_parameters.get(&owner)?;
        self.normal_form_head_metadata(owner)
    }

    fn bound_tuple_list_domain(&self) -> Option<Term> {
        let head = self.bound_tuple_metadata()?;
        let [parameter] = head.parameters.as_slice() else {
            return None;
        };
        self.is_type_list_type(&parameter.ty)
            .then(|| parameter.ty.clone())
    }

    fn bound_tuple_elements<'a>(&self, ty: &'a Term) -> Option<&'a [Term]> {
        if !matches!(ty, Term::NormalForm { head, sort: Sort::Type, .. } if Some(*head) == self.protocols.tuple)
        {
            return None;
        }
        self.bound_tuple_metadata()?.tuple_elements(ty)
    }

    fn structural_type(&self, ty: &Term, span: Span) -> Result<Term, Error> {
        let ty = self.type_identity_view(ty, span)?;
        if let Some(elements) = self.bound_tuple_elements(&ty) {
            return Ok(Term::Tuple(elements.to_vec()));
        }
        Ok(ty)
    }

    fn type_identity_view(&self, ty: &Term, span: Span) -> Result<Term, Error> {
        if self.bound_tuple_elements(ty).is_some() || self.context.is_builtin_normal_type(ty) {
            return Ok(ty.clone());
        }
        if !matches!(
            ty,
            Term::Bound { .. }
                | Term::AssociatedType { .. }
                | Term::Rigid { .. }
                | Term::NormalForm { .. }
                | Term::Hole { .. }
        ) {
            return Ok(ty.clone());
        }
        self.context
            .structural_view_with_heads_metered(ty, crate::ptc::Budget::default(), |head| {
                Some(head) == self.protocols.tuple
            })
            .0
            .map(|view| {
                let view = view.map(|(ty, _)| ty).unwrap_or_else(|| ty.clone());
                view
            })
            .map_err(|reason| {
                error(
                    span,
                    format!(
                        "structural type view remains unresolved for `{}`: {}",
                        self.fmt_term(ty),
                        Self::fmt_unknown_reason(&reason)
                    ),
                )
                .with_code(codes::UNRESOLVED_TYPE_EQUALITY)
            })
    }

    fn negated_pattern_domain(
        &self,
        ty: &Term,
        fuel: &mut usize,
        depth: usize,
        cache: &mut std::collections::HashMap<Term, bool>,
    ) -> Result<bool, String> {
        if depth >= 128 {
            return Err("negated pattern type depth exceeded".into());
        }
        *fuel = fuel
            .checked_sub(1)
            .ok_or("negated pattern type budget exhausted")?;
        let symbolic = matches!(
            ty,
            Term::Bound { .. }
                | Term::AssociatedType { .. }
                | Term::Rigid { .. }
                | Term::NormalForm { .. }
                | Term::Hole { .. }
        );
        if symbolic {
            crate::associated::charge_projection_copy(ty, fuel)?;
            if let Some(answer) = cache.get(ty) {
                return Ok(*answer);
            }
        }
        let original = ty;
        let exposed;
        let ty = if symbolic {
            let (view, used) = self.context.structural_view_with_heads_metered(
                ty,
                // The prover reserves its allowance. Leave budget for sibling
                // fields instead of letting the first generic field take all.
                crate::ptc::Budget {
                    steps: (*fuel / 2).min(10_000),
                    max_depth: 128,
                },
                |head| Some(head) == self.protocols.tuple,
            );
            *fuel = fuel.saturating_sub(used);
            let Some((view, _)) = view.map_err(|reason| {
                format!(
                    "negated pattern type view remains unresolved: {}",
                    Self::fmt_unknown_reason(&reason)
                )
            })?
            else {
                return Ok(false);
            };
            exposed = if let Some(elements) = self.bound_tuple_elements(&view) {
                crate::associated::charge_projection_copy(&view, fuel)?;
                Term::Tuple(elements.to_vec())
            } else {
                view
            };
            &exposed
        } else {
            ty
        };
        let answer = match ty {
            Term::Primitive(primitive) => {
                matches!(
                    primitive,
                    P::Void
                        | P::Bool
                        | P::Char
                        | P::Str
                        | P::Symbol
                        | P::Integer
                        | P::Float
                        | P::F32
                        | P::F64
                        | P::BitVec(_)
                ) || self.integer_layout(*primitive).is_some()
            }
            Term::Tuple(fields) => {
                for field in fields {
                    if !self.negated_pattern_domain(field, fuel, depth + 1, cache)? {
                        return Ok(false);
                    }
                }
                true
            }
            Term::Record(fields) => {
                for (_, field) in fields {
                    if !self.negated_pattern_domain(field, fuel, depth + 1, cache)? {
                        return Ok(false);
                    }
                }
                true
            }
            Term::ErrorResult { errors, result } => {
                for field in std::iter::once(result.as_ref()).chain(errors) {
                    if !self.negated_pattern_domain(field, fuel, depth + 1, cache)? {
                        return Ok(false);
                    }
                }
                true
            }
            Term::Nominal { declaration, .. } => {
                let variants = self.enums.get(declaration).map(|item| item.variants.len());
                for index in 0..variants.unwrap_or(1) {
                    let fields = nir::normal_forms::nominal_value_fields_with_collections_in(
                        ty,
                        variants.map(|_| index as u32),
                        fuel,
                        &|id, fuel| {
                            *fuel = fuel.checked_sub(1)?;
                            self.structs
                                .get(&id)
                                .map(nir::normal_forms::NominalValueDeclaration::Struct)
                                .or_else(|| {
                                    self.enums
                                        .get(&id)
                                        .map(nir::normal_forms::NominalValueDeclaration::Enum)
                                })
                        },
                        &|domain, fuel| self.collection_domain_budgeted(domain, fuel),
                        self.target,
                    )
                    .ok_or("negated nominal pattern layout is unresolved or budget exhausted")?;
                    for field in fields {
                        if !self.negated_pattern_domain(&field, fuel, depth + 1, cache)? {
                            return Ok(false);
                        }
                    }
                }
                // This admits observation syntax, not duplication or cleanup.
                // Resource-checked execution still acquires Copy evidence for
                // the candidate-local subject and every represented component.
                true
            }
            _ => false,
        };
        if symbolic {
            crate::associated::charge_projection_copy(original, fuel)?;
            cache.insert(original.clone(), answer);
        }
        Ok(answer)
    }

    pub(in crate::program) fn legacy_patterns_exhaustive(
        &self,
        patterns: &[&n::Pattern],
        ty: &Term,
    ) -> crate::coverage::Coverage {
        let splice_body = |callee: &n::Expr| -> Option<(&[n::LocalId], &n::Expr)> {
            let splice_id = self.protocols.splice?;
            let is_splice_owner = |owner: OwnerId| {
                self.checked_implementations.iter().any(|implementation| {
                    implementation.interface == Some(splice_id)
                        && implementation.methods.iter().any(|(_, body_id)| {
                            self.source_declarations.owner(*body_id) == Some(owner)
                        })
                }) || self.checked_traits.by_id(splice_id).is_some_and(|trait_def| {
                    trait_def.methods.iter().any(|method| {
                        method
                            .default
                            .and_then(|body_id| self.source_declarations.owner(body_id))
                            == Some(owner)
                    })
                })
            };
            match &callee.kind {
                K::Function(id)
                | K::FunctionInstance {
                    declaration: id, ..
                } => {
                    if let Some(function) = self.generated_functions.body(*id)
                        && (function.name == "<auto-splice>"
                            || self
                                .generated_functions
                                .instance_owner(*id)
                                .is_some_and(is_splice_owner))
                    {
                        return Some((&function.parameters, &function.body));
                    }
                    let owner = self.source_declarations.owner(*id)?;
                    if !is_splice_owner(owner) {
                        return None;
                    }
                    let function = self.checked_runtime_functions.get(&owner)?;
                    Some((&function.parameters, &function.body))
                }
                K::TraitMethod {
                    interface,
                    member,
                    subject,
                    ..
                } => {
                    if *interface != splice_id {
                        return None;
                    }
                    let resolution = self
                        .resolve_trait_capability(
                            &n::InterfaceInstance {
                                declaration: splice_id,
                                arguments: vec![],
                            },
                            subject,
                            crate::ptc::Budget::default(),
                        )
                        .ok()?;
                    let crate::implementation::Selection::Selected(impl_id) = resolution.selection
                    else {
                        return None;
                    };
                    let pos = *self.implementation_positions.get(&impl_id)?;
                    let implementation = self.checked_implementations.get(pos)?;
                    let method_name = self
                        .checked_traits
                        .iter()
                        .find(|t| t.declaration == *interface)
                        .and_then(|t| t.methods.iter().find(|m| m.declaration == *member))
                        .map(|m| m.name.as_str())?;
                    let (_, body_id) = implementation
                        .methods
                        .iter()
                        .find(|(method, _)| method == method_name)?;
                    let owner = self.source_declarations.owner(*body_id)?;
                    let function = self.checked_runtime_functions.get(&owner)?;
                    Some((&function.parameters, &function.body))
                }
                _ => None,
            }
        };
        crate::coverage::check_metered_with_collections_and_splice_in(
            &self.structs,
            &self.enums,
            ty,
            patterns,
            100_000,
            &self.context,
            self.bound_tuple_metadata().as_ref(),
            &|domain, fuel| self.collection_domain_budgeted(domain, fuel),
            self.target,
            Some(&splice_body),
        )
        .0
    }

    fn patterns_exhaustive(
        &self,
        patterns: &[&n::Pattern],
        ty: &Term,
    ) -> crate::coverage::Coverage {
        let legacy = self.legacy_patterns_exhaustive(patterns, ty);
        if legacy == crate::coverage::Coverage::Exhaustive {
            return legacy;
        }
        if let Some(outcome) = crate::automata::compile_match_plan(
            self,
            patterns,
            ty,
            n::SourceRange { start: 0, end: 0 },
        ) && outcome.plan.is_exhaustive
        {
            return crate::coverage::Coverage::Exhaustive;
        }
        legacy
    }

    fn pattern_exhaustive(&self, pattern: &n::Pattern, ty: &Term) -> bool {
        self.patterns_exhaustive(&[pattern], ty) == crate::coverage::Coverage::Exhaustive
    }

    fn construct(
        &mut self,
        expr: &Expr<'_>,
        callee: &Expr<'_>,
        args: &[Arg<'_>],
        expected: Option<&Term>,
    ) -> Result<n::Expr, Error> {
        let ty = self.type_expr(callee)?;
        self.with_constructor_inputs(callee, ty, expr.span, |this, ty| {
            this.construct_typed(expr, ty, args, expected)
        })
    }

    fn construct_typed(
        &mut self,
        expr: &Expr<'_>,
        ty: Term,
        args: &[Arg<'_>],
        expected: Option<&Term>,
    ) -> Result<n::Expr, Error> {
        self.ensure_nominal_type(&ty, expr.span)?;
        let Some((id, arguments)) = self.struct_layout_head(&ty) else {
            return Err(error(
                expr.span,
                "construction requires a supported struct type",
            ));
        };
        let declaration = *id;
        let frames = self.call_input_frames();
        let def = self
            .structs
            .get(id)
            .or_else(|| self.generator_layouts.as_ref()?.get(id))
            .ok_or_else(|| error(expr.span, "missing struct descriptor"))?;
        let (instantiated_fields, type_parameters, parameter_types) =
            nominal_fields::constructor_fields(def, arguments, &frames, &mut self.required_steps)
                .map_err(|e| error(expr.span, e.to_string()))?;
        let owner = self.source_declarations.owner(*id);
        let mut supplied = BTreeMap::new();
        for arg in args {
            let Arg::Named(name, value) = arg else {
                return Err(error(expr.span, "struct fields must be fully named"));
            };
            let index = instantiated_fields
                .iter()
                .position(|(field, _)| field == name.name.as_str())
                .ok_or_else(|| error(name.span, format!("unknown struct field {}", name.name)))?;
            if supplied.insert(index, *value).is_some() {
                return Err(error(name.span, "struct field supplied more than once"));
            }
        }
        let mut fields = Vec::new();
        for (index, (_, field_type)) in instantiated_fields.iter().enumerate() {
            fields.push(if let Some(value) = supplied.get(&index) {
                let field_type = self.callable_input_view(field_type, value.span)?;
                self.expr(value, Some(&field_type))?
            } else {
                let default = self.field_default(
                    owner.ok_or_else(|| {
                        error(
                            expr.span,
                            format!("missing struct field {}", instantiated_fields[index].0),
                        )
                    })?,
                    None,
                    index,
                )?;
                let frames = self.call_input_frames();
                nominal_fields::metered(&mut self.required_steps, |fuel| {
                    default.instantiate_declaration_parameters_bounded(
                        &type_parameters,
                        &parameter_types,
                        arguments,
                        &frames,
                        fuel,
                    )
                })
                .map_err(|e| error(expr.span, e.to_string()))?
            });
        }
        let actual = if fields.iter().any(|f| is_never(&f.ty)) {
            p(P::Never)
        } else {
            ty
        };
        if let Some(expected) = expected {
            self.require(&actual, expected, expr.span)?;
        }
        Ok(n::Expr {
            ty: actual,
            source: source(expr.span),
            kind: K::Record {
                declaration,
                fields,
            },
        })
    }

    fn check_struct_cycles(&self, range: world_cache::OwnerRange) -> Result<(), Error> {
        let tuple = self.bound_tuple_metadata();
        let mut representations = crate::representations::Checker::new(
            tuple.as_ref(),
            &self.structs,
            &self.enums,
            &self.newtypes,
        );
        let mut fuel = 100_000;
        for (owner, info) in self.package.owners() {
            if !range.contains(owner) || self.comptime_fn_local_owners.contains(&owner) {
                continue;
            }
            if matches!(
                &info.node.expect_item().kind,
                ItemKind::Struct(_) | ItemKind::Enum(_) | ItemKind::Newtype(..)
            ) {
                let mut arguments: Vec<_> = self
                    .declaration_binders(owner)
                    .into_iter()
                    .map(|parameter| Term::Rigid {
                        declaration: parameter.declaration,
                        sort: parameter.sort,
                    })
                    .collect();
                arguments.extend(
                    self.nominal_captures(owner, info.node.expect_item().span)?
                        .into_iter()
                        .map(|declaration| Term::Rigid {
                            declaration,
                            sort: self.input_binders(&[declaration])[0].sort,
                        }),
                );
                representations
                    .check(
                        &Term::Nominal {
                            declaration: declaration(self.package, &self.package_identities, owner),
                            arguments,
                        },
                        &mut fuel,
                    )
                    .map_err(|failure| error(info.node.expect_item().span, failure.to_string()))?;
            }
        }
        Ok(())
    }

    fn is_type_head(&self, expr: &Expr<'_>) -> bool {
        if self.associated_reference_is_type(expr) {
            return true;
        }
        match &expr.kind {
            H::RefinedType { .. }
            | H::DeliveredType(_)
            | H::RefinementSubject
            | H::EffectQualifiedType(..)
            | H::ErrorQualifiedType(..)
            | H::TypeOf(_)
            | H::Builtin(_)
            | H::TyType
            | H::TyVoid
            | H::TyNoReturn
            | H::TyPtr(_)
            | H::TyOptional(_)
            | H::TyTraitObject(_)
            | H::LiftType(_)
            | H::TyClosure(..)
            | H::TyFn(_)
            | H::TyComptimeFn(_)
            | H::TyNFFn(_)
            | H::TyModifiedFn(..)
            | H::TyFnArrow(..) => true,
            H::TySelf => {
                self.self_types.contains_key(&expr.hir_id.owner)
                    || self.self_containers.contains_key(&expr.hir_id.owner)
            }
            H::ResolvedClauseParam(_, id) => {
                let declaration = DeclarationId {
                    package: semantic_package(&self.package_identities, id.pkg),
                    local: id.index,
                };
                self.normal_default_bindings
                    .get(&declaration)
                    .map(|(_, ty)| ty.clone())
                    .or_else(|| {
                        self.definition_inputs
                            .get(&declaration)
                            .map(|value| value.ty.clone())
                    })
                    .or_else(|| self.trait_input_domain(declaration))
                    .or_else(|| {
                        self.normal_parameters
                            .values()
                            .flatten()
                            .find(|(id, _, _)| *id == declaration)
                            .map(|(_, _, ty)| ty.clone())
                    })
                    .is_none_or(|ty| ty == p(P::Type))
            }
            H::NFApplication(head, _) => {
                self.is_type_head(head)
                    || match head.kind {
                        H::ResolvedDef { def_id, .. } => {
                            self.package.definition_owner(def_id).is_some_and(|owner| {
                                self.constants
                                    .get(&owner)
                                    .is_some_and(|value| value.ty.is_normal_form_callable())
                                    || self.package.item(owner).is_some_and(|item| {
                                        match &item.kind {
                                            ItemKind::Fn(sig, _) => {
                                                sig.modifiers.is_normal_form_head
                                            }
                                            ItemKind::Const(annotation, _) => {
                                                function_types::normal_form_inputs(annotation)
                                                    .is_some()
                                            }
                                            _ => false,
                                        }
                                    })
                            })
                        }
                        H::ResolvedFnParam(_, id) | H::ResolvedLocal(_, id) => self
                            .locals
                            .get(&local(id))
                            .is_some_and(Term::is_normal_form_callable),
                        _ => false,
                    }
            }
            H::Projection(base, _) if self.is_type_head(base) => {
                let is_type = |id| {
                    self.package
                        .definition_owner(id)
                        .and_then(|owner| self.package.item(owner))
                        .is_some_and(|item| {
                            matches!(
                                item.kind,
                                ItemKind::Struct(_)
                                    | ItemKind::Enum(_)
                                    | ItemKind::Newtype(..)
                                    | ItemKind::TypeAlias(..)
                            )
                        })
                };
                if let Some(member) = self.package.member_projections.get(&expr.hir_id) {
                    is_type(*member)
                } else {
                    self.package
                        .deferred_member_projections
                        .get(&expr.hir_id)
                        .is_some_and(|members| {
                            !members.is_empty()
                                && members.iter().all(|(_, member)| is_type(*member))
                        })
                }
            }
            H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id) => self
                .local_def_capture(local(*id))
                .is_some_and(|(_, domain)| *domain == p(P::Type)),
            H::ResolvedDef { def_id, .. } => {
                self.package.definition_owner(*def_id).is_some_and(|owner| {
                    self.local_def_template_type(owner).is_some()
                        || self.package.item(owner).is_some_and(|item| {
                            matches!(
                                item.kind,
                                ItemKind::Struct(_)
                                    | ItemKind::Enum(_)
                                    | ItemKind::Newtype(..)
                                    | ItemKind::TypeAlias(..)
                            )
                        })
                })
            }
            _ => false,
        }
    }

    fn form_type_identity(&mut self, expr: &Expr<'_>) -> Result<Term, Error> {
        if let H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id) = &expr.kind
            && let Some((term, domain)) = self.local_def_capture(local(*id)).cloned()
        {
            if domain != p(P::Type) && term.sort() != Sort::Type {
                return Err(error(expr.span, "captured comptime value is not a Type"));
            }
            return Ok(term);
        }
        match &expr.kind {
            H::ResolvedLocal(_, id) if self.callable_type_inputs.contains_key(&local(*id)) => {
                let value = self
                    .callable_type_input_expression(expr, local(*id), Some(&p(P::Type)))?
                    .expect("active callable input");
                let K::TypeValue(ty) = value.kind else {
                    return Err(error(
                        expr.span,
                        "function type dependency requires an earlier explicit comptime Type parameter",
                    ));
                };
                Ok(ty)
            }
            H::ResolvedLocal(_, id)
                if self.input_facts.derived.contains(&local(*id))
                    && self.locals.get(&local(*id)) == Some(&p(P::Type))
                    && self.input_facts.types.contains_key(&local(*id)) =>
            {
                // A checked const field can have a complete Type identity even
                // when another field still depends on invocation-time inputs.
                let ty = &self.input_facts.types[&local(*id)];
                let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                let before = fuel;
                let charged = nir::type_computations::charge_term(ty, &mut fuel);
                self.required_steps -= (before - fuel) as u64;
                charged.map_err(|e| error(expr.span, e.to_string()))?;
                Ok(ty.clone())
            }
            H::ResolvedLocal(_, id)
                if !self.callable_type_inputs.contains_key(&local(*id))
                    && matches!(
                        self.generator_data.get(&local(*id)),
                        Some(Some(n::Expr {
                            kind: K::TypeValue(_),
                            ..
                        }))
                    ) =>
            {
                let Some(Some(n::Expr {
                    kind: K::TypeValue(ty),
                    ..
                })) = self.generator_data.get(&local(*id))
                else {
                    unreachable!()
                };
                let ty = ty.clone();
                let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                let before = fuel;
                let charged = nir::type_computations::charge_term(&ty, &mut fuel);
                self.required_steps -= (before - fuel) as u64;
                charged.map_err(|e| error(expr.span, e.to_string()))?;
                Ok(ty)
            }
            H::ResolvedFnParam(_, id) => {
                if let Some((symbol, domain)) = self.captured_staged_input(*id, expr.span)? {
                    if domain != p(P::Type) {
                        return Err(error(expr.span, "captured comptime value is not a Type"));
                    }
                    return Ok(symbol);
                }
                let binding = local(*id);
                let in_signature = self.signature_owner.is_some_and(|owner| {
                    owner == id.owner && self.active_signatures.contains(&owner)
                });
                self.input_facts
                    .type_identity(&binding)
                    .filter(|_| {
                        in_signature
                            || self.locals.contains_key(&binding)
                            || (self.checking_contract && self.signature_owner == Some(id.owner))
                    })
                    .cloned()
                    .ok_or_else(|| {
                        error(
                            expr.span,
                            "type annotation requires an earlier comptime Type parameter",
                        )
                    })
            }
            H::ErrorQualifiedType(errors, result) => match self.error_type_row(errors)? {
                error_handlers::ErrorTypeRow::Labels(labels) => {
                    Ok(Term::error_result(labels, self.type_expr(result)?))
                }
                error_handlers::ErrorTypeRow::Deferred(row) => {
                    Ok(Term::deferred_error_result(row, self.type_expr(result)?))
                }
            },
            H::EffectQualifiedType(effects, result) => {
                let operations = self.effect_row(effects, 0)?;
                Ok(Term::computation(operations, self.type_expr(result)?))
            }
            H::TySelf => {
                let ty = self.self_type(expr.hir_id.owner, expr.span)?;
                let identity = match &ty {
                    Term::Nominal { declaration, .. } | Term::Rigid { declaration, .. } => {
                        Some(*declaration)
                    }
                    _ => None,
                };
                if identity.is_some_and(|id| self.alias_value_bindings.contains_key(&id)) {
                    return Err(error(
                        expr.span,
                        "captured Self input is not yet available in this definition",
                    ));
                }
                if let Term::Rigid { declaration, .. } = &ty {
                    if let Some(value) = self.alias_substitution.shared(declaration).cloned() {
                        return self.copy_alias_type(&value, expr.span);
                    }
                }
                if !self.alias_substitution.is_empty() {
                    let parameters = self.input_binders(
                        &self.alias_substitution.keys().copied().collect::<Vec<_>>(),
                    );
                    let arguments: Vec<_> = self.alias_substitution.values().cloned().collect();
                    return ty
                        .instantiate_parameters(&parameters, &arguments)
                        .map_err(|e| error(expr.span, e.to_string()));
                }
                Ok(ty)
            }
            H::TypeOf(value) => {
                if matches!(
                    &value.kind,
                    H::Lit(hir::Lit {
                        kind: hir::LitKind::Integer(_),
                        ..
                    })
                ) {
                    return Ok(p(P::Integer));
                }
                if let H::Unary(UnOp::Neg, inner) = &value.kind {
                    if matches!(
                        &inner.kind,
                        H::Lit(hir::Lit {
                            kind: hir::LitKind::Integer(_),
                            ..
                        })
                    ) {
                        return Ok(p(P::Integer));
                    }
                }
                if matches!(
                    &value.kind,
                    H::Lit(hir::Lit {
                        kind: hir::LitKind::Float(_),
                        ..
                    })
                ) {
                    return Ok(p(P::Float));
                }
                if let H::Unary(UnOp::Neg, inner) = &value.kind {
                    if matches!(
                        &inner.kind,
                        H::Lit(hir::Lit {
                            kind: hir::LitKind::Float(_),
                            ..
                        })
                    ) {
                        return Ok(p(P::Float));
                    }
                }
                if let H::ResolvedFnParam(_, id) = &value.kind
                    && (self.checking_open_behavior || self.signature_owner == Some(id.owner))
                    && self.locals.get(&local(*id)).is_none()
                    && self
                        .package
                        .item(id.owner)
                        .is_some_and(|item| match &item.kind {
                            ItemKind::Fn(sig, _)
                            | ItemKind::Case(sig, _)
                            | ItemKind::FnDeclaration(sig) => {
                                sig.params.iter().any(|p| p.hir_id == *id)
                            }
                            _ => false,
                        })
                    && (self.open_functions.contains_key(&id.owner)
                        || self.signature_domains.contains_key(&id.owner))
                {
                    let key = local(*id);
                    let binder =
                        if let Some(binder) = self.definition_refinements.subjects.get(&key) {
                            *binder
                        } else {
                            let binder = self.fresh_type_binder(id.owner, expr.span)?;
                            self.definition_refinements.subjects.insert(key, binder);
                            binder
                        };
                    return Ok(Term::Rigid {
                        declaration: binder.declaration,
                        sort: binder.sort,
                    });
                }
                // Observing a type does not evaluate/capture the operand in
                // surrounding runtime closures. Closures inside the operand
                // still build their own capture types during checking.
                let captures = std::mem::take(&mut self.captures);
                let locals = self.locals.clone();
                let saved_control = std::mem::take(&mut self.control);
                // Preserve lexical loop visibility for the unevaluated operand.
                self.control.loops = saved_control.loops.clone();
                let observing = std::mem::replace(&mut self.observing_type, true);
                let in_required = std::mem::take(&mut self.in_required_comptime);
                let staged = std::mem::take(&mut self.in_staged_input);
                let checked = self.expr(value, None).map(|value| value.ty);
                self.in_staged_input = staged;
                self.in_required_comptime = in_required;
                self.observing_type = observing;
                self.captures = captures;
                self.locals = locals;
                self.control = saved_control;
                checked
            }
            H::TyClosure(context, body) => {
                let H::TyClosureEnvironment(bindings) = &context.kind else {
                    if let H::ResolvedClauseParam(_, id) = &context.kind {
                        let declaration = self.visible_clause_input(*id, context.span)?;
                        if self.trait_input_domain(declaration) == Some(Term::ClosureContextType) {
                            let context = self
                                .alias_substitution
                                .get(&declaration)
                                .cloned()
                                .unwrap_or(Term::Rigid {
                                    declaration,
                                    sort: Sort::ComptimeValue,
                                });
                            let signature = self.type_expr(body)?;
                            return Term::contextual_closure(context, signature)
                                .map_err(|e| error(expr.span, e.to_string()));
                        }
                    }
                    return Err(error(
                        context.span,
                        "open closure contexts require environment-parameter elaboration not yet implemented",
                    ));
                };
                let mut names = BTreeSet::new();
                let mut environment = Vec::new();
                for binding in *bindings {
                    if !names.insert(binding.name.name.as_str().to_owned()) {
                        return Err(error(
                            binding.name.span,
                            "duplicate closure environment binding",
                        ));
                    }
                    environment.push(self.type_expr(binding.ty)?);
                }
                let body = self.type_expr(body)?;
                let comptime_body = body.is_comptime_callable();
                for (binding, field_ty) in bindings.iter().zip(&environment) {
                    if let Some(value) = binding.value {
                        self.check_closure_environment_binding_value(
                            value,
                            Some(field_ty),
                            comptime_body,
                        )?;
                    }
                }
                if environment.is_empty() {
                    return Ok(body);
                }
                if matches!(body, Term::Closure { .. }) {
                    return Err(error(
                        expr.span,
                        "a type cannot have repeated nonempty closure qualification",
                    ));
                }
                if !matches!(
                    body,
                    Term::Function { .. }
                        | Term::ComptimeFunction(_)
                        | Term::UnsafeFunction(_)
                        | Term::PureFunction(_)
                        | Term::TraitObject { .. }
                ) {
                    return Err(error(
                        expr.span,
                        "non-callable closure-qualified bodies are not yet implemented",
                    ));
                }
                Ok(Term::Closure {
                    environment,
                    signature: Box::new(body),
                })
            }
            H::TyModifiedFn(modifiers, params) => {
                self.form_modified_callable_type(*modifiers, params, None, expr.span)
            }
            H::TyNFFn(params) | H::TyFn(params) | H::TyComptimeFn(params) => {
                self.form_callable_type(params, None, function_types::phase(&expr.kind), expr.span)
            }
            H::TyFnArrow(input, output) => {
                if let H::TyModifiedFn(modifiers, params) = &input.kind {
                    return self.form_modified_callable_type(
                        *modifiers,
                        params,
                        Some(output),
                        expr.span,
                    );
                }
                if let H::TyNFFn(params) | H::TyFn(params) | H::TyComptimeFn(params) = &input.kind {
                    return self.form_callable_type(
                        params,
                        Some(output),
                        function_types::phase(&input.kind),
                        expr.span,
                    );
                }

                let input = self.type_expr(input)?;
                if !matches!(input.callable_signature(), Term::Function { .. }) {
                    return Err(error(expr.span, "arrow input must be a function type"));
                }
                let output = self.type_expr(output)?;
                self.computed_callable_result(input, output, expr.span)
            }
            H::ResolvedClauseParam(_, id) => {
                let declaration = self.visible_clause_input(*id, expr.span)?;
                if let Some(value) = self.definition_input(declaration, expr.span)? {
                    let K::TypeValue(ty) = value.kind else {
                        return Err(error(
                            expr.span,
                            "definition value input cannot be used as a Type",
                        ));
                    };
                    return Ok(ty);
                }
                if let Some(domain) = self.trait_input_domain(declaration) {
                    let domain = self.substituted_trait_domain(&domain, expr.span)?;
                    if domain != p(P::Type) {
                        return Err(error(
                            expr.span,
                            "trait value parameter cannot be used as a Type",
                        ));
                    }
                }
                if let Some(binding) = self.alias_value_bindings.get(&declaration) {
                    if self.default_template_inputs.get(&declaration) == Some(binding) {
                        return Ok(Term::Rigid {
                            declaration,
                            sort: Sort::Type,
                        });
                    }
                    return Err(error(
                        expr.span,
                        "required comptime input is not yet available in this definition",
                    ));
                }
                if let Some(value) = self.alias_substitution.shared(&declaration).cloned() {
                    return self.copy_alias_type(&value, expr.span);
                }
                if self.type_parameters.contains_declaration(&declaration) {
                    Ok(Term::Rigid {
                        declaration,
                        sort: Sort::Type,
                    })
                } else {
                    Err(error(
                        expr.span,
                        "clause parameter is not an available Type parameter",
                    ))
                }
            }
            H::TyVoid => Ok(p(P::Void)),
            H::TyType => Ok(p(P::Type)),
            H::TyNoReturn => Ok(p(P::Never)),
            H::TyOptional(inner) => Ok(Term::Optional(Box::new(self.type_expr(inner)?))),
            H::TyTraitObject(trait_expr) => self.dyn_trait_type_term(trait_expr, expr.span),
            H::TyPtr(inner) => Ok(Term::Pointer(Box::new(self.type_expr(inner)?))),
            H::LiftType(inner) => Ok(Term::Lift(Box::new(self.type_expr(inner)?))),
            H::ReachabilityQualifiedType { inner, .. } => self.type_expr(inner),
            H::ContextualExprType(bindings, result) => {
                let mut seen = BTreeSet::new();
                let mut context = Vec::with_capacity(bindings.len());
                for entry in bindings {
                    let name = entry.name.name.to_string();
                    if !seen.insert(name.clone()) {
                        return Err(error(entry.name.span, "duplicate code context name"));
                    }
                    let ty = self.type_expr(entry.ty)?;
                    if ty == p(P::Type)
                        || ty.is_comptime_callable()
                        || matches!(ty, Term::NormalFormFunction(..))
                    {
                        return Err(error(
                            entry.name.span,
                            "quote contexts contain only runtime bindings",
                        ));
                    }
                    context.push((name, ty));
                }
                let result = self.contextual_code_result_type(result)?;
                if result == p(P::Type)
                    || result.is_comptime_callable()
                    || matches!(result, Term::NormalFormFunction(..))
                {
                    return Err(error(
                        expr.span,
                        "expression code must deliver a runtime result",
                    ));
                }
                Ok(Term::CodeExpr(Box::new(nir::CodeExprType {
                    context,
                    result,
                })))
            }
            H::ContextualPatternType(subject, bindings) => {
                let subject = self.type_expr(subject)?;
                let mut seen = BTreeSet::new();
                let mut context = Vec::with_capacity(bindings.len());
                for entry in bindings {
                    let name = entry.name.name.to_string();
                    if !seen.insert(name.clone()) {
                        return Err(error(entry.name.span, "duplicate code context name"));
                    }
                    let ty = self.type_expr(entry.ty)?;
                    if ty == p(P::Type)
                        || ty.is_comptime_callable()
                        || matches!(ty, Term::NormalFormFunction(..))
                    {
                        return Err(error(
                            entry.name.span,
                            "quote contexts contain only runtime bindings",
                        ));
                    }
                    context.push((name, ty));
                }
                Ok(Term::CodePattern(Box::new(nir::CodePatternType {
                    subject,
                    context,
                })))
            }
            H::Tuple(_) => Err(error(
                expr.span,
                "a parenthesized tuple is a value, not a type; use Tuple<...> to construct a tuple type",
            )),
            H::Unit => Err(error(
                expr.span,
                "() is a value, not a type; use void or Tuple<> as appropriate",
            )),
            H::Builtin(name) => {
                if name.as_str() == "BitVec" {
                    return Err(error(
                        expr.span,
                        "builtin BitVec is a type constructor and requires a width argument",
                    ));
                }
                let primitive = match name.as_str() {
                    "bool" => P::Bool,
                    "char" => P::Char,
                    "str" => P::Str,
                    "Symbol" => P::Symbol,
                    "Type" => P::Type,
                    "Object" => P::Object,
                    "Integer" => P::Integer,
                    "Float" => P::Float,
                    "void" => P::Void,
                    "NoReturn" => P::Never,
                    "Continuation" => P::Continuation,
                    "MemoryView" => P::MemoryView,
                    "MemoryEffect" => P::MemoryEffect,
                    "i8" => P::I8,
                    "i16" => P::I16,
                    "i32" => P::I32,
                    "i64" => P::I64,
                    "i128" => P::I128,
                    "u8" => P::U8,
                    "u16" => P::U16,
                    "u32" => P::U32,
                    "u64" => P::U64,
                    "u128" => P::U128,
                    "isize" => P::Isize,
                    "usize" => P::Usize,
                    "f16" => P::F16,
                    "bf16" => P::Bf16,
                    "f32" => P::F32,
                    "f64" => P::F64,
                    _ => return Err(error(expr.span, format!("unsupported builtin type {name}"))),
                };
                Ok(p(primitive))
            }
            _ => Err(error(
                expr.span,
                "type expression requires comptime elaboration not yet implemented",
            )),
        }
    }

    /// Elaborate the result type of a first-class contextual code type
    /// `< ctx |- R >`, allowing gradual `Any` inside error, effect, optional,
    /// or bare result positions (e.g. `< input: str |- !ParseErr Any >`).
    fn contextual_code_result_type(&mut self, expr: &Expr<'_>) -> Result<Term, Error> {
        match &expr.kind {
            H::ErrorQualifiedType(errors, result) => match self.error_type_row(errors)? {
                error_handlers::ErrorTypeRow::Labels(labels) => {
                    Ok(Term::error_result(labels, self.contextual_code_result_type(result)?))
                }
                error_handlers::ErrorTypeRow::Deferred(row) => Ok(Term::deferred_error_result(
                    row,
                    self.contextual_code_result_type(result)?,
                )),
            },
            H::EffectQualifiedType(effects, result) => {
                let operations = self.effect_row(effects, 0)?;
                Ok(Term::computation(
                    operations,
                    self.contextual_code_result_type(result)?,
                ))
            }
            H::TyOptional(inner) => Ok(Term::Optional(Box::new(
                self.contextual_code_result_type(inner)?,
            ))),
            H::ReachabilityQualifiedType { inner, .. } => self.contextual_code_result_type(inner),
            _ => match self.completed_type(expr)? {
                type_data::CompletedType::Description(n::DescriptionLiteral::Any) => {
                    Ok(Term::AnyType)
                }
                other => other.identity(expr.span),
            },
        }
    }

    fn type_predicate(&mut self, expr: &Expr<'_>) -> Result<n::TypePredicate, Error> {
        enum Work<'a, 'hir> {
            Expr(&'a Expr<'hir>, usize),
            Not,
            Binary(bool),
        }
        let budget = crate::ptc::Budget::default();
        let mut fuel = budget.steps;
        let mut pending = vec![Work::Expr(expr, 0)];
        let mut values = Vec::new();
        while let Some(work) = pending.pop() {
            match work {
                Work::Expr(expr, depth) => {
                    if depth >= budget.max_depth {
                        return Err(error(
                            expr.span,
                            "type proposition elaboration depth exhausted",
                        ));
                    }
                    fuel = fuel.checked_sub(1).ok_or_else(|| {
                        error(expr.span, "type proposition elaboration budget exhausted")
                    })?;
                    match &expr.kind {
                        H::Unary(UnOp::Not, value) => {
                            pending.push(Work::Not);
                            pending.push(Work::Expr(value, depth + 1));
                        }
                        H::Binary(op @ (BinOp::And | BinOp::Or), left, right) => {
                            pending.push(Work::Binary(*op == BinOp::And));
                            pending.push(Work::Expr(right, depth + 1));
                            pending.push(Work::Expr(left, depth + 1));
                        }
                        H::Binary(BinOp::Implies, left, right) => {
                            pending.push(Work::Binary(false));
                            pending.push(Work::Expr(right, depth + 1));
                            pending.push(Work::Not);
                            pending.push(Work::Expr(left, depth + 1));
                        }
                        _ => values.push(self.type_predicate_atom(expr)?),
                    }
                }
                Work::Not => {
                    let value = values.pop().expect("checked proposition operand");
                    values.push(n::TypePredicate::Not(Box::new(value)));
                }
                Work::Binary(and) => {
                    let right = values.pop().expect("checked right proposition");
                    let left = values.pop().expect("checked left proposition");
                    let parts = vec![left, right];
                    values.push(if and {
                        n::TypePredicate::And(parts)
                    } else {
                        n::TypePredicate::Or(parts)
                    });
                }
            }
        }
        Ok(values.pop().expect("checked proposition root"))
    }

    fn type_predicate_atom(&mut self, expr: &Expr<'_>) -> Result<n::TypePredicate, Error> {
        if let Some(arg) = self.type_predicate_not_sized_call(expr)? {
            let operand = self.type_expr(arg)?;
            self.check_not_sized_operand(&operand, arg.span)?;
            return Ok(n::TypePredicate::NotSized(operand));
        }
        if let Some((kind, arg)) = self.type_predicate_kind_call(expr)? {
            let operand = self.type_expr(arg)?;
            return Ok(n::TypePredicate::Kind(operand, kind));
        }
        if let Some((qualifier, arg)) = self.type_predicate_qualifier_call(expr)? {
            let operand = self.type_expr(arg)?;
            return Ok(n::TypePredicate::Qualified(operand, qualifier));
        }
        if let Some((lhs, rhs)) = self.type_predicate_eq_call(expr)? {
            let left = self.type_expr(lhs)?;
            let right = self.type_expr(rhs)?;
            return Ok(n::TypePredicate::Equal(left, right));
        }
        if let Some((subject, field)) = self.type_predicate_has_field_call(expr)? {
            let subject = self.type_expr(subject)?;
            let field = self.symbol_type_term(field)?;
            return Ok(n::TypePredicate::HasField { subject, field });
        }
        if let Some(predicate) = self.ptc_integer_comparison(expr) {
            return Ok(predicate);
        }
        match &expr.kind {
            H::TraitBound(subject, bound) => {
                let subject = self.type_expr(subject)?;
                let atoms = self
                    .parent_interfaces_for(bound, &subject)?
                    .into_iter()
                    .map(|interface| {
                        n::TypePredicate::Trait(n::TraitRequirement {
                            interface: interface.declaration,
                            interface_arguments: interface.arguments,
                            subject: subject.clone(),
                        })
                    })
                    .collect();
                Ok(n::TypePredicate::And(atoms))
            }
            H::Lit(hir::Lit {
                kind: hir::LitKind::Bool(value),
                ..
            }) => Ok(n::TypePredicate::Bool(*value)),
            H::Binary(op @ (BinOp::Eq | BinOp::Ne), a, b) => {
                let operand_error = |mut failure: Error| {
                    // Retain the failing inner span and resumability flag. A
                    // malformed type application is not a program predicate,
                    // and must not lose its concrete formation diagnostic.
                    failure.message = format!(
                        "requires type operand could not be elaborated: {}; program specifications are not handled by PTC",
                        failure.message
                    );
                    failure
                };
                let left = self.type_expr(a).map_err(operand_error)?;
                let right = self.type_expr(b).map_err(operand_error)?;
                let equality = n::TypePredicate::Equal(left, right);
                Ok(if *op == BinOp::Ne {
                    n::TypePredicate::Not(Box::new(equality))
                } else {
                    equality
                })
            }
            _ => Err(error(
                expr.span,
                "requires is not a supported type proposition; program specifications are not handled by PTC",
            )),
        }
    }

    pub(super) fn assume_ready_signature_constraints(
        &mut self,
        owner: OwnerId,
        clauses: &[hir::clause::ClauseConstraint<'_>],
        blocked_declarations: &BTreeSet<DeclarationId>,
        assumed: &mut BTreeSet<usize>,
    ) -> Result<(), Error> {
        loop {
            let mut progressed = false;
            let mut deferred_error = None;
            for (index, clause) in clauses.iter().enumerate() {
                if assumed.contains(&index) {
                    continue;
                }
                let hir::clause::ClauseConstraintKind::Requires(value) = clause.kind else {
                    continue;
                };
                if self.program_requirement(value)? {
                    continue;
                }
                let mut atoms = Vec::new();
                required::signature_capability_atoms(value, &mut atoms, 0)?;
                if !atoms.is_empty() {
                    continue;
                }
                let inputs = self.source_expression_inputs(owner, value)?;
                let has_parameter_scope = !self.context.scope().is_empty();
                if !self.checking_contract
                    && inputs.declarations.is_empty()
                    && !(has_parameter_scope && !inputs.locals.is_empty())
                {
                    continue;
                }
                // `self.context` can only assume bound ordinary-parameter facts
                // once its De Bruijn parameter frame has been pushed into scope.
                let has_bound = |term: &Term| {
                    term.structural_terms()
                        .any(|inner| matches!(inner, Term::Bound { .. }))
                };
                let ready = inputs
                    .declarations
                    .iter()
                    .all(|id| !blocked_declarations.contains(id))
                    && inputs.locals.iter().all(|id| {
                        if has_parameter_scope
                            && self.input_facts.parameters.entry_identity(id).is_some()
                        {
                            true
                        } else {
                            self.input_facts.parameters.entry_identity(id).is_none()
                                && (self
                                    .input_facts
                                    .types
                                    .get(id)
                                    .is_some_and(|term| !has_bound(term))
                                    || self
                                        .input_facts
                                        .values
                                        .get(id)
                                        .is_some_and(|(term, _)| !has_bound(term))
                                    || (self.locals.contains_key(id)
                                        && !self.input_facts.types.contains_key(id)
                                        && !self.input_facts.values.contains_key(id)))
                        }
                    });
                if !ready {
                    continue;
                }
                match self.type_predicate(value) {
                    Ok(predicate) => {
                        self.context
                            .assume(crate::ptc::Formula::from_predicate(&predicate));
                        assumed.insert(index);
                        progressed = true;
                    }
                    Err(err) => {
                        if deferred_error.is_none() {
                            deferred_error = Some(err);
                        }
                    }
                }
            }
            if !progressed {
                if blocked_declarations.is_empty()
                    && let Some(err) = deferred_error
                {
                    return Err(err);
                }
                break;
            }
        }
        Ok(())
    }

    fn nominal_context(&self) -> crate::ptc::Context {
        let mut context = self.declared_theory.clone();
        for declaration in &self.code_packet_nominals {
            context.admit_nominal_kind(*declaration, nir::NominalKind::Enum);
        }
        // A recursive check may refer to an enclosing head whose telescope
        // has been formed but whose signature has not yet been published.
        for &owner in &self.active_signatures {
            if let Some((head, role)) = self.normal_head_contract(owner) {
                context.admit_normal_form_head(head, role);
            }
        }
        context
    }

    fn definition_context(&self, owner: OwnerId) -> crate::ptc::Context {
        let scope = self
            .signatures
            .get(&owner)
            .or_else(|| self.interface_signatures.get(&owner))
            .and_then(|signature| match signature.callable_signature() {
                Term::Function { parameters, .. } if !parameters.is_empty() => {
                    Some(vec![parameters.iter().map(|p| p.sort).collect()])
                }
                _ => None,
            })
            .or_else(|| {
                self.open_functions
                    .get(&owner)
                    .map(|definition| vec![definition.input_sorts()])
            })
            .unwrap_or_default();
        self.definition_context_in_scope(owner, scope)
    }

    fn definition_context_in_scope(
        &self,
        owner: OwnerId,
        scope: Vec<Vec<Sort>>,
    ) -> crate::ptc::Context {
        let base = self.binder_context(owner);
        let mut context = base.theory_in_scope(scope);
        for assumption in base.assumptions() {
            context.assume(assumption.clone());
        }
        for capability in self.capabilities.get(&owner).into_iter().flatten() {
            if std::iter::once(&capability.subject)
                .chain(&capability.interface_arguments)
                .any(|ty| {
                    ty.substitution_parameters()
                        .is_ok_and(|slots| !slots.is_empty())
                })
            {
                context.assume(crate::ptc::Formula::from_predicate(
                    &n::TypePredicate::Trait(capability.clone()),
                ));
            }
        }
        if let Some(equations) = self.associated_definition_equations.get(&declaration(
            self.package,
            &self.package_identities,
            owner,
        )) {
            for (projection, value) in equations {
                context.assume(crate::ptc::Formula::equal(
                    projection.clone(),
                    value.clone(),
                ));
            }
        }
        if let Some(requirements) = self.requirements.get(&owner) {
            for requirement in requirements {
                context.assume(crate::ptc::Formula::from_predicate(requirement));
            }
        }
        context
    }

    fn binder_assumptions(&self, owner: OwnerId) -> Vec<n::TraitRequirement> {
        let mut assumptions = self.capabilities.get(&owner).cloned().unwrap_or_default();
        if let Some(parent) = self.self_containers.get(&owner) {
            for requirement in self.capabilities.get(parent).into_iter().flatten() {
                if !assumptions.contains(requirement) {
                    assumptions.push(requirement.clone());
                }
            }
        }
        let interface = self
            .self_containers
            .get(&owner)
            .and_then(|&parent| {
                self.checked_traits.by_id(declaration(
                    self.package,
                    &self.package_identities,
                    parent,
                ))
            })
            .or_else(|| {
                self.checked_traits.member_interface(declaration(
                    self.package,
                    &self.package_identities,
                    owner,
                ))
            });
        if let Some(interface) = interface {
            assumptions.push(n::TraitRequirement {
                subject: Term::Rigid {
                    declaration: interface.self_parameter,
                    sort: Sort::Type,
                },
                interface: interface.declaration,
                interface_arguments: interface
                    .type_parameters
                    .iter()
                    .map(|id| Term::Rigid {
                        declaration: *id,
                        sort: self
                            .trait_input_domain(*id)
                            .as_ref()
                            .map_or(Sort::Type, Sort::of_comptime_domain),
                    })
                    .collect(),
            });
        }
        assumptions
    }

    fn has_binder_assumptions(&self, owner: OwnerId) -> bool {
        if self
            .capabilities
            .get(&owner)
            .is_some_and(|caps| !caps.is_empty())
        {
            return true;
        }
        if let Some(&parent) = self.self_containers.get(&owner) {
            if self
                .capabilities
                .get(&parent)
                .is_some_and(|caps| !caps.is_empty())
            {
                return true;
            }
            if self
                .checked_traits
                .by_id(declaration(self.package, &self.package_identities, parent))
                .is_some()
            {
                return true;
            }
        }
        self.checked_traits
            .member_interface(declaration(self.package, &self.package_identities, owner))
            .is_some()
    }

    fn definition_requirements_eq(&self, owner: OwnerId, expected: &[n::TypePredicate]) -> bool {
        if !self.has_binder_assumptions(owner) {
            return self.requirements.get(&owner).map_or(&[][..], Vec::as_slice) == expected;
        }
        self.definition_requirements(owner).as_slice() == expected
    }

    // Carry the same type premises used to check the body into owned NIR.
    // Program verification must recover scalar domains without guessing from
    // the body's chosen operations or relying on the transient checker state.
    fn definition_requirements(&self, owner: OwnerId) -> Vec<n::TypePredicate> {
        let mut requirements = self.requirements.get(&owner).cloned().unwrap_or_default();
        if !self.has_binder_assumptions(owner) {
            return requirements;
        }
        for requirement in crate::capabilities::subject_requirements_with_layouts(
            &self.checked_traits,
            &self.binder_assumptions(owner),
            crate::ptc::Budget::default(),
            self.implementation_index.parameter_domains(),
            Some(self.implementation_index.nominal_layouts()),
        ) {
            if !requirements.contains(&requirement) {
                requirements.push(requirement);
            }
        }
        requirements
    }

    fn binder_context(&self, owner: OwnerId) -> crate::ptc::Context {
        let mut context = self.nominal_context();
        if !self.has_binder_assumptions(owner) {
            return context;
        }
        for requirement in crate::capabilities::subject_requirements_with_layouts(
            &self.checked_traits,
            &self.binder_assumptions(owner),
            crate::ptc::Budget::default(),
            self.implementation_index.parameter_domains(),
            Some(self.implementation_index.nominal_layouts()),
        ) {
            context.assume(crate::ptc::Formula::from_predicate(&requirement));
        }
        context
    }

    fn check_type_application(
        &mut self,
        owner: OwnerId,
        arguments: &[Term],
        span: Span,
    ) -> Result<(), Error> {
        self.check_formation_application(owner, FormationInputs::ready(arguments), span)
    }

    pub(super) fn deferring_signature_ordinary_requirements(&self) -> bool {
        self.pending_type_uses.is_some()
            && !self.checking_contract
            && self
                .signature_owner
                .is_some_and(|owner| self.active_signatures.contains(&owner))
    }

    fn check_formation_application(
        &mut self,
        owner: OwnerId,
        mut arguments: FormationInputs,
        span: Span,
    ) -> Result<(), Error> {
        if !self.alias_substitution.is_empty() {
            arguments.environment = self.alias_substitution.clone();
            for parameter in &self.type_parameters[&owner] {
                arguments.environment.remove(parameter);
            }
        }
        if let Some(pending) = &mut self.pending_type_uses {
            let scope = self.signature_owner.and_then(|owner| {
                self.alias_scopes
                    .get(&owner)
                    .copied()
                    .unwrap_or(Some(owner))
            });
            pending.push((scope, !self.checking_contract, owner, arguments, span));
            Ok(())
        } else {
            self.check_formation_requirements(owner, &arguments, span)?;
            self.validate_bit_packed_type_application(owner, &arguments.terms, span)
        }
    }

    fn capability_argument_view(&self, term: &Term, span: Span) -> Result<Term, Error> {
        if term.sort() == Sort::Type {
            self.callable_input_view(term, span)
        } else {
            // Interface indices such as LiteralInto's Symbol are values, not
            // Type expressions. Preserve their identity and lexical binders.
            normal::clone_known_term(term, &mut comptime_runtime::Budget::default())
                .ok_or_else(|| error(span, "capability argument view budget exhausted"))
        }
    }

    fn requirement_type_view(
        &self,
        input: &n::TypePredicate,
        span: Span,
        fuel: &mut usize,
        depth: usize,
    ) -> Result<n::TypePredicate, Error> {
        use n::TypePredicate as Q;
        if depth >= 64 {
            return Err(error(span, "associated requirement view depth exhausted"));
        }
        *fuel = fuel
            .checked_sub(1)
            .ok_or_else(|| error(span, "associated requirement view budget exhausted"))?;
        Ok(match input {
            Q::Bool(value) => Q::Bool(*value),
            Q::Trait(requirement) => Q::Trait(n::TraitRequirement {
                interface: requirement.interface,
                subject: self.callable_input_view(&requirement.subject, span)?,
                interface_arguments: requirement
                    .interface_arguments
                    .iter()
                    .map(|term| self.capability_argument_view(term, span))
                    .collect::<Result<_, _>>()?,
            }),
            Q::Equal(a, b) => Q::Equal(
                self.callable_input_view(a, span)?,
                self.callable_input_view(b, span)?,
            ),
            Q::IntLe(a, b) => Q::IntLe(a.clone(), b.clone()),
            Q::Kind(ty, kind) => Q::Kind(self.callable_input_view(ty, span)?, *kind),
            Q::NotSized(ty) => Q::NotSized(self.callable_input_view(ty, span)?),
            Q::InUniverse(ty, universe) => {
                Q::InUniverse(self.callable_input_view(ty, span)?, *universe)
            }
            Q::Qualified(ty, qualifier) => {
                Q::Qualified(self.callable_input_view(ty, span)?, *qualifier)
            }
            Q::HasSlot { subject, slot } => Q::HasSlot {
                subject: self.callable_input_view(subject, span)?,
                slot: slot.clone(),
            },
            Q::HasField { subject, field } => Q::HasField {
                subject: self.callable_input_view(subject, span)?,
                field: self.callable_input_view(field, span)?,
            },
            Q::Matches {
                domain,
                subject,
                pattern,
            } => {
                fn view_pattern(
                    checker: &Checker<'_, '_>,
                    pattern: &nir::MatchPattern,
                    span: Span,
                    fuel: &mut usize,
                    depth: usize,
                ) -> Result<nir::MatchPattern, Error> {
                    if depth >= 64 {
                        return Err(error(span, "associated requirement view depth exhausted"));
                    }
                    *fuel = fuel.checked_sub(1).ok_or_else(|| {
                        error(span, "associated requirement view budget exhausted")
                    })?;
                    Ok(match pattern {
                        nir::MatchPattern::Wild => nir::MatchPattern::Wild,
                        nir::MatchPattern::Head(decl) => nir::MatchPattern::Head(*decl),
                        nir::MatchPattern::Exact(term) => {
                            nir::MatchPattern::Exact(checker.capability_argument_view(term, span)?)
                        }
                        nir::MatchPattern::Tuple(items) => nir::MatchPattern::Tuple(
                            items
                                .iter()
                                .map(|item| view_pattern(checker, item, span, fuel, depth + 1))
                                .collect::<Result<_, _>>()?,
                        ),
                        nir::MatchPattern::Or(items) => nir::MatchPattern::Or(
                            items
                                .iter()
                                .map(|item| view_pattern(checker, item, span, fuel, depth + 1))
                                .collect::<Result<_, _>>()?,
                        ),
                    })
                }
                Q::Matches {
                    domain: *domain,
                    subject: self.capability_argument_view(subject, span)?,
                    pattern: view_pattern(self, pattern, span, fuel, depth + 1)?,
                }
            }
            Q::Compatible {
                domain,
                left,
                right,
            } => Q::Compatible {
                domain: *domain,
                left: self.capability_argument_view(left, span)?,
                right: self.capability_argument_view(right, span)?,
            },
            Q::Subtype { sub, sup } => Q::Subtype {
                sub: self.callable_input_view(sub, span)?,
                sup: self.callable_input_view(sup, span)?,
            },
            Q::BvUnsignedLe { left, right, width } => Q::BvUnsignedLe {
                left: self.capability_argument_view(left, span)?,
                right: self.capability_argument_view(right, span)?,
                width: *width,
            },
            Q::BvSignedLe { left, right, width } => Q::BvSignedLe {
                left: self.capability_argument_view(left, span)?,
                right: self.capability_argument_view(right, span)?,
                width: *width,
            },
            Q::HasHeadShape { subject, head } => Q::HasHeadShape {
                subject: self.callable_input_view(subject, span)?,
                head: *head,
            },
            Q::IntCongruent {
                term,
                remainder,
                modulus,
            } => Q::IntCongruent {
                term: term.clone(),
                remainder: *remainder,
                modulus: *modulus,
            },
            Q::RowContains { kind, row, label } => Q::RowContains {
                kind: *kind,
                row: self.callable_input_view(row, span)?,
                label: match label {
                    nir::RowLabel::Error(ty) => {
                        nir::RowLabel::Error(self.callable_input_view(ty, span)?)
                    }
                    nir::RowLabel::Effect(op) => nir::RowLabel::Effect(nir::effects::Operation {
                        declaration: op.declaration,
                        arguments: op
                            .arguments
                            .iter()
                            .map(|term| self.capability_argument_view(term, span))
                            .collect::<Result<_, _>>()?,
                    }),
                },
            },
            Q::RowSubset { kind, left, right } => Q::RowSubset {
                kind: *kind,
                left: self.callable_input_view(left, span)?,
                right: self.callable_input_view(right, span)?,
            },
            Q::RowDisjoint { kind, left, right } => Q::RowDisjoint {
                kind: *kind,
                left: self.callable_input_view(left, span)?,
                right: self.callable_input_view(right, span)?,
            },
            Q::PredicateCall {
                definition,
                arguments,
            } => Q::PredicateCall {
                definition: *definition,
                arguments: arguments
                    .iter()
                    .map(|term| self.capability_argument_view(term, span))
                    .collect::<Result<_, _>>()?,
            },
            Q::Not(inner) => Q::Not(Box::new(self.requirement_type_view(
                inner,
                span,
                fuel,
                depth + 1,
            )?)),
            Q::And(items) | Q::Or(items) => {
                let values = items
                    .iter()
                    .map(|item| self.requirement_type_view(item, span, fuel, depth + 1))
                    .collect::<Result<_, _>>()?;
                if matches!(input, Q::And(_)) {
                    Q::And(values)
                } else {
                    Q::Or(values)
                }
            }
        })
    }

    fn check_requirements(
        &self,
        owner: OwnerId,
        arguments: &[Term],
        span: Span,
    ) -> Result<(), Error> {
        self.check_formation_requirements(owner, &FormationInputs::ready(arguments), span)
    }

    fn check_formation_requirements(
        &self,
        owner: OwnerId,
        inputs: &FormationInputs,
        span: Span,
    ) -> Result<(), Error> {
        let _t = crate::timings::detail("body.check_formation");
        let arguments = &inputs.terms;
        let requirements = self
            .requirements
            .get(&owner)
            .ok_or_else(|| error(span, "function requirements await definition elaboration"))?;
        let is_normal = self.normal_parameters.contains_key(&owner);
        if requirements.is_empty() && !is_normal {
            return self.check_capabilities_in_environment(
                owner,
                arguments,
                &inputs.environment,
                &inputs.deferred,
                span,
            );
        }
        // A normal head has a mixed Type/value telescope. Its capability
        // indices must use the same complete substitution as other predicates.
        let normal_capabilities: Vec<_> = if is_normal {
            self.capabilities
                .get(&owner)
                .into_iter()
                .flatten()
                .cloned()
                .map(n::TypePredicate::Trait)
                .collect()
        } else {
            Vec::new()
        };
        let mut work: Vec<_> = requirements
            .iter()
            .chain(&normal_capabilities)
            .rev()
            .collect();
        let mut cached_substitution: Option<nir::DeclarationSubstitution> = None;
        while let Some(requirement) = work.pop() {
            if let n::TypePredicate::And(parts) = requirement {
                work.extend(parts.iter().rev());
                continue;
            }
            let terms = required::requirement_terms(requirement, span)?;
            if terms.iter().any(|ty| {
                ty.substitution_parameters()
                    .is_ok_and(|slots| !slots.is_empty())
            }) {
                let sorts = if let Some(definition) = self.open_functions.get(&owner) {
                    definition.input_sorts()
                } else {
                    let signature = self
                        .signatures
                        .get(&owner)
                        .or_else(|| self.interface_signatures.get(&owner))
                        .ok_or_else(|| {
                            error(span, "ordinary type requirement needs a function signature")
                        })?;
                    let Term::Function { parameters, .. } = signature.callable_signature() else {
                        return Err(error(
                            span,
                            "ordinary type requirement needs a function signature",
                        ));
                    };
                    parameters.iter().map(|p| p.sort).collect()
                };
                let frames = vec![sorts];
                for ty in terms {
                    ty.check_scope(&frames)
                        .map_err(|e| error(span, e.to_string()))?;
                }
                // Retained in the declaration; discharge after ordinary input preparation.
                continue;
            }
            if inputs
                .deferred
                .iter()
                .any(|input| requirement.mentions_rigid(*input))
            {
                // The stable head contract is retained in NIR and checked after
                // the constructor evaluates these inputs, before a value escapes.
                continue;
            }
            // Interface formation has no implementation subject yet. Its
            // Self-dependent obligations are checked on each implementation.
            if matches!(
                self.package.item(owner).map(|item| &item.kind),
                Some(ItemKind::Trait(_))
            ) && requirement.mentions_rigid(declaration(
                self.package,
                &self.package_identities,
                owner,
            )) {
                continue;
            }
            let requirement =
                self.instantiate_formation_environment(requirement, &inputs.environment, span)?;
            let substitution = match cached_substitution.as_ref() {
                Some(sub) => sub,
                None => {
                    let declarations: Vec<_> =
                        if let Some(parameters) = self.normal_parameters.get(&owner) {
                            parameters.iter().map(|(id, _, _)| *id).collect()
                        } else {
                            self.declaration_binders(owner)
                                .iter()
                                .map(|p| p.declaration)
                                .collect()
                        };
                    let domains: Vec<_> = declarations
                        .iter()
                        .map(|id| self.trait_input_domain(*id).unwrap_or_else(|| p(P::Type)))
                        .collect();
                    let sub = nir::DeclarationSubstitution::new(
                        &declarations,
                        &domains,
                        arguments,
                        self.context.scope(),
                    )
                    .map_err(|e| error(span, e.to_string()))?;
                    cached_substitution.insert(sub)
                }
            };
            let instantiated = substitution
                .instantiate_predicate(&requirement)
                .map_err(|e| error(span, e.to_string()))?;
            self.establish_type_requirement(&instantiated, span)?;
        }
        if let Some(parameters) = self.normal_parameters.get(&owner) {
            if parameters.len() != arguments.len() {
                return Err(error(span, "normal-form contract argument count mismatch"));
            }
            Ok(())
        } else {
            self.check_capabilities_in_environment(
                owner,
                arguments,
                &inputs.environment,
                &inputs.deferred,
                span,
            )
        }
    }

    // Shared discharge path for completed type prerequisites. Program
    // predicates never enter this PTC/implementation-world boundary.
    fn establish_type_requirement(
        &self,
        instantiated: &n::TypePredicate,
        span: Span,
    ) -> Result<(), Error> {
        let mut outcome = self.context.prove(
            crate::ptc::Formula::from_predicate(instantiated),
            crate::ptc::Budget::default(),
        );
        if self.in_unselected_inline
            && !self.unselected_prior_negations.is_empty()
            && !matches!(outcome, crate::ptc::Outcome::Entailed(_))
        {
            let mut dead_ctx = self.context.clone();
            for neg in &self.unselected_prior_negations {
                dead_ctx.assume(neg.clone());
            }
            let dead_outcome = dead_ctx.prove(
                crate::ptc::Formula::from_predicate(instantiated),
                crate::ptc::Budget::default(),
            );
            if matches!(dead_outcome, crate::ptc::Outcome::Entailed(_)) {
                outcome = dead_outcome;
            }
        }
        if self.interfaces_ready
            && matches!(
                outcome,
                crate::ptc::Outcome::Unknown { .. } | crate::ptc::Outcome::NotEntailed(_)
            )
        {
            let viewed = self.requirement_type_view(instantiated, span, &mut 10_000, 0)?;
            let assumptions = self.capability_assumptions();
            outcome = crate::capabilities::World {
                index: &self.implementation_index,
                implementations: &self.checked_implementations,
                traits: &self.checked_traits,
                assumptions: &assumptions,
                context: &self.context,
            }
            .check_predicate(&viewed, crate::ptc::Budget::default())
            .map_err(|message| error(span, message))?;
        }
        match outcome {
            crate::ptc::Outcome::Entailed(_) => {}
            crate::ptc::Outcome::NotEntailed(_) => {
                let pred = self.fmt_predicate(instantiated);
                let is_trait = matches!(instantiated, n::TypePredicate::Trait(_));
                return Err(error(
                    span,
                    format!(
                        "type requirement is not satisfied{}: `{pred}`",
                        if is_trait { " (trait bound)" } else { "" }
                    ),
                )
                .with_code(if is_trait {
                    codes::TRAIT_BOUND_UNSATISFIED
                } else {
                    codes::TYPE_REQUIREMENT_UNSATISFIED
                })
                .with_primary_label(format!(
                    "{} `{pred}` is not satisfied",
                    if is_trait {
                        "trait bound"
                    } else {
                        "type requirement"
                    }
                )));
            }
            crate::ptc::Outcome::Unknown { reason, .. } => {
                let pred = self.fmt_predicate(instantiated);
                let is_trait = matches!(instantiated, n::TypePredicate::Trait(_));
                return Err(error(
                    span,
                    format!(
                        "type requirement remains unresolved{}: `{pred}`",
                        if is_trait { " (trait bound)" } else { "" }
                    ),
                )
                .with_code(codes::TYPE_REQUIREMENT_UNRESOLVED)
                .with_primary_label(format!("could not prove `{pred}`"))
                .with_note(source(span), Self::fmt_unknown_reason(&reason)));
            }
            crate::ptc::Outcome::IllFormed(reason) => {
                return Err(error(span, format!("invalid type requirement: {reason}"))
                    .with_code(codes::ILL_FORMED_TYPE));
            }
        }
        Ok(())
    }

    /// Equality observations keep caller telescope slots in their original scope.
    fn scoped_equality_operands(
        &self,
        actual: &Term,
        expected: &Term,
        span: Span,
    ) -> Result<(Term, Term), Error> {
        // PTC receives well-scoped type propositions. Preserve the enclosing
        // telescope instead of submitting its body as a free bound variable.
        let scoped = |ty: &Term| -> Result<Term, Error> {
            let parameters = self.call_inference_scope();
            if parameters.is_empty() {
                return Ok(ty.clone());
            }
            Ok(Term::Function {
                parameters,
                result: Box::new(ty.clone()),
            })
        };
        let has_inputs = !actual
            .substitution_parameters()
            .map_err(|e| error(span, e.to_string()))?
            .is_empty()
            || !expected
                .substitution_parameters()
                .map_err(|e| error(span, e.to_string()))?
                .is_empty();
        let frames = self.call_input_frames();
        Ok(if has_inputs && self.context.scope() != frames.as_slice() {
            (scoped(actual)?, scoped(expected)?)
        } else {
            (actual.clone(), expected.clone())
        })
    }

    fn widened_pure_callable(&self, actual: &Term, expected: &Term, span: Span) -> Option<Term> {
        let widened = strip_pure_callable_qualifier(actual)?;
        if self.require_type_identity(actual, expected, span).is_ok() {
            return None;
        }
        self.require_type_identity(&widened, expected, span)
            .is_ok()
            .then_some(widened)
    }

    fn require(&self, actual: &Term, expected: &Term, span: Span) -> Result<(), Error> {
        // Diverging control flow is admissible at a result position; this does
        // not assert the false type equation Never = expected.
        if is_never(actual) {
            return Ok(());
        }
        match self.require_type_identity(actual, expected, span) {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Some(widened) = strip_pure_callable_qualifier(actual)
                    && self.require_type_identity(&widened, expected, span).is_ok()
                {
                    return Ok(());
                }
                Err(err)
            }
        }
    }

    fn require_type_identity(
        &self,
        actual: &Term,
        expected: &Term,
        span: Span,
    ) -> Result<(), Error> {
        use crate::ptc::{Budget, Formula, Outcome};
        let (left, right) = self.scoped_equality_operands(actual, expected, span)?;
        let mut outcome = self.context.prove(
            Formula::equal(left.clone(), right.clone()),
            Budget::default(),
        );
        if self.in_unselected_inline
            && !self.unselected_prior_negations.is_empty()
            && !matches!(outcome, Outcome::Entailed(_))
        {
            let mut dead_ctx = self.context.clone();
            for fact in &self.unselected_prior_negations {
                dead_ctx.assume(fact.clone());
            }
            let dead_outcome = dead_ctx.prove(
                Formula::equal(left.clone(), right.clone()),
                Budget::default(),
            );
            if matches!(dead_outcome, Outcome::Entailed(_)) {
                outcome = dead_outcome;
            }
        }
        if self.interfaces_ready
            && matches!(outcome, Outcome::Unknown { .. } | Outcome::NotEntailed(_))
        {
            // PTC knows type equations, but does not select implementation
            // initializers. Resolve concrete associated projections in the
            // admitted world before retrying; given views remain abstract and
            // normal-form heads retain their identity.
            let left = self.callable_input_view(&left, span)?;
            let right = self.callable_input_view(&right, span)?;
            outcome = self
                .context
                .prove(Formula::equal(left, right), Budget::default());
        }
        match outcome {
            Outcome::Entailed(_) => Ok(()),
            Outcome::NotEntailed(_) => {
                let expected_fmt = self.fmt_term(expected);
                let actual_fmt = self.fmt_term(actual);
                let mut err = error(
                    span,
                    format!("type mismatch: expected `{expected_fmt}`, found `{actual_fmt}`"),
                )
                .with_code(codes::TYPE_MISMATCH)
                .with_primary_label(format!("expected `{expected_fmt}`, found `{actual_fmt}`"));
                if let Some(note) = self.rigid_param_note(actual) {
                    err.notes.push(note);
                }
                if actual != expected
                    && let Some(note) = self.rigid_param_note(expected)
                {
                    err.notes.push(note);
                }
                Err(err)
            }
            Outcome::Unknown { reason, .. } => {
                let expected_fmt = self.fmt_term(expected);
                let actual_fmt = self.fmt_term(actual);
                let mut err = error(
                    span,
                    format!(
                        "unresolved type equality: expected `{expected_fmt}`, found `{actual_fmt}`"
                    ),
                )
                .with_code(codes::UNRESOLVED_TYPE_EQUALITY)
                .with_primary_label(format!("expected `{expected_fmt}`, found `{actual_fmt}`"))
                .with_note(source(span), Self::fmt_unknown_reason(&reason));
                if let Some(note) = self.rigid_param_note(actual) {
                    err.notes.push(note);
                }
                if actual != expected
                    && let Some(note) = self.rigid_param_note(expected)
                {
                    err.notes.push(note);
                }
                Err(err)
            }
            Outcome::IllFormed(reason) => {
                Err(error(span, format!("ill-formed type equality: {reason}"))
                    .with_code(codes::ILL_FORMED_TYPE))
            }
        }
    }

    fn block(&mut self, block: &hir::Block<'_>, expected: Option<&Term>) -> Result<n::Expr, Error> {
        self.block_context(block, expected, None)
    }

    fn block_context(
        &mut self,
        block: &hir::Block<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        self.block_context_with_input(block, expected, partial, None)
    }

    fn block_context_with_input(
        &mut self,
        block: &hir::Block<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
        input_context: Option<&crate::calls::InputContext>,
    ) -> Result<n::Expr, Error> {
        self.check_ordinary_block_region(
            block,
            block_regions::OrdinaryTail {
                expected,
                partial,
                input: input_context,
            },
        )
    }

    fn has_comptime_value_receiver(&self, owner: Option<OwnerId>) -> bool {
        owner
            .and_then(|owner| self.package.item(owner))
            .is_some_and(|item| {
                matches!(&item.kind, ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig)
                if sig.modifiers.is_comptime && !sig.modifiers.is_normal_form_head
                    && sig.params.first().is_some_and(|param|
                        matches!(param.ty.kind, TyParamKind::Itself { is_ref: false })))
            })
    }

    /// Receiver transport follows declaration syntax, including explicit UFCS.
    /// An ordinary first parameter remains a value even when named similarly.
    fn comptime_receiver_arguments(
        &mut self,
        owner: Option<OwnerId>,
        arguments: &mut [n::CallArgument],
    ) {
        if !self.has_comptime_value_receiver(owner) {
            return;
        }
        for argument in arguments {
            if argument.parameter == 0 && !argument.is_default {
                self.restore_spread_receiver(&mut argument.value);
                argument.passing = if matches!(argument.value.kind, K::Local(id) if self.immutable.contains(&id))
                {
                    n::ArgumentPassing::ComptimeReferenceNoRebind
                } else {
                    n::ArgumentPassing::ComptimeReference
                };
            }
        }
    }

    fn callable_type(&self, owner: OwnerId, signature: Term) -> Term {
        let comptime = self.package.item(owner).is_some_and(|item| {
            matches!(&item.kind, ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig)
                if sig.modifiers.is_comptime && !sig.modifiers.is_normal_form_head)
        });
        let is_unsafe = self.package.item(owner).is_some_and(|item| {
            matches!(&item.kind, ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig)
                if sig.modifiers.is_unsafe)
        });
        let is_pure = self.package.item(owner).is_some_and(|item| {
            matches!(&item.kind, ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig)
                if (sig.modifiers.is_pure || self.inherited_pure_methods.contains(&owner))
                    && !sig.modifiers.is_unsafe
                    && !sig.modifiers.is_normal_form_head)
        });
        signature
            .with_comptime_phase(comptime)
            .with_unsafe_call_requirement(is_unsafe)
            .with_pure_qualifier(is_pure)
    }

    fn function_instance(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
        arguments: Vec<Term>,
        callable_target: Option<&Term>,
        allow_optional: bool,
    ) -> Result<n::Expr, Error> {
        self.ensure_signature(owner, expr.span)?;
        let parameters = self.type_parameters.get(&owner).ok_or_else(|| {
            error(
                expr.span,
                "explicit instantiation requires a generic function",
            )
        })?;
        if parameters.is_empty() {
            return Err(error(
                expr.span,
                "explicit instantiation requires a generic function",
            ));
        }
        if !allow_optional {
            if self
                .trait_domains(owner)?
                .iter()
                .any(|domain| matches!(domain, Term::Lift(_)))
            {
                return Err(error(
                    expr.span,
                    "functions with quote runtime dependencies cannot be taken as bare function values",
                ));
            }
            if let Some(
                ItemKind::Fn(signature, _)
                | ItemKind::Case(signature, _)
                | ItemKind::FnDeclaration(signature),
            ) = self.package.item(owner).map(|item| &item.kind)
            {
                arguments::require_function_value_parameters(signature.params, expr.span)?;
            }
        }
        if !allow_optional && self.open_value_needs_instance(owner) {
            return self.open_function_value(expr, owner, &arguments, callable_target);
        }
        let scope = self.call_inference_domains();
        let frames = if scope.is_empty() {
            vec![]
        } else {
            vec![scope.iter().map(|p| p.0).collect()]
        };
        let template = self
            .declared_signature(owner)
            .map(|sig| sig.into_owned())
            .ok_or_else(|| error(expr.span, "declaration is not a supported callable"))?;
        let parameters = self
            .declaration_binders(owner)
            .iter()
            .map(|p| p.declaration)
            .collect::<Vec<_>>();
        let ty = self.instantiate_input_types_in_scope(
            &template,
            &parameters,
            &arguments,
            &frames,
            expr.span,
        )?;
        let ty = self.callable_type(owner, ty);
        self.check_type_application(owner, &arguments, expr.span)?;
        Ok(n::Expr {
            ty,
            source: source(expr.span),
            kind: K::FunctionInstance {
                declaration: declaration(self.package, &self.package_identities, owner),
                arguments,
            },
        })
    }

    fn contextual_function_instance(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        let fixed = self.lexical_function_arguments(owner, expr.span)?;
        self.contextual_function_instance_with_fixed(expr, owner, fixed, expected, partial)
    }

    fn contextual_function_instance_with_fixed(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
        fixed: Vec<Term>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        self.contextual_function_instance_with_fixed_view(
            expr, owner, fixed, expected, partial, None,
        )
    }

    fn contextual_function_instance_with_fixed_view(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
        fixed: Vec<Term>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
        view: Option<&n::Expr>,
    ) -> Result<n::Expr, Error> {
        self.ensure_signature(owner, expr.span)?;
        if self
            .trait_domains(owner)?
            .iter()
            .any(|domain| matches!(domain, Term::Lift(_)))
        {
            return Err(error(
                expr.span,
                "functions with quote runtime dependencies cannot be taken as bare function values",
            ));
        }
        let (generic_parameters, template, pending_defaults) =
            self.function_type_plan(owner, &fixed, expr.span)?;
        if generic_parameters.is_empty() {
            let pending_open = self.open_value_needs_instance(owner);
            let value = self.function_instance(expr, owner, template, expected, !pending_open)?;
            return self.callable_value_view(value, expected, expr.span);
        }
        let (original, known_parameters, known_result) =
            match self.declared_signature(owner).map(|sig| sig.into_owned()) {
                Some(signature) => (signature, None, true),
                None => {
                    let (signature, known, result) =
                        self.open_callable_inference_shape(owner).ok_or_else(|| {
                            error(expr.span, "declaration is not a supported callable")
                        })?;
                    (signature, Some(known), result)
                }
            };
        let expected_shape = expected
            .map(|ty| self.structural_type(ty, expr.span))
            .transpose()?;
        // A complete function type owns a parameter frame. Remove it before
        // comparing components in the caller's scope; partial callable contexts
        // already contain caller-relative components. Substitution also rejects
        // dependencies on the removed frame rather than capturing caller slots.
        let (mut actual, mut result) = match (
            expected_shape.as_ref().map(Term::callable_signature),
            partial,
        ) {
            (Some(Term::Function { parameters, result }), _) => (
                parameters
                    .iter()
                    .map(|p| p.ty.substitute(&[]).map(Some))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| error(expr.span, e.to_string()))?,
                Some(
                    result
                        .substitute(&[])
                        .map_err(|e| error(expr.span, e.to_string()))?,
                ),
            ),
            (None, Some(context)) => (context.parameters.clone(), context.result.clone()),
            _ => {
                return Err(context_error(
                    expr.span,
                    "generic function value requires instantiation through a call or function type context",
                ));
            }
        };
        if let Some(known) = known_parameters {
            for (actual, known) in actual.iter_mut().zip(known) {
                if !known {
                    *actual = None;
                }
            }
            if !known_result {
                result = None;
            }
        }
        if let Some(partial) = partial {
            let phase_type = self.callable_type(owner, original.clone());
            if phase_type.is_comptime_callable() != partial.comptime {
                return Err(error(
                    expr.span,
                    "function context requires a different execution phase",
                ));
            }
        }
        let all_parameters = &self.type_parameters[&owner];
        if fixed.len() > all_parameters.len() {
            return Err(error(
                expr.span,
                "too many fixed generic function arguments",
            ));
        }

        let signature =
            self.instantiate_input_types(&original, all_parameters, &template, expr.span)?;
        // Refine stable components after method-local binders enter inference.
        let scheme = crate::calls::Scheme {
            parameter_sorts: self
                .input_binders(&generic_parameters)
                .iter()
                .map(|p| p.sort)
                .collect(),
            type_parameters: generic_parameters.len(),
            signature: signature
                .abstract_parameters(&self.input_binders(&generic_parameters))
                .map_err(|e| error(expr.span, e.to_string()))?,
        };
        let scope = self.call_inference_domains();
        let mut candidate = scheme
            .infer_sparse_scoped_types(
                &actual,
                result.as_ref(),
                &self.context,
                crate::ptc::Budget::default(),
                &scope,
            )
            .map_err(|e| call_inference_error(expr.span, e))?;
        self.refine_call_views(&mut candidate, expr.span)?;
        if !self.settle_function_defaults(
            owner,
            &generic_parameters,
            &template,
            &pending_defaults,
            &mut BTreeMap::new(),
            &mut candidate,
            expr.span,
        )? {
            return Err(context_error(
                expr.span,
                "function type defaults are waiting for inferred inputs",
            ));
        }
        let instance = candidate.finish().map_err(|e| {
            let message = format!("generic function context inference failed: {e}");
            Error {
                message,
                ..call_inference_error(expr.span, e)
            }
        })?;
        let arguments = template
            .iter()
            .map(|ty| {
                self.instantiate_input_types(
                    ty,
                    &generic_parameters,
                    &instance.type_arguments,
                    expr.span,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let value = self.function_instance(expr, owner, arguments, expected, false)?;
        if view.is_some() {
            Ok(value)
        } else {
            self.callable_value_view(value, expected, expr.span)
        }
    }

    // Staged availability is checked separately from required execution.
    // Carry only the phase context here; do not eagerly invoke deferred inputs.
    fn with_staged_input<R>(&mut self, staged: bool, check: impl FnOnce(&mut Self) -> R) -> R {
        let saved = self.in_staged_input;
        self.in_staged_input |= staged;
        let result = check(self);
        self.in_staged_input = saved;
        result
    }

    /// Check an input transactionally. Only a complete expression publishes
    /// captures, return observations and local state. Immutable declaration
    /// tables are shared; they are not copied for speculative input checking.
    fn argument_attempt(
        &mut self,
        input: &Expr<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<Option<n::Expr>, Error> {
        self.argument_attempt_with_defaults(input, expected, partial, false)
    }

    fn argument_attempt_with_defaults(
        &mut self,
        input: &Expr<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
        allow_defaults: bool,
    ) -> Result<Option<n::Expr>, Error> {
        self.argument_attempt_with_input(input, expected, partial, allow_defaults, None)
    }

    fn wrap_inferred_optional(&self, value: n::Expr, span: Span) -> n::Expr {
        n::Expr {
            source: source(span),
            ty: Term::Optional(Box::new(value.ty.clone())),
            kind: K::OptionalPresent(Box::new(value)),
        }
    }

    fn input_context_expression(
        &mut self,
        input: &Expr<'_>,
        context: &crate::calls::InputContext,
    ) -> Result<n::Expr, Error> {
        use crate::calls::InputContext as C;
        if let C::Optional(payload_context) = context {
            let source =
                self.tag_input(input, delivery::PayloadTarget::Context(payload_context))?;
            if !matches!(
                source,
                delivery::TagInput::Whole | delivery::TagInput::Receiver
            ) {
                if source == delivery::TagInput::Probe
                    && let Some(mut value) = self.argument_attempt(input, None, None)?
                {
                    if is_never(&value.ty) {
                        return Ok(value);
                    }
                    // Preserve existing layers first. Only add outer layers required
                    // by the context; the enclosing candidate checks leaf constraints.
                    let mut depth = 0;
                    let mut cursor = context;
                    while let C::Optional(inner) = cursor {
                        depth += 1;
                        if depth > 128 {
                            return Err(error(input.span, "optional context depth exhausted"));
                        }
                        cursor = inner;
                    }
                    let mut ty = value.ty.clone();
                    let mut present = 0;
                    while present < depth {
                        let Ok(inner) = self.optional_payload(&ty, input.span) else {
                            break;
                        };
                        present += 1;
                        ty = inner;
                    }
                    for _ in present..depth {
                        value = self.wrap_inferred_optional(value, input.span);
                    }
                    return Ok(value);
                }
                let value = self.input_context_expression(input, payload_context)?;
                if is_never(&value.ty) {
                    return Ok(value);
                }
                return Ok(self.wrap_inferred_optional(value, input.span));
            }
        }
        let checked = match (context, &input.kind) {
            (
                C::Nominal { declaration, .. },
                H::Application(callee, args) | H::ExtendedApplication(callee, args),
            ) if enum_groups::symbol_path(callee).is_some() => {
                let name = enum_groups::symbol_path(callee).unwrap();
                self.infer_contextual_variant(input, *declaration, name.as_str(), args, context)
            }
            (
                C::Optional(_)
                | C::Tuple(_)
                | C::NormalTuple { .. }
                | C::Record(_)
                | C::Nominal { .. },
                H::Application(..) | H::ExtendedApplication(..) | H::EffectRequest(_),
            )
            | (
                C::Callable(_),
                H::Application(..) | H::ExtendedApplication(..) | H::EffectRequest(_),
            ) => {
                let saved = self
                    .structural_result_context
                    .replace((input.hir_id, context.clone()));
                let result = self.expr(input, None);
                self.structural_result_context = saved;
                result
            }
            (C::Known(ty), _) => self.expr(input, Some(ty)),
            (C::Callable(callable), _) => self.expr_context(input, None, Some(callable)),
            (
                C::Optional(_)
                | C::Tuple(_)
                | C::NormalTuple { .. }
                | C::Record(_)
                | C::Nominal { .. }
                | C::ErrorResult { .. },
                H::Match(..),
            ) => self.check_ordinary_match_region(input, None, None, Some(context)),
            (
                C::Optional(_)
                | C::Tuple(_)
                | C::NormalTuple { .. }
                | C::Record(_)
                | C::Nominal { .. }
                | C::ErrorResult { .. },
                H::When(_),
            ) => self.check_ordinary_when_region(input, None, None, Some(context)),
            (
                C::Optional(_)
                | C::Tuple(_)
                | C::NormalTuple { .. }
                | C::Record(_)
                | C::Nominal { .. }
                | C::ErrorResult { .. },
                H::Block(block),
            ) => {
                let saved = self.comptime_callee_result;
                if saved == Some(input.hir_id) {
                    self.comptime_callee_result = block.expr.map(|tail| tail.hir_id);
                }
                let result = self.block_context_with_input(block, None, None, Some(context));
                self.comptime_callee_result = saved;
                result
            }
            (
                C::Optional(_)
                | C::Tuple(_)
                | C::NormalTuple { .. }
                | C::Record(_)
                | C::Nominal { .. }
                | C::ErrorResult { .. },
                H::If(_, _, Some(_)),
            ) => self.check_partial_if_region(input, context),
            (C::Record(fields), H::CollectedProperties(properties)) => {
                self.property_packet_with_context(input, properties, None, Some(fields))
            }
            (C::Tuple(fields) | C::NormalTuple { fields, .. }, H::Unit) if fields.is_empty() => {
                Ok(n::Expr {
                    ty: self.tuple_value_type(Vec::new(), input.span)?,
                    source: source(input.span),
                    kind: K::Tuple(Vec::new()),
                })
            }
            (C::Tuple(_) | C::NormalTuple { .. }, H::Tuple(items)) => {
                self.check_partial_tuple(input, items, context)
            }
            (C::ErrorResult { errors, .. }, H::ErrorNew(_)) => self.expr(
                input,
                Some(&Term::error_result(errors.clone(), p(P::Never))),
            ),
            (C::ErrorResult { result, .. }, _) => self.input_context_expression(input, result),
            _ => self.expr(input, None),
        }?;
        if let C::ErrorResult { errors, .. } = context {
            self.deliver_error_context(checked, errors, input.span)
        } else {
            Ok(checked)
        }
    }

    fn argument_attempt_with_input(
        &mut self,
        input: &Expr<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
        allow_defaults: bool,
        input_context: Option<&crate::calls::InputContext>,
    ) -> Result<Option<n::Expr>, Error> {
        self.checking_attempt(
            input.span,
            allow_defaults,
            CheckingDisposition::Commit,
            |checker| {
                if expected.is_none()
                    && matches!(
                        input_context,
                        Some(
                            crate::calls::InputContext::Optional(_)
                                | crate::calls::InputContext::Tuple(_)
                                | crate::calls::InputContext::NormalTuple { .. }
                                | crate::calls::InputContext::Record(_)
                                | crate::calls::InputContext::Nominal { .. }
                                | crate::calls::InputContext::ErrorResult { .. }
                                | crate::calls::InputContext::Callable(_)
                        )
                    )
                {
                    match input_context {
                        Some(input_context) => {
                            checker.input_context_expression(input, input_context)
                        }
                        None => checker.expr_context(input, expected, partial),
                    }
                } else {
                    checker.expr_context(input, expected, partial)
                }
            },
        )
    }

    fn generic_call(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
        args: &[Arg<'_>],
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        let known = self.lexical_function_arguments(owner, expr.span)?;
        self.generic_call_with_receiver(
            expr,
            owner,
            args,
            expected,
            partial,
            Vec::new(),
            known,
            None,
        )
    }

    fn generic_call_with_receiver(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
        args: &[Arg<'_>],
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
        prefix: Vec<n::Expr>,
        known: Vec<Term>,
        selected_method: Option<interfaces::SelectedMethod>,
    ) -> Result<n::Expr, Error> {
        self.ensure_signature(owner, expr.span)?;
        let plan = self.function_type_plan(owner, &known, expr.span)?;
        self.generic_call_with_plan(
            expr,
            owner,
            args,
            expected,
            partial,
            prefix,
            plan,
            selected_method,
            CallUse::Invocation,
        )
    }

    fn generic_call_with_plan(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
        args: &[Arg<'_>],
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
        prefix: Vec<n::Expr>,
        plan: type_defaults::FunctionTypePlan<'_>,
        selected_method: Option<interfaces::SelectedMethod>,
        call_use: CallUse,
    ) -> Result<n::Expr, Error> {
        self.check_quote_callable(owner, expr.span)?;
        self.check_spec_callable(owner, expr.span)?;
        if self.is_quote_function(owner) {
            self.record_quote_application(expr.hir_id, expr.span)?;
        }
        let written_types = self.acquire_written_call_types(expr)?;
        let structural_result = self
            .structural_result_context
            .as_ref()
            .filter(|(id, _)| *id == expr.hir_id)
            .map(|(_, context)| context.clone());
        let all_parameters = self.type_parameters[&owner].clone();
        let (parameters, template, pending_defaults) = plan;
        let signature = self.instantiate_input_types(
            self.declared_signature(owner)
                .ok_or_else(|| error(expr.span, "declaration is not a supported callable"))?
                .as_ref(),
            &all_parameters,
            &template,
            expr.span,
        )?;
        let Some(
            ItemKind::Fn(declaration_sig, _)
            | ItemKind::Case(declaration_sig, _)
            | ItemKind::FnDeclaration(declaration_sig),
        ) = self.package.item(owner).map(|item| &item.kind)
        else {
            unreachable!()
        };
        let declarations = declaration_sig.params;
        let offset = prefix.len();
        if offset > declarations.len() {
            return Err(error(expr.span, "method receiver count mismatch"));
        }
        let (routes, supplied) = self.route_call_arguments(
            args,
            Some(&declarations[offset..]),
            declarations.len() - offset,
            expr.span,
        )?;
        let contextual =
            self.resolve_contextual_quote_inputs(expr, Some(declarations), offset, &supplied)?;
        let mut prep_supplied = supplied;
        let mut contextual_slots = BTreeSet::new();
        for &(slot, _) in &contextual {
            prep_supplied[slot - offset] = true;
            contextual_slots.insert(slot);
        }
        let assigned: Vec<_> = std::iter::repeat_n(true, offset)
            .chain(prep_supplied)
            .collect();
        let Term::Function {
            parameters: ordinary,
            result,
        } = &signature
        else {
            unreachable!()
        };
        let (known_inputs, known_values, mut seed, mut collected) = self
            .infer_independent_call_inputs(
                ordinary,
                result,
                &parameters,
                &routes,
                offset,
                &prefix,
                expr,
                expected,
            )?;
        for (slot, value) in &contextual {
            seed[*slot] = Some(value.clone());
        }
        let caller_scope = self.call_inference_domains();
        let caller_frames = if caller_scope.is_empty() {
            vec![]
        } else {
            vec![caller_scope.iter().map(|p| p.0).collect()]
        };
        let known = self
            .input_substitution(&known_inputs, &known_values, &caller_frames)
            .map_err(|e| error(expr.span, e.to_string()))?;
        let prepared_signature = known
            .instantiate(&signature)
            .map_err(|e| error(expr.span, e.to_string()))?;
        let preview_arguments = template
            .iter()
            .map(|ty| known.instantiate(ty))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| error(expr.span, e.to_string()))?;
        let preview = n::Expr {
            source: source(expr.span),
            ty: self.callable_type(owner, prepared_signature.clone()),
            kind: K::FunctionInstance {
                declaration: declaration(self.package, &self.package_identities, owner),
                arguments: preview_arguments,
            },
        };
        let site = dependent_inputs::CallSite {
            callee: preview,
            owner: Some(owner),
            call_use,
            routes,
            source: expr.clone(),
        };
        let dependent_inputs::PreparedInputs {
            producers: mut prepared,
            binding: call_binding,
            ..
        } =
            self.prepare_call_types(prepared_signature, &site, offset, &assigned[offset..], seed)?;
        let routes = site.routes;
        // Ordinary Type inputs are values in the function frame, whereas the
        // clause parameters below become inference variables in an outer frame.
        let inference_signature = Term::Function {
            parameters: ordinary
                .iter()
                .map(|parameter| {
                    Ok(Parameter {
                        sort: parameter.sort,
                        ty: call_binding
                            .substitute(&parameter.ty)
                            .and_then(|ty| ty.abstract_parameters(&[]))
                            .map_err(|e| error(expr.span, e.to_string()))?,
                    })
                })
                .collect::<Result<Vec<_>, Error>>()?,
            result: Box::new(
                call_binding
                    .substitute(result)
                    .and_then(|ty| ty.abstract_parameters(&[]))
                    .map_err(|e| error(expr.span, e.to_string()))?,
            ),
        };
        let input_domains = parameters
            .iter()
            .map(|id| self.trait_input_domain(*id).unwrap_or_else(|| p(P::Type)))
            .collect::<Vec<_>>();
        let scheme = crate::calls::Scheme {
            parameter_sorts: self
                .input_binders(&parameters)
                .iter()
                .map(|p| p.sort)
                .collect(),
            type_parameters: parameters.len(),
            signature: inference_signature
                .abstract_parameters(&self.input_binders(&parameters))
                .map_err(|e| error(expr.span, e.to_string()))?,
        };
        self.refresh_list_inference_metadata();
        let mut inputs = vec![None; declarations.len()];
        let mut checked = vec![None; declarations.len()];
        for (index, value) in prefix.into_iter().enumerate() {
            checked[index] = Some(prepared.values[index].take().unwrap_or(value));
        }
        for (slot, value) in contextual {
            checked[slot] = Some(value);
        }
        let discharge_effects = self.active_effect_environment().is_some()
            && !matches!(expected, Some(Term::Computation { .. }));
        let initial_types: Vec<_> = checked
            .iter()
            .map(|value| value.as_ref().and_then(arguments::inference_type).cloned())
            .collect();
        // Propagate result information before probing children. Besides making
        // bidirectional checking effective for nested calls, this avoids
        // recursively repeating context-free attempts along an identity chain.
        let mut initial = scheme
            .infer_declared_sparse_types_mode(
                &parameters,
                &input_domains,
                &initial_types,
                expected,
                partial,
                &self.context,
                crate::ptc::Budget::default(),
                discharge_effects,
                &caller_scope,
            )
            .map_err(|e| call_inference_error(expr.span, e))?;
        if let Some(context) = &structural_result {
            initial
                .constrain_result_context(context, crate::ptc::Budget::default())
                .map_err(|e| call_inference_error(expr.span, e))?;
        }
        self.refine_call_views(&mut initial, expr.span)?;
        let mut resolved_defaults = BTreeMap::new();
        self.settle_function_defaults(
            owner,
            &parameters,
            &template,
            &pending_defaults,
            &mut resolved_defaults,
            &mut initial,
            expr.span,
        )?;
        for route in &routes {
            let parameter = &(route.parameter + offset);
            inputs[*parameter] = Some(route);
            let value = route.expression(expr);
            let context = initial
                .parameter_type(*parameter)
                .map_err(|e| call_inference_error(value.span, e))?;
            let partial = if context.is_none() {
                initial
                    .parameter_callable_context(*parameter)
                    .map_err(|e| call_inference_error(value.span, e))?
            } else {
                None
            };
            let input_context = initial
                .parameter_input_context(*parameter)
                .map_err(|e| call_inference_error(value.span, e))?;
            if let Some(ty) = &context {
                route.require_collection_type(self, ty, expr.span)?;
            }
            if context.is_none()
                && matches!(&scheme.signature,Term::Function {parameters,..} if matches!(parameters[*parameter].ty,Term::Computation {..}))
            {
                self.preserve_effect_value = true;
            }
            checked[*parameter] = if let Some(value) = prepared.values[*parameter].take() {
                if route.has_collection_fields() {
                    if let K::Tuple(fields) | K::AnonymousRecord { fields } = &value.kind {
                        collected.insert(*parameter, fields.iter().cloned().map(Some).collect());
                    }
                }
                Some(value)
            } else if route.has_collection_fields() {
                collected.entry(*parameter).or_default();
                None
            } else {
                self.with_staged_input(declarations[*parameter].ty.is_comptime(), |this| {
                    this.argument_attempt_with_input(
                        &value,
                        context.as_ref(),
                        partial.as_ref(),
                        false,
                        Some(&input_context),
                    )
                })?
            };
        }
        let callee_decl = Some(declaration(self.package, &self.package_identities, owner));
        let mut deferred_implicit = vec![false; declarations.len()];
        for (index, assigned) in assigned.iter().enumerate() {
            if !assigned {
                if let Some(value) = prepared.values[index].take() {
                    checked[index] = Some(value);
                } else if let Some(mut value) = prepared.defaults[index].take() {
                    value
                        .rewrite_types(&mut |ty| call_binding.substitute(ty))
                        .map_err(|e| error(expr.span, e.to_string()))?;
                    checked[index] = Some(value);
                } else if declarations[index].ty.is_implicit() && !declarations[index].ty.is_quote()
                {
                    if let Some(domain) = initial
                        .parameter_type(index)
                        .map_err(|e| call_inference_error(expr.span, e))?
                    {
                        let param_name = declarations[index].name.name.as_str().to_string();
                        checked[index] = Some(self.resolve_implicit_passing_expr(
                            callee_decl,
                            &param_name,
                            &domain,
                            expr.span,
                            declarations[index].ty.is_comptime(),
                        )?);
                    } else {
                        deferred_implicit[index] = true;
                    }
                } else {
                    return Err(error(
                        expr.span,
                        format!(
                            "missing required argument for parameter `{}`",
                            declarations[index].name.name.as_str()
                        ),
                    )
                    .with_code(codes::ARGUMENT_MISMATCH)
                    .with_primary_label(format!(
                        "missing argument `{}`",
                        declarations[index].name.name.as_str()
                    )));
                }
            }
        }
        let instance = loop {
            let actual: Vec<_> = checked
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    value
                        .as_ref()
                        .and_then(arguments::inference_type)
                        // A definition-side default may still contain this
                        // declaration's rigid binders. It is not a concrete
                        // caller input that can constrain those same binders.
                        .filter(|ty| {
                            assigned[index]
                                || ty
                                    .abstract_parameters(&self.input_binders(&parameters))
                                    .is_ok_and(|t| t.check_scope(&[]).is_ok())
                        })
                        .cloned()
                })
                .collect();
            let mut candidate = scheme
                .infer_declared_sparse_types_mode(
                    &parameters,
                    &input_domains,
                    &actual,
                    expected,
                    partial,
                    &self.context,
                    crate::ptc::Budget::default(),
                    discharge_effects,
                    &caller_scope,
                )
                .map_err(|e| call_inference_error(expr.span, e))?;
            for (index, values) in &collected {
                if checked[*index]
                    .as_ref()
                    .is_some_and(|value| !is_never(&value.ty))
                {
                    continue;
                }
                if values.is_empty() {
                    continue;
                }
                let context = inputs[*index].unwrap().retained_collection_context(
                    self,
                    values,
                    &candidate
                        .parameter_input_context(*index)
                        .map_err(|e| call_inference_error(expr.span, e))?,
                );
                candidate
                    .constrain_parameter_context(*index, &context, crate::ptc::Budget::default())
                    .map_err(|e| call_inference_error(expr.span, e))?;
            }
            for (index, route) in inputs.iter().enumerate() {
                if let Some(context) = route.and_then(|route| route.local_collection_context(self))
                {
                    candidate
                        .constrain_parameter_context(index, &context, crate::ptc::Budget::default())
                        .map_err(|e| call_inference_error(expr.span, e))?;
                }
            }
            if let Some(context) = &structural_result {
                candidate
                    .constrain_result_context(context, crate::ptc::Budget::default())
                    .map_err(|e| call_inference_error(expr.span, e))?;
            }
            self.refine_call_views(&mut candidate, expr.span)?;
            let defaults_ready = self.settle_function_defaults(
                owner,
                &parameters,
                &template,
                &pending_defaults,
                &mut resolved_defaults,
                &mut candidate,
                expr.span,
            )?;
            let mut progress = false;
            for (index, deferred) in deferred_implicit.iter().enumerate() {
                if *deferred
                    && checked[index].is_none()
                    && let Some(domain) = candidate
                        .parameter_type(index)
                        .map_err(|e| call_inference_error(expr.span, e))?
                {
                    let param_name = declarations[index].name.name.as_str().to_string();
                    checked[index] = Some(self.resolve_implicit_passing_expr(
                        callee_decl,
                        &param_name,
                        &domain,
                        expr.span,
                        declarations[index].ty.is_comptime(),
                    )?);
                    progress = true;
                }
            }
            if checked.iter().all(Option::is_some) {
                if !defaults_ready {
                    return Err(context_error(
                        expr.span,
                        "function type defaults are waiting for inferred inputs",
                    ));
                }
                break candidate
                    .finish()
                    .map_err(|e| call_inference_error(expr.span, e))?;
            }
            for (index, input) in inputs.iter().enumerate() {
                if checked[index].is_some() {
                    continue;
                }
                let Some(route) = input else {
                    continue;
                };
                if route.has_collection_fields() {
                    let context = candidate
                        .parameter_input_context(index)
                        .map_err(|e| call_inference_error(expr.span, e))?;
                    let (value, advanced) = self.attempt_collection_fields(
                        expr,
                        route,
                        &context,
                        collected.entry(index).or_default(),
                        declarations[index].ty.is_comptime(),
                        false,
                    )?;
                    checked[index] = value;
                    progress |= advanced;
                    continue;
                }
                let input = route.expression(expr);
                let context = candidate
                    .parameter_type(index)
                    .map_err(|e| call_inference_error(input.span, e))?;
                let partial = if context.is_none() {
                    candidate
                        .parameter_callable_context(index)
                        .map_err(|e| call_inference_error(input.span, e))?
                } else {
                    None
                };
                if let Some(ty) = &context {
                    route.require_collection_type(self, ty, expr.span)?;
                }
                let input_context = candidate
                    .parameter_input_context(index)
                    .map_err(|e| call_inference_error(input.span, e))?;
                if context.is_some()
                    || partial.is_some()
                    || matches!(
                        input_context,
                        crate::calls::InputContext::Optional(_)
                            | crate::calls::InputContext::Tuple(_)
                            | crate::calls::InputContext::NormalTuple { .. }
                            | crate::calls::InputContext::Record(_)
                            | crate::calls::InputContext::Nominal { .. }
                            | crate::calls::InputContext::ErrorResult { .. }
                    )
                {
                    checked[index] =
                        self.with_staged_input(declarations[index].ty.is_comptime(), |this| {
                            this.argument_attempt_with_input(
                                &input,
                                context.as_ref(),
                                partial.as_ref(),
                                false,
                                Some(&input_context),
                            )
                        })?;
                    progress |= checked[index].is_some();
                }
            }
            if !progress && self.numeric_defaults {
                for (index, input) in inputs.iter().enumerate() {
                    if checked[index].is_some() {
                        continue;
                    }
                    let route = input.expect("unchecked explicit argument");
                    if route.has_collection_fields() {
                        let context = candidate
                            .parameter_input_context(index)
                            .map_err(|e| call_inference_error(expr.span, e))?;
                        let (value, advanced) = self.attempt_collection_fields(
                            expr,
                            route,
                            &context,
                            collected.entry(index).or_default(),
                            declarations[index].ty.is_comptime(),
                            true,
                        )?;
                        checked[index] = value;
                        if advanced {
                            progress = true;
                            break;
                        }
                        continue;
                    }
                    let input = route.expression(expr);
                    let context = candidate
                        .parameter_type(index)
                        .map_err(|e| call_inference_error(input.span, e))?;
                    let partial = candidate
                        .parameter_callable_context(index)
                        .map_err(|e| call_inference_error(input.span, e))?;
                    let input_context = candidate
                        .parameter_input_context(index)
                        .map_err(|e| call_inference_error(input.span, e))?;
                    if let Some(ty) = &context {
                        route.require_collection_type(self, ty, expr.span)?;
                    }
                    checked[index] =
                        self.with_staged_input(declarations[index].ty.is_comptime(), |this| {
                            this.argument_attempt_with_input(
                                &input,
                                context.as_ref(),
                                partial.as_ref(),
                                true,
                                Some(&input_context),
                            )
                        })?;
                    // Recompute constraints before defaulting a second input.
                    if checked[index].is_some() {
                        progress = true;
                        break;
                    }
                }
            }
            if !progress {
                return Err(context_error(
                    expr.span,
                    "generic argument context is unresolved; add a type annotation or explicit type arguments",
                ));
            }
        };
        let inferred = self
            .input_substitution(&parameters, &instance.type_arguments, &caller_frames)
            .map_err(|e| error(expr.span, e.to_string()))?;
        let full_arguments = template
            .iter()
            .map(|ty| inferred.instantiate(ty))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| error(expr.span, e.to_string()))?;
        if self.deferring_signature_ordinary_requirements() {
            let check_caps = self.capabilities.get(&owner).is_some_and(|c| !c.is_empty());
            let check_reqs = self.requirements.get(&owner).is_some_and(|r| !r.is_empty());
            self.check_formation_application(
                owner,
                FormationInputs {
                    terms: full_arguments.clone(),
                    deferred: BTreeSet::new(),
                    environment: DeclarationBindings::default(),
                    ordinary_inputs: if check_caps || check_reqs {
                        call_binding.observations().to_vec()
                    } else {
                        Vec::new()
                    },
                    ordinary_check_caps: check_caps,
                    ordinary_check_reqs: check_reqs,
                    ordinary_only: false,
                },
                expr.span,
            )?;
        } else {
            self.check_type_application(owner, &full_arguments, expr.span)?;
            self.check_ordinary_capabilities(
                owner,
                &full_arguments,
                call_binding.observations(),
                expr.span,
            )?;
            self.check_ordinary_type_requirements(
                owner,
                &full_arguments,
                call_binding.observations(),
                expr.span,
            )?;
        }
        // Elaboration may visit delayed inputs later, but runtime evaluation
        // remains in the original source order and each expression occurs once.
        let mut arguments = Vec::new();
        for (parameter, value) in checked.iter_mut().enumerate().take(offset) {
            arguments.push(n::CallArgument {
                passing: Default::default(),
                parameter,
                value: value.take().unwrap(),
                is_default: false,
            });
        }
        for route in &routes {
            let parameter = route.parameter + offset;
            arguments.push(n::CallArgument {
                passing: Default::default(),
                parameter,
                value: checked[parameter].take().unwrap(),
                is_default: false,
            });
        }
        for (parameter, assigned) in assigned.iter().enumerate() {
            if !assigned {
                let mut value = checked[parameter].take().unwrap();
                value
                    .rewrite_types(&mut |ty| inferred.instantiate(ty))
                    .map_err(|e| error(expr.span, e.to_string()))?;
                value.rewrite_types(&mut |ty| self.callable_argument_term_view(ty, expr.span))?;
                arguments.push(n::CallArgument {
                    passing: Default::default(),
                    parameter,
                    value,
                    is_default: true,
                });
            } else if contextual_slots.contains(&parameter) {
                let value = checked[parameter]
                    .take()
                    .ok_or_else(|| error(expr.span, "missing prepared contextual quote input"))?;
                arguments.push(n::CallArgument {
                    passing: Default::default(),
                    parameter,
                    value,
                    is_default: false,
                });
            }
        }
        if let Term::Function {
            parameters: completed,
            ..
        } = &instance.signature
        {
            for argument in &mut arguments {
                let target = completed[argument.parameter]
                    .ty
                    .substitute(&[])
                    .map_err(|e| error(expr.span, e.to_string()))?;
                if contextual_slots.contains(&argument.parameter) {
                    self.require_expression(&argument.value.ty, &target, expr.span)?;
                }
                self.adapt_error_argument_layout(&mut argument.value, &target, expr.span, 0)?;
            }
        }
        self.comptime_receiver_arguments(Some(owner), &mut arguments);
        let actual: Vec<_> = arguments.iter().map(|arg| arg.value.ty.clone()).collect();
        let ty = if actual.iter().any(is_never) {
            p(P::Never)
        } else {
            let result = self.callable_input_view(&instance.result, expr.span)?;
            let result = self.resolve_ptc_associated_calls(&result, expr.span)?;
            let observed = self.observe_call_type(&result, expr)?;
            self.simplify_deferred_error_result(&observed, expr.span)?
        };
        let (callee_expr, parameter_bindings) = if let Some(method) = selected_method {
            let method_arguments = &full_arguments[1 + method.interface_arguments.len()..];
            if call_use == CallUse::Invocation
                && let Some((impl_owner, clauses)) = self.selected_open_trait_method_target(
                    method.interface,
                    &method.interface_arguments,
                    &method.subject,
                    method.member,
                    method_arguments,
                )
            {
                self.specialize_open_trait_method_value(impl_owner, clauses, expr.span)?
            } else {
                (
                    method.callee(self, owner, &full_arguments, expr.span)?,
                    declarations
                        .iter()
                        .map(|param| local(param.hir_id))
                        .collect(),
                )
            }
        } else {
            (
                n::Expr {
                    ty: self.callable_type(
                        owner,
                        self.instantiate_input_types_in_scope(
                            &signature,
                            &parameters,
                            &instance.type_arguments,
                            &caller_frames,
                            expr.span,
                        )?,
                    ),
                    source: source(expr.span),
                    kind: K::FunctionInstance {
                        declaration: declaration(self.package, &self.package_identities, owner),
                        arguments: full_arguments,
                    },
                },
                declarations
                    .iter()
                    .map(|param| local(param.hir_id))
                    .collect(),
            )
        };
        let inputs = self.call_environment_inputs(&callee_expr, expr.span)?;
        let mut call = n::Expr {
            ty,
            source: source(expr.span),
            kind: K::Call {
                callee: Box::new(callee_expr),
                arguments,
                env_arguments: Vec::new(),
                parameter_bindings,
            },
        };
        let environment =
            self.prepare_call_environment(&mut call, inputs, written_types, offset, &routes, expr)?;
        let call = self.freeze_staged_call_inputs(call, expr)?;
        environment.finish(self, call, &routes, offset, expr)
    }

    fn float_associated_constant(
        &self,
        ty: &Term,
        name: &str,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        if !matches!(name, "NaN" | "Infinity") {
            return Ok(None);
        }
        // Membership needs positive type-equality evidence. An unresolved
        // opaque head must remain available to ordinary member lookup, not
        // become a failed attempt to obtain a structural float view.
        let ty = if matches!(ty, Term::Primitive(P::F16 | P::Bf16 | P::F32 | P::F64)) {
            ty.clone()
        } else {
            let Some(ty) = [p(P::F16), p(P::Bf16), p(P::F32), p(P::F64)]
                .into_iter()
                .find(|candidate| {
                    matches!(
                        self.context.prove(
                            crate::ptc::Formula::equal(ty.clone(), candidate.clone()),
                            crate::ptc::Budget::default(),
                        ),
                        crate::ptc::Outcome::Entailed(_)
                    )
                })
            else {
                return Ok(None);
            };
            ty
        };
        let literal = match (&ty, name) {
            (Term::Primitive(P::F16), "NaN") => n::Literal::Float16(0x7e00),
            (Term::Primitive(P::F16), "Infinity") => n::Literal::Float16(0x7c00),
            (Term::Primitive(P::Bf16), "NaN") => n::Literal::BFloat16(0x7fc0),
            (Term::Primitive(P::Bf16), "Infinity") => n::Literal::BFloat16(0x7f80),
            (Term::Primitive(P::F32), "NaN") => n::Literal::Float32(0x7fc00000),
            (Term::Primitive(P::F32), "Infinity") => n::Literal::Float32(0x7f800000),
            (Term::Primitive(P::F64), "NaN") => n::Literal::Float64(0x7ff8000000000000),
            (Term::Primitive(P::F64), "Infinity") => n::Literal::Float64(0x7ff0000000000000),
            _ => return Ok(None),
        };
        Ok(Some(n::Expr {
            ty,
            source: source(span),
            kind: K::Literal(literal),
        }))
    }

    fn native_equality_shape(&self, shape: &Term) -> bool {
        matches!(shape, Term::Primitive(p) if matches!(p,
            P::Type | P::Integer | P::BitVec(_) | P::Bool | P::Char | P::Str | P::Symbol | P::Float | P::F16 | P::Bf16 | P::F32 | P::F64 | P::Usize | P::Isize
        ) || self.integer_layout(*p).is_some())
            || self.proved_primitive_family(
                shape,
                &[
                    P::Bool,
                    P::Usize,
                    P::Isize,
                    P::Char,
                    P::Str,
                    P::Symbol,
                    P::F16,
                    P::Bf16,
                    P::F32,
                    P::F64,
                    P::U8,
                    P::U16,
                    P::U32,
                    P::U64,
                    P::U128,
                    P::I8,
                    P::I16,
                    P::I32,
                    P::I64,
                    P::I128,
                ],
            )
    }

    fn equality_expression(
        &self,
        left: n::Expr,
        right: n::Expr,
        shape: &Term,
        span: Span,
    ) -> Result<n::Expr, Error> {
        let ty = p(if is_never(&left.ty) || is_never(&right.ty) {
            P::Never
        } else {
            P::Bool
        });
        let left = Box::new(left);
        let right = Box::new(right);
        let kind = match shape {
            Term::Primitive(P::Type) => K::TypeEqual(left, right),
            Term::Primitive(P::Integer) => K::IntegerBinary {
                op: n::IntegerOp::Equal,
                left,
                right,
            },
            Term::Primitive(P::BitVec(_)) => {
                let mut left = left;
                let mut right = right;
                if !is_never(&left.ty) {
                    left.ty = shape.clone();
                }
                if !is_never(&right.ty) {
                    right.ty = shape.clone();
                }
                K::BitEqual(left, right)
            }
            Term::Primitive(primitive)
                if matches!(
                    primitive,
                    P::Bool
                        | P::Char
                        | P::Str
                        | P::Symbol
                        | P::Float
                        | P::F16
                        | P::Bf16
                        | P::F32
                        | P::F64
                        | P::Usize
                        | P::Isize
                ) || self.integer_layout(*primitive).is_some() =>
            {
                let mut left = left;
                let mut right = right;
                if !is_never(&left.ty) {
                    left.ty = shape.clone();
                }
                if !is_never(&right.ty) {
                    right.ty = shape.clone();
                }
                K::ScalarEqual(left, right)
            }
            _ if self.native_equality_shape(shape) => K::ScalarEqual(left, right),
            _ => {
                return Err(error(
                    span,
                    "equality protocol for this type is not implemented",
                ));
            }
        };
        Ok(n::Expr {
            ty,
            source: source(span),
            kind,
        })
    }

    fn known_pattern_type_value(
        &mut self,
        value: &n::Expr,
        span: Span,
    ) -> Result<Option<Term>, Error> {
        if value.ty != p(P::Type) {
            return Ok(None);
        }
        let observed = self
            .with_observation_budget(span, |this, budget| this.normal_input_hint(value, budget))?;
        Ok(observed.filter(|value| value.sort() == Sort::Type))
    }

    /// Elaborate once, then choose execution phase from dependencies, never by
    /// catching an interpreter failure. A closed runtime call remains runtime.
    fn bit_read_index(&mut self, index: &Expr<'_>) -> Result<(n::Expr, Option<usize>), Error> {
        let check_integer_domain = |this: &Self, checked: &n::Expr| -> Result<(), Error> {
            let shape = this.structural_type(&checked.ty, index.span)?;
            if !matches!(shape, Term::Primitive(P::Integer | P::Never))
                && !matches!(shape, Term::Primitive(p) if this.integer_layout(p).is_some())
            {
                return Err(error(index.span, "BitVec index must produce an integer"));
            }
            Ok(())
        };
        let is_runtime_dependent = |this: &mut Self, checked: &n::Expr| -> Result<bool, Error> {
            let mut fuel = usize::try_from(this.required_steps).unwrap_or(usize::MAX);
            let before = fuel;
            let availability = (|| {
                let mut runtime = !nir::free_bindings::collect(checked, &mut fuel)?.is_empty();
                nir::visit::expression(checked, &mut fuel, |value, _| {
                    if let K::Call { callee, .. } = &value.kind {
                        runtime |= !callee.ty.is_comptime_callable();
                    }
                    runtime |= matches!(
                        value.kind,
                        K::Return(_)
                            | K::Break(_)
                            | K::Continue(_)
                            | K::AddressOf(_)
                            | K::ConstAddress { .. }
                            | K::ReadPointer(_)
                            | K::WritePointer { .. }
                            | K::BitWritePointer { .. }
                            | K::PointerField { .. }
                            | K::PointerAnonymousField { .. }
                            | K::EffectResume(_)
                            | K::EffectHandle { .. }
                            | K::EffectRun { .. }
                            | K::EffectComputation { .. }
                            | K::EffectRequest { .. }
                    );
                    Ok(())
                })?;
                Ok::<_, String>(runtime)
            })();
            this.required_steps -= (before - fuel) as u64;
            availability.map_err(|e| error(index.span, e))
        };
        let checked = if self.runtime_value_context() {
            // Probe comptime constant eligibility speculatively so a runtime
            // index containing `.ref`/`.*`, locals, or splices rolls back cleanly
            // and elaborates in its real runtime context without relaxing the
            // strict comptime pointer ban in actual comptime contexts.
            let attempt = checking_attempts::Attempt::begin(
                self,
                index.span,
                true,
                checking_attempts::Disposition::Commit,
            )?;
            let probe = (|| {
                let checked = self.with_staged_input(true, |this| this.expr(index, None))?;
                check_integer_domain(self, &checked)?;
                if is_runtime_dependent(self, &checked)? {
                    return Err(error(index.span, "bit index requires runtime evaluation"));
                }
                Ok(checked)
            })();
            match attempt.finish_checked(self, probe) {
                Ok(checked) => checked,
                Err(_) => {
                    let saved_numeric = std::mem::replace(&mut self.numeric_defaults, true);
                    let checked = self.expr(index, None);
                    self.numeric_defaults = saved_numeric;
                    let checked = checked?;
                    check_integer_domain(self, &checked)?;
                    return Ok((checked, None));
                }
            }
        } else {
            let saved_numeric = std::mem::replace(&mut self.numeric_defaults, true);
            let checked = self.with_staged_input(true, |this| this.expr(index, None));
            self.numeric_defaults = saved_numeric;
            let checked = checked?;
            check_integer_domain(self, &checked)?;
            if is_runtime_dependent(self, &checked)? {
                return Ok((checked, None));
            }
            checked
        };
        // A checked scalar literal is already a value, with no callable,
        // capture, cleanup or user literal protocol left to execute. Decode it
        // under the shared budget instead of constructing a complete VM world
        // for every static slice endpoint. All other expressions retain the
        // ordinary invocation path, including calls that happen to be constant.
        let immediate = if matches!(
            checked.kind,
            K::Literal(
                n::Literal::Integer(_)
                    | n::Literal::SignedInteger(_)
                    | n::Literal::UnsignedInteger(_)
            )
        ) {
            match self.checked_normal_input_in(&checked, &BTreeMap::new(), index.span)? {
                Some(Term::Integer(value)) => Some(value),
                _ => None,
            }
        } else {
            None
        };
        let value = if let Some(value) = immediate {
            value
        } else {
            let (value, _) = self.required_normal_input(index, checked.clone(), Vec::new())?;
            match value {
                comptime_interpretor::Value::Integer(value) => value,
                comptime_interpretor::Value::UnsignedInteger(value) => {
                    comptime_runtime::Integer::from_u128(value)
                }
                comptime_interpretor::Value::SignedInteger(value) => {
                    comptime_runtime::Integer::from_i128(value)
                }
                _ => return Err(error(index.span, "BitVec index must produce an integer")),
            }
        };
        if value.is_negative() {
            return Err(error(index.span, "BitVec index must be nonnegative"));
        }
        let position = value
            .to_u128()
            .ok()
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| {
                error(
                    index.span,
                    "BitVec index exceeds the implementation size limit",
                )
            })?;
        Ok((checked, Some(position)))
    }

    fn float_proxy(
        &self,
        spelling: &str,
        negative: bool,
        expected: Option<&Term>,
        span: Span,
    ) -> Result<n::Expr, Error> {
        let target = match expected {
            Some(ty) => self.structural_type(ty, span)?,
            None if self.numeric_defaults => p(P::F64),
            None => {
                return Err(context_error(
                    span,
                    "float runtime proxy awaits type context",
                ));
            }
        };
        if matches!(
            target,
            Term::Rigid {
                sort: Sort::Type,
                ..
            }
        ) {
            if self.alias_representation_input(&target).is_none() {
                self.establish_type_requirement(
                    &n::TypePredicate::Or(vec![
                        n::TypePredicate::Equal(target.clone(), p(P::Float)),
                        n::TypePredicate::Equal(target.clone(), p(P::F16)),
                        n::TypePredicate::Equal(target.clone(), p(P::Bf16)),
                        n::TypePredicate::Equal(target.clone(), p(P::F32)),
                        n::TypePredicate::Equal(target.clone(), p(P::F64)),
                    ]),
                    span,
                )?;
            }
            nir::float_formation::FloatFormation::parse(
                spelling,
                negative,
                &mut comptime_runtime::Budget::default(),
            )
            .map_err(|e| error(span, e.to_string()))?;
            return Ok(n::Expr {
                ty: target,
                source: source(span),
                kind: K::Literal(n::Literal::PendingFloat {
                    spelling: spelling.into(),
                    negative,
                }),
            });
        }
        if !matches!(
            target,
            Term::Primitive(P::Float | P::F16 | P::Bf16 | P::F32 | P::F64)
        ) {
            return Err(error(
                span,
                "float literal requires a Float, f16, bf16, f32 or f64 target",
            ));
        }
        let mut budget = comptime_runtime::Budget::default();
        let formation =
            nir::float_formation::FloatFormation::parse(spelling, negative, &mut budget)
                .map_err(|e| error(span, e.to_string()))?;
        let failure = |e: comptime_runtime::Error| {
            error(
                span,
                if e == comptime_runtime::Error::OutOfRange {
                    "overflowing finite float literal conversion is not yet implemented".into()
                } else {
                    e.to_string()
                },
            )
        };
        let Term::Primitive(domain) = target else {
            unreachable!()
        };
        let literal = formation.form(domain, &mut budget).map_err(failure)?;
        Ok(n::Expr {
            ty: target,
            source: source(span),
            kind: K::Literal(literal),
        })
    }

    fn integer_proxy(
        &self,
        spelling: &str,
        negative: bool,
        expected: Option<&Term>,
        span: Span,
    ) -> Result<n::Expr, Error> {
        let target = match expected {
            Some(ty) => self.structural_type(ty, span)?,
            None if self.numeric_defaults => p(if self.in_required_comptime || self.signature_owner
                .and_then(|owner| self.package.item(owner))
                .is_some_and(|item| matches!(&item.kind, ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig) if sig.modifiers.is_comptime)) {
                    P::Integer
                } else { P::I32 }),
            None => {
                return Err(context_error(
                    span,
                    "integer runtime proxy awaits type context",
                ));
            }
        };
        if matches!(
            target,
            Term::Rigid {
                sort: Sort::Type,
                ..
            }
        ) {
            let domains = [
                P::Integer,
                P::U8,
                P::U16,
                P::U32,
                P::U64,
                P::U128,
                P::I8,
                P::I16,
                P::I32,
                P::I64,
                P::I128,
                P::Usize,
                P::Isize,
            ];
            // A transparent alias rechecks this supplier on expansion. Keep
            // the literal's spelling inside a known aggregate until its
            // element domain is supplied, just as for a standalone operand.
            if self.alias_representation_input(&target).is_none() {
                self.establish_type_requirement(
                    &n::TypePredicate::Or(
                        domains
                            .into_iter()
                            .map(|domain| n::TypePredicate::Equal(target.clone(), p(domain)))
                            .collect(),
                    ),
                    span,
                )?;
            }
            comptime_runtime::Integer::parse_literal(
                spelling,
                &mut comptime_runtime::Budget::default(),
            )
            .map_err(|e| error(span, e.to_string()))?;
            return Ok(n::Expr {
                ty: target,
                source: source(span),
                kind: K::Literal(n::Literal::PendingInteger {
                    spelling: spelling.into(),
                    negative,
                }),
            });
        }
        let Term::Primitive(primitive) = target else {
            return Err(error(
                span,
                "integer runtime proxy requires a supported fixed-width integer target",
            ));
        };
        if primitive == P::Integer {
            comptime_runtime::Integer::parse_literal(
                spelling,
                &mut comptime_runtime::Budget::default(),
            )
            .map_err(|e| error(span, e.to_string()))?;
            return Ok(n::Expr {
                ty: p(P::Integer),
                source: source(span),
                kind: K::Literal(n::Literal::Integer(if negative {
                    format!("-{spelling}")
                } else {
                    spelling.into()
                })),
            });
        }
        if let P::BitVec(width) = primitive {
            let mut budget = comptime_runtime::Budget::default();
            let mut integer = comptime_runtime::Integer::parse_literal(spelling, &mut budget)
                .map_err(|e| error(span, e.to_string()))?;
            if negative {
                integer = integer.negated();
            }
            let bits = integer.to_bitvec(width, &mut budget).map_err(|_| {
                error(
                    span,
                    "integer literal does not fit the BitVec width or conversion budget",
                )
            })?;
            return Ok(n::Expr {
                ty: target,
                source: source(span),
                kind: K::Literal(n::Literal::BitVec {
                    width,
                    words: bits.words().to_vec(),
                }),
            });
        }
        let Some((signed, width)) = self.target.map_or_else(
            || primitive.fixed_integer_layout(),
            |target| target.integer_layout(primitive),
        ) else {
            return Err(error(
                span,
                if matches!(primitive, P::Isize | P::Usize) {
                    "integer runtime proxy requires target pointer-width information"
                } else {
                    "integer runtime proxy requires a supported fixed-width integer target"
                },
            ));
        };
        let mut exact = comptime_runtime::Integer::parse_literal(
            spelling,
            &mut comptime_runtime::Budget::default(),
        )
        .map_err(|e| error(span, e.to_string()))?;
        if negative {
            exact = exact.negated();
        }
        let literal = if signed {
            n::Literal::SignedInteger(
                exact
                    .to_signed(width)
                    .map_err(|e| error(span, e.to_string()))?,
            )
        } else {
            n::Literal::UnsignedInteger(
                exact
                    .to_unsigned(width)
                    .map_err(|e| error(span, e.to_string()))?,
            )
        };
        Ok(n::Expr {
            ty: p(primitive),
            source: source(span),
            kind: K::Literal(literal),
        })
    }

    fn expr(&mut self, expr: &Expr<'_>, expected: Option<&Term>) -> Result<n::Expr, Error> {
        self.expr_context(expr, expected, None)
    }

    fn finish_arithmetic_expression(
        &mut self,
        expr: &Expr<'_>,
        left: n::Expr,
        right: n::Expr,
        expected: Option<&Term>,
    ) -> Result<n::Expr, Error> {
        let H::Binary(op, _, _) = &expr.kind else {
            return Err(error(expr.span, "arithmetic requires two source operands"));
        };
        let operator = block_regions::arithmetic::operator(expr)
            .ok_or_else(|| error(expr.span, "expected an arithmetic operator"))?;
        // No operator or RHS executes after a nonreturning left operand.
        // Both source operands were still elaborated above. In particular,
        // do not invent a rounding protocol from the unreachable RHS type.
        if is_never(&left.ty) {
            if let Some(expected) = expected {
                self.require_expression(&left.ty, expected, expr.span)?;
            }
            return Ok(left);
        }
        let shape = self.structural_type(&left.ty, expr.span)?;
        let shape = if !self.native_arithmetic_type(op, &shape)
            && self.native_arithmetic_type(op, &left.ty)
        {
            left.ty.clone()
        } else {
            shape
        };
        // A literal/block receiver may only become typed during peer inference.
        // Reuse both checked operands when selecting its protocol: do not
        // re-elaborate producers or assume the associated Output is the input
        // type. In particular signed division/remainder have no native policy.
        if !is_never(&left.ty) && !self.native_arithmetic_type(op, &shape) {
            if let Some(protocol) =
                self.selected_arithmetic_protocol(operator, &left.ty, expr.span)?
            {
                return self.finish_binary_protocol_call(
                    expr,
                    protocol,
                    operator.method(),
                    left,
                    right,
                    expected,
                );
            }
        }
        let ty = if is_never(&left.ty) || is_never(&right.ty) {
            p(P::Never)
        } else {
            shape.clone()
        };
        let is_float = matches!(
            shape,
            Term::Primitive(P::Float | P::F16 | P::Bf16 | P::F32 | P::F64)
        ) || self.proved_float_family(&shape);
        if shape == p(P::Float) && *op == BinOp::Div {
            return Err(error(expr.span, "exact Float division is not implemented"));
        }
        if shape == p(P::Float) && *op == BinOp::Rem {
            return Err(error(
                expr.span,
                "protocol or construct not yet implemented: remainder rounding for this type",
            ));
        }
        let kind = if is_float {
            let mut left = left;
            let mut right = right;
            if matches!(shape, Term::Primitive(_)) {
                if !is_never(&left.ty) {
                    left.ty = shape.clone();
                }
                if !is_never(&right.ty) {
                    right.ty = shape.clone();
                }
            }
            K::FloatBinary {
                op: match op {
                    BinOp::Add => n::FloatOp::Add,
                    BinOp::Sub => n::FloatOp::Subtract,
                    BinOp::Mul => n::FloatOp::Multiply,
                    BinOp::Div => n::FloatOp::Divide,
                    BinOp::Rem => n::FloatOp::Remainder,
                    _ => unreachable!(),
                },
                left: Box::new(left),
                right: Box::new(right),
            }
        } else {
            let integer_type = if matches!(shape, Term::Primitive(p) if self.integer_layout(p).is_some())
                || self.proved_integer_family(&shape, false)
            {
                shape.clone()
            } else {
                p(P::Integer)
            };
            self.require(&left.ty, &integer_type, expr.span)?;
            self.require(&right.ty, &integer_type, expr.span)?;
            if *op == BinOp::Div && integer_type == p(P::Integer) {
                return Err(error(
                    expr.span,
                    "Integer division operator rounding protocol is not implemented",
                ));
            }
            if *op == BinOp::Rem && integer_type == p(P::Integer) {
                return Err(error(
                    expr.span,
                    "protocol or construct not yet implemented: remainder rounding for this type",
                ));
            }
            K::IntegerBinary {
                op: match op {
                    BinOp::Add => n::IntegerOp::Add,
                    BinOp::Sub => n::IntegerOp::Subtract,
                    BinOp::Div => n::IntegerOp::DivideTrunc,
                    BinOp::Rem => n::IntegerOp::RemainderTrunc,
                    _ => n::IntegerOp::Multiply,
                },
                left: Box::new(left),
                right: Box::new(right),
            }
        };
        if let Some(expected) = expected {
            self.require(&ty, expected, expr.span)?;
        }
        Ok(n::Expr {
            ty,
            source: source(expr.span),
            kind,
        })
    }

    fn expr_context(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        // Ordinary scalar recursion must not retain the larger adaptation
        // frame used by error-result and optional destinations.
        // Primitive identities cannot denote optional types.
        match expected {
            // Blocks always deliver the whole destination to their tail. They
            // never use the value-level optional/error adaptation probe.
            _ if matches!(expr.kind, H::Block(_)) => {
                self.expr_context_unadapted(expr, expected, partial)
            }
            Some(target)
                if *target == p(P::MemoryView)
                    && !matches!(
                        expr.kind,
                        H::If { .. }
                            | H::InlineIf { .. }
                            | H::Match { .. }
                            | H::TakeCell(_)
                            | H::TakeRefCell { .. }
                    ) =>
            {
                self.check_memory_view_delivery(expr, partial)
            }
            Some(target) if !matches!(target, Term::Primitive(_)) => {
                self.check_delivery(expr, target, partial)
            }
            _ => self.expr_context_unadapted(expr, expected, partial),
        }
    }

    // An omitted block tail or bare return still delivers a void value.
    // Represent its success injection explicitly, preserving the error ABI.
    fn implicit_error_success(
        &mut self,
        expected: Option<&Term>,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        let Some(target @ Term::ErrorResult { .. }) = expected else {
            return Ok(None);
        };
        let value = n::Expr {
            source: source(span),
            ty: p(P::Void),
            kind: K::Unit,
        };
        self.convert_error_value(value, target, nir::error_results::Conversion::Success, span)
            .map(Some)
    }

    fn expr_context_unadapted(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        // Keep scalar operand recursion off the call/control dispatcher frame.
        let scalar = matches!(
            expr.kind,
            H::Unary(UnOp::Neg | UnOp::Not, _)
                | H::Binary(
                    BinOp::And
                        | BinOp::Or
                        | BinOp::Implies
                        | BinOp::Eq
                        | BinOp::Ne
                        | BinOp::Lt
                        | BinOp::Le
                        | BinOp::Gt
                        | BinOp::Ge
                        | BinOp::Add
                        | BinOp::Sub
                        | BinOp::Mul
                        | BinOp::Div
                        | BinOp::Rem,
                    _,
                    _
                )
        );
        if !scalar {
            return self.expr_context_general(expr, expected, partial);
        }
        let preserve = std::mem::take(&mut self.preserve_effect_value);
        let value = match &expr.kind {
            H::Unary(_, _) => self.unary_expression(expr, expected),
            H::Binary(BinOp::And | BinOp::Or | BinOp::Implies, _, _) => {
                self.logical_expression(expr, expected)
            }
            H::Binary(BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem, _, _) => {
                self.arithmetic_expression(expr, expected)
            }
            _ => self.comparison_expression(expr, expected),
        }?;
        if preserve {
            Ok(value)
        } else {
            self.run_computation(value, expected, expr.span)
        }
    }

    #[inline(never)]
    fn expr_context_general(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        let allow_packed_projection =
            std::mem::replace(&mut self.allow_packed_pointer_projection, false);
        if self.data_consumer_call(expr)?.is_some() {
            return self.check_data_consumer_expression(expr, expected);
        }
        if let H::Application(callee, arguments) = &expr.kind
            && let H::ResolvedDef { def_id, .. } = &callee.kind
            && let Some(owner) = self.package.definition_owner(*def_id)
            && let Some(name) = self.direct_compiler_operation(owner, callee.span)?
        {
            let bound = Expr {
                hir_id: callee.hir_id,
                span: callee.span,
                kind: H::Builtin(name),
            };
            let call = Expr {
                hir_id: expr.hir_id,
                span: expr.span,
                kind: H::Application(&bound, arguments),
            };
            return self.expr_context_general(&call, expected, partial);
        }
        // Inline control retains the delivery position of its ordinary
        // control node. Conditions and unselected branches keep their existing
        // staged checking; only result-producing leaves inherit callee use.
        if let H::InlineControl(inner) = expr.kind {
            if self.comptime_callee_result == Some(expr.hir_id) {
                return self.with_callee_delivery(expr.hir_id, Some(inner.hir_id), |this| {
                    this.expr_context_unadapted(expr, expected, partial)
                });
            }
        }
        let preserve_effect_value = std::mem::take(&mut self.preserve_effect_value);
        // Calls recurse through arguments. Keep that path outside the large
        // general dispatcher frame, including projection and extended calls.
        let value = if intrinsics::is_application(expr) {
            self.intrinsic_expression(expr, expected)
        } else {
            match &expr.kind {
                // Recursive control-flow wrappers must not retain the large
                // general dispatcher frame for each nested source expression.
                H::Block(block) | H::UnsafeBlock(block) => {
                    let is_unsafe = matches!(expr.kind, H::UnsafeBlock(_));
                    if !is_unsafe
                        && block.stmts.is_empty()
                        && block.expr.is_none()
                        && expected == Some(&p(P::Object))
                    {
                        return Ok(n::Expr {
                            source: source(expr.span),
                            ty: p(P::Object),
                            kind: K::Object {
                                names: Vec::new(),
                                fields: Vec::new(),
                            },
                        });
                    }
                    // A block used as a callee delivers its tail in that position;
                    // statements and their arguments remain ordinary expressions.
                    let saved = self.comptime_callee_result;
                    if saved == Some(expr.hir_id) {
                        self.comptime_callee_result = block.expr.map(|tail| tail.hir_id);
                    }
                    if is_unsafe && self.in_program_predicate > 0 {
                        return Err(error(
                            expr.span,
                            "unsafe block is not allowed inside specifications or spec functions",
                        ));
                    }
                    if is_unsafe {
                        self.unsafe_depth = self.unsafe_depth.saturating_add(1);
                    }
                    let result = self.block_context(block, expected, partial);
                    if is_unsafe {
                        self.unsafe_depth = self.unsafe_depth.saturating_sub(1);
                    }
                    self.comptime_callee_result = saved;
                    if is_unsafe {
                        result.map(|body| n::Expr {
                            source: source(expr.span),
                            ty: body.ty.clone(),
                            kind: K::UnsafeScope(Box::new(body)),
                        })
                    } else {
                        result
                    }
                }
                H::ComptimeBlock(block) => {
                    let saved = self.comptime_callee_result;
                    if saved == Some(expr.hir_id) {
                        self.comptime_callee_result = block.expr.map(|tail| tail.hir_id);
                    }
                    let result = if !self.runtime_value_context() {
                        self.block_context(block, expected, partial)
                    } else if self.checking_open_behavior
                        || (self.in_unselected_inline && !self.checking_code_generator)
                    {
                        self.with_staged_input(true, |this| {
                            let checked = this.block_context(block, expected, partial)?;
                            if this.checking_open_behavior {
                                this.check_open_fragment(&checked, expr.span, false)?;
                            } else {
                                this.check_inline_input_availability(
                                    &checked,
                                    &BTreeSet::new(),
                                    expr.span,
                                )?;
                            }
                            Ok(checked)
                        })
                    } else {
                        let (value, ty) = self.required_typed_expression(expr, expected)?;
                        if ty == p(P::Void) {
                            if let Some(expected) = expected {
                                self.require(&p(P::Void), expected, expr.span)?;
                            }
                            Ok(n::Expr {
                                source: source(expr.span),
                                ty: p(P::Void),
                                kind: K::Unit,
                            })
                        } else {
                            let materialized =
                                self.materialize_local_constant(value, ty, expr.span)?;
                            self.splice_value(expr, materialized, expected)
                        }
                    };
                    self.comptime_callee_result = saved;
                    result
                }
                H::If(..) => self.check_ordinary_if_region(expr, expected, partial),
                H::Match(..) => self.check_ordinary_match_region(expr, expected, partial, None),
                H::When(_) => self.check_ordinary_when_region(expr, expected, partial, None),
                H::Application(callee, args) => {
                    self.application_expression_value(expr, callee, args, expected, partial)
                }
                H::ExtendedApplication(callee, args) => {
                    if let Some((ty, index)) = self.variant_target(callee, expected)? {
                        self.with_constructor_inputs(callee, ty, expr.span, |this, ty| {
                            this.construct_named_variant(expr, ty, index, args, expected)
                        })
                    } else if let Some(call) =
                        self.extended_call(expr, callee, args, expected, partial)?
                    {
                        Ok(call)
                    } else {
                        self.construct(expr, callee, args, expected)
                    }
                }
                H::Projection(value, field) => {
                    self.allow_packed_pointer_projection = allow_packed_projection;
                    let result = self.projection_expression(expr, value, field, expected, partial);
                    self.allow_packed_pointer_projection = false;
                    result
                }
                H::Binary(BinOp::Concat, _, _) => self.concat_expression(expr, expected),
                _ => self.expr_context_inner(expr, expected, partial),
            }
        }?;
        if matches!(expr.kind, H::Assign(..) | H::AssignOp(..) | H::Ref(_))
            || matches!(value.kind, K::Closure { .. })
        {
            self.invalidate_staged_storage(&value, expr.span)?;
        }
        let mut value = if preserve_effect_value {
            value
        } else {
            self.run_computation(value, expected, expr.span)?
        };
        if let Some(expected) = expected
            && let Some(widened) = self.widened_pure_callable(&value.ty, expected, expr.span)
        {
            if matches!(
                value.kind,
                K::TraitMethod { .. } | K::AssociatedValue { .. }
            ) {
                let source = value.source;
                value = n::Expr {
                    ty: widened,
                    source,
                    kind: K::Block {
                        statements: vec![],
                        result: Some(Box::new(value)),
                    },
                };
            } else {
                value.ty = widened;
            }
        }
        Ok(value)
    }

    #[inline(never)]
    fn application_expression_value(
        &mut self,
        expr: &Expr<'_>,
        callee: &Expr<'_>,
        args: &[Arg<'_>],
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        if let Some(value) = self.special_application_expression(expr, callee, args, expected)? {
            return Ok(value);
        }
        let quote_head = if let H::NFApplication(head, _) = callee.kind {
            head
        } else {
            callee
        };
        if let H::ResolvedDef { def_id, .. } = quote_head.kind
            && let Some(owner) = self.package.definition_owner(def_id)
        {
            self.check_quote_callable(owner, expr.span)?;
            self.check_spec_callable(owner, expr.span)?;
            if self.is_quote_function(owner) {
                self.record_quote_application(expr.hir_id, expr.span)?;
            }
        }
        if let Some((ty, index)) = self.variant_target(callee, expected)? {
            self.with_constructor_inputs(callee, ty, expr.span, |this, ty| {
                this.construct_variant(expr, ty, index, args, expected)
            })
        } else {
            self.call(expr, callee, args, expected, partial)
        }
    }

    #[inline(never)]
    fn special_application_expression(
        &mut self,
        expr: &Expr<'_>,
        callee: &Expr<'_>,
        args: &[Arg<'_>],
        expected: Option<&Term>,
    ) -> Result<Option<n::Expr>, Error> {
        if let H::Builtin(name) = &callee.kind {
            match name.as_str() {
                "enum_group_paths"
                | "enum_variant_paths"
                | "enum_variant_shapes"
                | "enum_variant_field_names"
                | "enum_variant_field_types"
                | "enum_symbol_values"
                | "enum_bit_width"
                | "enum_bit_base_type"
                | "enum_bit_masks"
                | "enum_bit_values"
                | "enum_bit_offsets"
                | "enum_variant_spans"
                | "enum_variant_attributes"
                | "enum_variant_field_spans" => {
                    return self
                        .enum_reflection_builtin(expr, callee, args, expected)
                        .map(Some);
                }
                "object_concat" | "object_append" | "object_replace" | "object_remove"
                | "object_slice" => {
                    return self
                        .object_edit_builtin(expr, callee, args, expected)
                        .map(Some);
                }
                "object_length" | "object_key" | "object_entry_type" | "object_value"
                | "object_get" => {
                    return self
                        .object_query_builtin(expr, callee, args, expected)
                        .map(Some);
                }
                "build_enum"
                | "build_enum_paths"
                | "build_symbol_enum_paths"
                | "build_bits_enum_paths" => {
                    return self
                        .build_enum_builtin(
                            expr,
                            args,
                            expected,
                            name.as_str() != "build_enum",
                            name.as_str() == "build_symbol_enum_paths",
                            name.as_str() == "build_bits_enum_paths",
                        )
                        .map(Some);
                }
                "build_newtype" => {
                    return self.build_newtype_builtin(expr, args, expected).map(Some);
                }
                "build_struct" => {
                    return self.build_struct_builtin(expr, args, expected).map(Some);
                }
                "newtype_representation" => {
                    return self
                        .newtype_reflection_builtin(expr, args, expected)
                        .map(Some);
                }
                "struct_field_types"
                | "struct_field_names"
                | "struct_field_attributes"
                | "record_field_types"
                | "record_field_names"
                | "struct_field_spans"
                | "record_field_spans" => {
                    return self
                        .struct_reflection_builtin(expr, callee, args, expected)
                        .map(Some);
                }
                "declaration_span" => {
                    return self.span_reflection_builtin(expr, args, expected).map(Some);
                }
                op if memory_specs::is_memory_builtin_op(op) => {
                    return self.memory_builtin_call(expr, op, args, expected).map(Some);
                }
                "struct_field_type"
                | "variant_field_type"
                | "tuple_append_type"
                | "field_ptr"
                | "field_value"
                | "comptime_field_entry"
                | "construct_struct"
                | "tuple_append"
                | "enum_variant_index"
                | "enum_variant_field_ptr"
                | "construct_enum"
                | "comptime_enum_variant_index"
                | "comptime_enum_variant_field_values" => {
                    return self
                        .reflection_op_builtin(expr, name.as_str(), args, expected)
                        .map(Some);
                }
                "list_length" | "list_concat" => {
                    return self.list_builtin(expr, callee, args, expected).map(Some);
                }
                "comptime_integer_div_trunc" | "comptime_integer_rem_trunc" => {
                    if self.runtime_value_context() || self.in_code_body {
                        return Err(error(
                            expr.span,
                            "explicit Integer division requires comptime invocation",
                        ));
                    }
                    let [Arg::Positional(left), Arg::Positional(right)] = args else {
                        return Err(error(
                            expr.span,
                            "explicit Integer division requires two positional Integer operands",
                        ));
                    };
                    let left = self.expr(left, Some(&p(P::Integer)))?;
                    let right = self.expr(right, Some(&p(P::Integer)))?;
                    let ty = if is_never(&left.ty) || is_never(&right.ty) {
                        p(P::Never)
                    } else {
                        p(P::Integer)
                    };
                    if let Some(expected) = expected {
                        self.require_expression(&ty, expected, expr.span)?;
                    }
                    return Ok(Some(n::Expr {
                        source: source(expr.span),
                        ty,
                        kind: K::IntegerBinary {
                            op: if name.as_str() == "comptime_integer_div_trunc" {
                                n::IntegerOp::DivideTrunc
                            } else {
                                n::IntegerOp::RemainderTrunc
                            },
                            left: Box::new(left),
                            right: Box::new(right),
                        },
                    }));
                }
                "comptime_integer_convert" => {
                    if self.runtime_value_context() || self.in_code_body {
                        return Err(error(
                            expr.span,
                            "integer conversion requires comptime invocation",
                        ));
                    }
                    let [Arg::Positional(target), Arg::Positional(value)] = args else {
                        return Err(error(
                            expr.span,
                            "integer conversion requires a Type and an integer",
                        ));
                    };
                    let target = self.type_expr(target)?;
                    let value = self.expr(value, None)?;
                    let ty = if is_never(&value.ty) {
                        p(P::Never)
                    } else {
                        target
                    };
                    if !n::comptime_integer_conversion_valid(&value.ty, &ty) {
                        return Err(error(
                            expr.span,
                            "integer conversion requires concrete integer domains",
                        ));
                    }
                    if let Some(expected) = expected {
                        self.require_expression(&ty, expected, expr.span)?;
                    }
                    return Ok(Some(n::Expr {
                        source: source(expr.span),
                        ty,
                        kind: K::ComptimeIntegerConvert(Box::new(value)),
                    }));
                }
                "comptime_float_convert" => {
                    if self.runtime_value_context() || self.in_code_body {
                        return Err(error(
                            expr.span,
                            "float conversion requires comptime invocation",
                        ));
                    }
                    let [Arg::Positional(target), Arg::Positional(value)] = args else {
                        return Err(error(
                            expr.span,
                            "float conversion requires a Type and a Float",
                        ));
                    };
                    let target = self.type_expr(target)?;
                    let value = self.expr(value, None)?;
                    let ty = if is_never(&value.ty) {
                        p(P::Never)
                    } else {
                        target
                    };
                    if !n::comptime_float_conversion_valid(&value.ty, &ty) {
                        return Err(error(
                            expr.span,
                            "float conversion requires concrete float domains",
                        ));
                    }
                    if let Some(expected) = expected {
                        self.require_expression(&ty, expected, expr.span)?;
                    }
                    return Ok(Some(n::Expr {
                        source: source(expr.span),
                        ty,
                        kind: K::ComptimeFloatConvert(Box::new(value)),
                    }));
                }
                "integer_representation" => {
                    let [Arg::Positional(value)] = args else {
                        return Err(error(
                            expr.span,
                            "integer representation requires one positional integer",
                        ));
                    };
                    let value = self.expr(value, None)?;
                    let ty = if is_never(&value.ty) {
                        p(P::Never)
                    } else {
                        p(P::U128)
                    };
                    if !n::integer_representation_valid(&value.ty, &ty) {
                        return Err(error(
                            expr.span,
                            "integer representation requires a machine integer",
                        ));
                    }
                    if let Some(expected) = expected {
                        self.require_expression(&ty, expected, expr.span)?;
                    }
                    return Ok(Some(n::Expr {
                        source: source(expr.span),
                        ty,
                        kind: K::IntegerRepresentation(Box::new(value)),
                    }));
                }
                "str_byte_length" | "str_byte" | "str_slice" | "str_concat" | "str_from_char"
                | "symbol_byte_length" | "symbol_byte" => {
                    return self.text_builtin(expr, callee, args, expected).map(Some);
                }
                _ => {}
            }
        }
        if let Some((kind, arg)) = self.type_predicate_kind_call(expr)? {
            let operand = self.type_observation_operand(arg)?;
            let ty = p(if is_never(&operand.ty) {
                P::Never
            } else {
                P::Bool
            });
            if let Some(expected) = expected {
                self.require_expression(&ty, expected, expr.span)?;
            }
            return Ok(Some(n::Expr {
                source: source(expr.span),
                ty,
                kind: K::TypeKind {
                    kind,
                    operand: Box::new(operand),
                },
            }));
        }
        if let Some((qualifier, arg)) = self.type_predicate_qualifier_call(expr)? {
            let operand = self.type_observation_operand(arg)?;
            let ty = p(if is_never(&operand.ty) {
                P::Never
            } else {
                P::Bool
            });
            if let Some(expected) = expected {
                self.require_expression(&ty, expected, expr.span)?;
            }
            return Ok(Some(n::Expr {
                source: source(expr.span),
                ty,
                kind: K::TypeQualified {
                    qualifier,
                    operand: Box::new(operand),
                },
            }));
        }
        if let Some(arg) = self.type_predicate_not_sized_call(expr)? {
            let operand = self.type_observation_operand(arg)?;
            if let K::TypeValue(ty) = &operand.kind
                && !is_never(ty)
            {
                self.check_not_sized_operand(ty, arg.span)?;
            }
            let ty = p(if is_never(&operand.ty) {
                P::Never
            } else {
                P::Bool
            });
            if let Some(expected) = expected {
                self.require_expression(&ty, expected, expr.span)?;
            }
            return Ok(Some(n::Expr {
                source: source(expr.span),
                ty,
                kind: K::TypeNotSized {
                    operand: Box::new(operand),
                },
            }));
        }
        if let Some((lhs, rhs)) = self.type_predicate_eq_call(expr)? {
            let left = self.type_observation_operand(lhs)?;
            let right = self.type_observation_operand(rhs)?;
            let ty = p(if is_never(&left.ty) || is_never(&right.ty) {
                P::Never
            } else {
                P::Bool
            });
            if let Some(expected) = expected {
                self.require_expression(&ty, expected, expr.span)?;
            }
            return Ok(Some(n::Expr {
                source: source(expr.span),
                ty,
                kind: K::TypeEqual(Box::new(left), Box::new(right)),
            }));
        }
        if let Some((subject, field)) = self.type_predicate_has_field_call(expr)? {
            let subject = self.type_observation_operand(subject)?;
            let field = self.symbol_observation_operand(field)?;
            let ty = p(if is_never(&subject.ty) || is_never(&field.ty) {
                P::Never
            } else {
                P::Bool
            });
            if let Some(expected) = expected {
                self.require_expression(&ty, expected, expr.span)?;
            }
            return Ok(Some(n::Expr {
                source: source(expr.span),
                ty,
                kind: K::TypeHasField {
                    subject: Box::new(subject),
                    field: Box::new(field),
                },
            }));
        }
        if let Some((subject, field)) = self.type_predicate_field_type_call(expr)? {
            let subject = self.type_observation_operand(subject)?;
            let field = self.symbol_observation_operand(field)?;
            let ty = if is_never(&subject.ty) || is_never(&field.ty) {
                p(P::Never)
            } else {
                Term::Optional(Box::new(p(P::Type)))
            };
            if let Some(expected) = expected {
                self.require_expression(&ty, expected, expr.span)?;
            }
            return Ok(Some(n::Expr {
                source: source(expr.span),
                ty,
                kind: K::TypeFieldType {
                    subject: Box::new(subject),
                    field: Box::new(field),
                },
            }));
        }
        if let Some((query, arg, field)) = self.type_layout_query_call(expr)? {
            let subject_op = self.type_observation_operand(arg)?;
            let (operand, never_operand) = if let Some(field_expr) = field {
                let field_op = self.expr(field_expr, Some(&p(P::Symbol)))?;
                let never = is_never(&subject_op.ty) || is_never(&field_op.ty);
                let tuple = n::Expr {
                    source: source(expr.span),
                    ty: Term::Tuple(vec![subject_op.ty.clone(), field_op.ty.clone()]),
                    kind: K::Tuple(vec![subject_op, field_op]),
                };
                (tuple, never)
            } else {
                let never = is_never(&subject_op.ty);
                (subject_op, never)
            };
            let ty = if never_operand {
                p(P::Never)
            } else {
                query.return_type()
            };
            if let Some(expected) = expected {
                self.require_expression(&ty, expected, expr.span)?;
            }
            return Ok(Some(n::Expr {
                source: source(expr.span),
                ty,
                kind: K::TypeLayout {
                    query,
                    operand: Box::new(operand),
                },
            }));
        }
        Ok(None)
    }

    fn type_observation_operand(&mut self, arg: &Expr<'_>) -> Result<n::Expr, Error> {
        if self.runtime_value_context() {
            let ty = self.type_expr(arg)?;
            self.validate_bit_packed_use(&ty, arg.span)?;
            return Ok(n::Expr {
                source: source(arg.span),
                ty: p(P::Type),
                kind: K::TypeValue(ty),
            });
        }
        let operand = self.expr(arg, Some(&p(P::Type)))?;
        if !matches!(operand.kind, K::TypeValue(_))
            && operand.ty == p(P::Type)
            && let Some(ty) = self.checked_normal_input_in(&operand, &BTreeMap::new(), arg.span)?
            && ty.sort() == Sort::Type
        {
            self.validate_bit_packed_use(&ty, arg.span)?;
            return Ok(n::Expr {
                source: operand.source,
                ty: p(P::Type),
                kind: K::TypeValue(ty),
            });
        }
        Ok(operand)
    }

    pub(super) fn symbol_observation_operand(&mut self, arg: &Expr<'_>) -> Result<n::Expr, Error> {
        let operand = self.expr(arg, Some(&p(P::Symbol)))?;
        if let H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id) = &arg.kind
            && let Some((Term::Symbol(s), _)) = self.input_facts.value_identity(&local(*id))
        {
            return Ok(n::Expr {
                source: operand.source,
                ty: p(P::Symbol),
                kind: K::Literal(n::Literal::Symbol(s.to_string())),
            });
        }
        let generator_id = match (&arg.kind, &operand.kind) {
            (H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id), _) => Some(local(*id)),
            (_, K::Local(id)) => Some(*id),
            _ => None,
        };
        if let Some(id) = generator_id
            && let Some(Some(known)) = self.generator_data.get(&id)
        {
            let resolved = match &known.kind {
                K::Literal(n::Literal::Symbol(s)) => Some(s.clone()),
                K::ComptimeValue(Term::Symbol(s)) | K::TypeValue(Term::Symbol(s)) => {
                    Some(s.to_string())
                }
                _ => None,
            };
            if let Some(s) = resolved {
                return Ok(n::Expr {
                    source: operand.source,
                    ty: p(P::Symbol),
                    kind: K::Literal(n::Literal::Symbol(s)),
                });
            }
        }
        if !matches!(
            operand.kind,
            K::TypeValue(_) | K::Literal(n::Literal::Symbol(_))
        ) && operand.ty == p(P::Symbol)
            && let Some(term) =
                self.checked_normal_input_in(&operand, &BTreeMap::new(), arg.span)?
        {
            return Ok(n::Expr {
                source: operand.source,
                ty: p(P::Symbol),
                kind: match term {
                    Term::Symbol(sym) => K::Literal(n::Literal::Symbol(sym.to_string())),
                    other if other.check_scope(&[]).is_ok() => K::ComptimeValue(other),
                    _ => return Ok(operand),
                },
            });
        }
        Ok(operand)
    }

    pub(super) fn symbol_type_term(&mut self, arg: &Expr<'_>) -> Result<Term, Error> {
        if let H::Lit(hir::Lit {
            kind: hir::LitKind::Symbol(sym),
            ..
        }) = &arg.kind
        {
            return Ok(Term::Symbol(sym.as_str().into()));
        }
        if let H::ResolvedLocal(_, id) = &arg.kind
            && let Some((sym, _)) = self.input_facts.value_identity(&local(*id))
        {
            return Ok(sym.clone());
        }
        let operand = self.expr(arg, Some(&p(P::Symbol)))?;
        if let K::Literal(n::Literal::Symbol(sym)) = &operand.kind {
            return Ok(Term::Symbol(sym.as_str().into()));
        }
        if let K::ComptimeValue(term) = &operand.kind {
            return Ok(term.clone());
        }
        if let Some(term) = self.checked_normal_input_in(&operand, &BTreeMap::new(), arg.span)? {
            return Ok(term);
        }
        let allow_staged = self.in_unselected_inline
            || self.checking_open_behavior
            || self.in_staged_input
            || self.describing_open_call
            || matches!(&arg.kind, H::ResolvedLocal(_, id) if self.open_staged_locals.contains(&local(*id)));
        if allow_staged {
            if self.checking_open_behavior {
                self.check_open_fragment(&operand, arg.span, false)?;
            } else {
                self.check_inline_input_availability(&operand, &BTreeSet::new(), arg.span)?;
            }
            let symbol = if let Some(symbol) =
                self.deferred_definition_input(arg.hir_id.owner, &operand, arg.span)?
            {
                symbol
            } else {
                let binder = self.fresh_value_binder(arg.hir_id.owner, arg.span)?;
                self.definition_refinements
                    .staged_values
                    .push((binder.declaration, p(P::Symbol)));
                Term::Rigid {
                    declaration: binder.declaration,
                    sort: binder.sort,
                }
            };
            if let H::ResolvedLocal(_, id) = arg.kind {
                let binding = local(id);
                if self.locals.contains_key(&binding) {
                    self.input_facts
                        .values
                        .insert(binding, (symbol.clone(), p(P::Symbol)));
                }
            }
            return Ok(symbol);
        }
        Err(error(arg.span, "expected a compile-time Symbol field name"))
    }

    pub(super) fn usize_type_term(
        &mut self,
        arg: &Expr<'_>,
        checked: &n::Expr,
    ) -> Result<Term, Error> {
        if let K::ComptimeValue(term) = &checked.kind {
            return Ok(term.clone());
        }
        if let K::Literal(n::Literal::UnsignedInteger(v)) = &checked.kind {
            return Ok(Term::Integer(comptime_runtime::Integer::from_u128(*v)));
        }
        if let Some(term) = self.checked_normal_input_in(checked, &BTreeMap::new(), arg.span)? {
            return Ok(term);
        }
        Err(error(arg.span, "expected a compile-time usize index"))
    }
}

#[derive(Clone, Debug)]
pub(in crate::program) struct CheckedQuoteFnArm {
    pub owner: OwnerId,
    pub template_owner: OwnerId,
    pub type_parameters: Vec<DeclarationId>,
    pub applied_args: Option<Vec<Term>>,
    pub scrutinee_ty: Term,
    pub contextual_parameters: Vec<(hir::Symbol, n::LocalId, Term)>,
    pub result_ty: Term,
    pub pattern: n::Pattern,
    pub body: n::Expr,
    pub span: Span,
}

impl std::fmt::Display for CheckedQuoteFnArm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(checked-quote-fn-arm (owner {}) (template {}) (scrutinee {}) (result {}) (pattern {}) (body {}))",
            self.owner,
            self.template_owner,
            self.scrutinee_ty,
            self.result_ty,
            self.pattern,
            self.body
        )
    }
}

impl Checker<'_, '_> {
    pub(super) fn with_program_predicate<R>(&mut self, check: impl FnOnce(&mut Self) -> R) -> R {
        self.in_program_predicate = self.in_program_predicate.saturating_add(1);
        let result = check(self);
        self.in_program_predicate = self.in_program_predicate.saturating_sub(1);
        result
    }

    /// Enter a specification-only context (`spec fn` body, `outcomes`, or `&r T`
    /// reachability target) which constructs verification specs rather than
    /// runtime memory operations and is exempt from runtime `Copy` deref limits.
    pub(super) fn with_spec_context<R>(&mut self, check: impl FnOnce(&mut Self) -> R) -> R {
        self.in_spec_context = self.in_spec_context.saturating_add(1);
        let result = self.with_program_predicate(check);
        self.in_spec_context = self.in_spec_context.saturating_sub(1);
        result
    }

    pub(super) fn is_spec_function(&self, owner: OwnerId) -> bool {
        self.package.item(owner).is_some_and(|item| {
            matches!(
                &item.kind,
                ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig)
                    if sig.modifiers.is_spec
            )
        })
    }

    pub(super) fn check_spec_callable(&self, owner: OwnerId, span: Span) -> Result<(), Error> {
        if self.is_spec_function(owner) && self.in_program_predicate == 0 {
            return Err(error(
                span,
                "spec function can only be used in specifications or other spec functions",
            ));
        }
        Ok(())
    }

    pub(super) fn zero_for_integer_type(
        &self,
        ty: &Term,
        source: n::SourceRange,
        span: Span,
    ) -> Result<n::Expr, Error> {
        let literal = match ty {
            Term::Primitive(primitive) => {
                if let Some((signed, _)) = primitive.fixed_integer_layout() {
                    if signed {
                        n::Literal::SignedInteger(0)
                    } else {
                        n::Literal::UnsignedInteger(0)
                    }
                } else {
                    match primitive {
                        P::Isize => n::Literal::SignedInteger(0),
                        P::Usize => n::Literal::UnsignedInteger(0),
                        P::Integer => n::Literal::Integer("0".into()),
                        _ => {
                            return Err(error(
                                span,
                                "decreases metric must be an integer expression",
                            ));
                        }
                    }
                }
            }
            _ => {
                return Err(error(
                    span,
                    "decreases metric must be an integer expression",
                ));
            }
        };
        Ok(n::Expr {
            source,
            ty: ty.clone(),
            kind: K::Literal(literal),
        })
    }

    pub(super) fn validate_spec_body(&self, body: &n::Expr, span: Span) -> Result<(), Error> {
        let mut fuel = 200_000usize;
        self.validate_spec_body_inner(body, span, false, &mut fuel)
    }

    pub(super) fn validate_spec_body_allow_static_snapshot(
        &self,
        body: &n::Expr,
        span: Span,
    ) -> Result<(), Error> {
        let mut fuel = 200_000usize;
        self.validate_spec_body_inner(body, span, true, &mut fuel)
    }

    fn validate_spec_body_inner(
        &self,
        body: &n::Expr,
        span: Span,
        allow_static_root: bool,
        fuel: &mut usize,
    ) -> Result<(), Error> {
        let mut nested: Vec<&n::Expr> = Vec::new();
        nir::visit::expression_pruned(body, fuel, |node, _| -> Result<bool, String> {
            let is_memory_spec_node =
                matches!(node.ty, Term::Primitive(P::MemoryView | P::MemoryEffect))
                    || matches!(
                        node.kind,
                        K::MemoryCellView(_)
                            | K::MemoryRefCellView { .. }
                            | K::MemoryViewRoot(_)
                            | K::MemoryViewUnion(_)
                            | K::MemoryViewEmpty
                            | K::MemoryStrView(_)
                            | K::MemoryAddrPtr(_)
                            | K::MemoryEffectAtomic { .. }
                            | K::MemoryEffectJoin(..)
                            | K::MemorySeparated(..)
                    );
            if !allow_static_root && is_memory_spec_node {
                nested.push(node);
                return Ok(false);
            }
            match &node.kind {
                K::UnsafeScope(_) => {
                    return Err("unsafe block is not allowed inside spec function".into());
                }
                K::WritePointer { .. } | K::BitWritePointer { .. } => {
                    return Err(
                        "pointer mutation operations are not allowed inside spec function".into(),
                    );
                }
                K::StaticAddress(_) => {
                    if !allow_static_root {
                        return Err(
                            "static mutable addresses are not allowed inside spec function".into(),
                        );
                    }
                }
                K::Loop { .. } => {
                    return Err("loops are not allowed inside spec function".into());
                }
                K::Intrinsic { .. } => {
                    return Err("intrinsics are not allowed inside spec function".into());
                }
                K::EffectRequest { .. }
                | K::EffectComputation { .. }
                | K::EffectResume(_)
                | K::EffectHandle { .. }
                | K::EffectRun { .. } => {
                    return Err("algebraic effects are not allowed inside spec function".into());
                }
                K::DynCall { .. } => {
                    return Err("dynamic calls are not allowed inside spec function".into());
                }
                K::Call { callee, .. } => {
                    let allowed_spec = match &callee.kind {
                        K::Function(decl_id)
                        | K::FunctionInstance {
                            declaration: decl_id,
                            ..
                        } => {
                            self.safety_contracts.is_spec(*decl_id)
                                || self
                                    .source_declarations
                                    .owner(*decl_id)
                                    .is_some_and(|owner| {
                                        self.is_spec_function(owner)
                                            || self.package.item(owner).is_some_and(|item| {
                                                matches!(
                                                    &item.kind,
                                                    ItemKind::Fn(sig, _)
                                                        | ItemKind::Case(sig, _)
                                                        | ItemKind::FnDeclaration(sig)
                                                        if sig.modifiers.is_pure
                                                )
                                            })
                                    })
                                || matches!(callee.ty, Term::PureFunction(_))
                        }
                        K::TraitMethod {
                            interface, member, ..
                        } => {
                            self.checked_traits
                                .iter()
                                .find(|t| t.declaration == *interface)
                                .and_then(|t| t.methods.iter().find(|m| m.declaration == *member))
                                .is_some_and(|m| m.is_spec || m.pure)
                                || matches!(callee.ty, Term::PureFunction(_))
                        }
                        _ => matches!(callee.ty, Term::PureFunction(_)),
                    };
                    if !allowed_spec {
                        return Err(
                            "spec function cannot call runtime or effectful functions".into()
                        );
                    }
                }
                _ => {}
            }
            Ok(true)
        })
        .map_err(|msg| error(span, msg))?;
        for sub in nested {
            self.validate_spec_body_inner(sub, span, true, fuel)?;
        }
        Ok(())
    }

    fn ensure_spec_function(
        &mut self,
        owner: OwnerId,
        span: Span,
    ) -> Result<Option<n::Function>, Error> {
        if let Some(cached) = self.spec_functions.get(&owner) {
            return Ok(Some(cached.clone()));
        }
        if !self.is_spec_function(owner) {
            return Ok(None);
        }
        if !self.active_spec_functions.insert(owner) {
            return Err(error(
                span,
                "recursive spec function cannot be unfolded in predicate",
            ));
        }
        let checked = (|| -> Result<n::Function, Error> {
            self.ensure_signature(owner, span)?;
            let signature = self.signatures[&owner].clone();
            let function = self.check_source_function(
                owner,
                signature,
                function_bodies::SourceBody::Package,
                span,
            )?;
            Ok(function)
        })();
        self.active_spec_functions.remove(&owner);
        let function = checked?;
        self.spec_functions.insert(owner, function.clone());
        Ok(Some(function))
    }

    pub(super) fn maybe_unfold_spec_call(
        &mut self,
        expr: n::Expr,
        span: Span,
    ) -> Result<n::Expr, Error> {
        if self.in_program_predicate == 0 {
            return Ok(expr);
        }
        // Preserve MemoryView / MemoryEffect spec function calls as symbolic
        // NIR calls so program_verification enforces encapsulation boundaries
        // and unfolds only where permitted.
        if matches!(expr.ty, Term::Primitive(P::MemoryView | P::MemoryEffect)) {
            return Ok(expr);
        }
        let K::Call {
            callee,
            arguments,
            env_arguments,
            ..
        } = &expr.kind
        else {
            return Ok(expr);
        };
        if !env_arguments.is_empty() {
            return Ok(expr);
        }
        let K::Function(decl_id) = callee.kind else {
            return Ok(expr);
        };
        let Some(owner) = self.source_declarations.owner(decl_id) else {
            return Ok(expr);
        };
        if !self.is_spec_function(owner) {
            return Ok(expr);
        }
        let Some(spec_fn) = self.ensure_spec_function(owner, span)? else {
            return Ok(expr);
        };
        if !spec_fn.interface.type_parameters.is_empty()
            || !spec_fn.interface.env_parameters.is_empty()
            || arguments.len() != spec_fn.interface.parameters.len()
        {
            return Ok(expr);
        }
        let mut remap = BTreeMap::new();
        let mut seen_params = BTreeSet::new();
        let mut statements = Vec::with_capacity(
            spec_fn.interface.parameters.len() + spec_fn.interface.preconditions.len(),
        );
        let call_source = expr.source;
        let ty = expr.ty.clone();
        let K::Call { arguments, .. } = expr.kind else {
            unreachable!()
        };
        for arg in arguments {
            let Some(&param_id) = spec_fn.interface.parameters.get(arg.parameter) else {
                return Err(error(span, "invalid argument index in spec function call"));
            };
            if !seen_params.insert(arg.parameter) {
                return Err(error(span, "duplicate argument in spec function call"));
            }
            let fresh = self.spread_binding(span)?;
            remap.insert(param_id, fresh);
            statements.push(n::Expr {
                source: arg.value.source,
                ty: p(P::Void),
                kind: K::Let {
                    binding: fresh,
                    value: Box::new(arg.value),
                },
            });
        }
        let mut declared_locals = BTreeSet::new();
        let mut visit_fuel = 100_000usize;
        nir::visit::expression(
            &spec_fn.body,
            &mut visit_fuel,
            |node, _| -> Result<(), String> {
                match &node.kind {
                    K::Let { binding, .. } => {
                        declared_locals.insert(*binding);
                    }
                    K::LetPattern { pattern, .. } => {
                        collect_pattern_bindings(pattern, &mut declared_locals);
                    }
                    K::Match { arms, .. } => {
                        for arm in arms {
                            collect_pattern_bindings(&arm.pattern, &mut declared_locals);
                        }
                    }
                    _ => {}
                }
                Ok(())
            },
        )
        .map_err(|_| {
            error(
                span,
                "spec function body exceeds unfolding complexity budget",
            )
        })?;
        for local_id in declared_locals {
            if !remap.contains_key(&local_id) {
                remap.insert(local_id, self.spread_binding(span)?);
            }
        }
        let mut remaining = 50_000usize;
        for precondition in spec_fn.interface.preconditions {
            let mut pred = precondition;
            nir::contracts::remap_predicate_metered(&mut pred, &remap, &mut remaining)
                .map_err(|msg| error(span, msg))?;
            statements.push(n::Expr {
                source: pred.source,
                ty: p(P::Void),
                kind: K::RequirePredicate(Box::new(pred)),
            });
        }
        let mut body = spec_fn.body;
        nir::contracts::remap_predicate_metered(&mut body, &remap, &mut remaining)
            .map_err(|msg| error(span, msg))?;
        Ok(n::Expr {
            source: call_source,
            ty,
            kind: K::CallPreparation {
                statements,
                result: Some(Box::new(body)),
            },
        })
    }
}

fn collect_pattern_bindings(pattern: &n::Pattern, out: &mut BTreeSet<n::LocalId>) {
    let mut stack = vec![pattern];
    while let Some(pat) = stack.pop() {
        match pat {
            n::Pattern::Binding { binding, inner } | n::Pattern::Observe { binding, inner } => {
                out.insert(*binding);
                stack.push(inner);
            }
            n::Pattern::Remap { pattern, bindings } => {
                for (from, to) in bindings {
                    out.insert(*from);
                    out.insert(*to);
                }
                stack.push(pattern);
            }
            n::Pattern::OptionalPresent(inner) | n::Pattern::ErrorResult { inner, .. } => {
                stack.push(inner);
            }
            n::Pattern::Guard { pattern, .. } => stack.push(pattern),
            n::Pattern::Then { first, next, .. } => {
                stack.push(first);
                stack.push(next);
            }
            n::Pattern::Tuple(items)
            | n::Pattern::Record { fields: items, .. }
            | n::Pattern::AnonymousRecord { fields: items, .. }
            | n::Pattern::Or(items)
            | n::Pattern::Variant { fields: items, .. } => stack.extend(items),
            _ => {}
        }
    }
}

fn is_numeric_literal(expr: &Expr<'_>) -> bool {
    let expr = match &expr.kind {
        H::Unary(UnOp::Neg, inner) => *inner,
        _ => expr,
    };
    matches!(
        expr.kind,
        H::Lit(hir::Lit {
            kind: hir::LitKind::Integer(_) | hir::LitKind::Float(_),
            ..
        })
    )
}

fn is_float_literal(expr: &Expr<'_>) -> bool {
    let expr = match &expr.kind {
        H::Unary(UnOp::Neg, inner) => *inner,
        _ => expr,
    };
    matches!(
        expr.kind,
        H::Lit(hir::Lit {
            kind: hir::LitKind::Float(_),
            ..
        })
    )
}

fn strip_pure_callable_qualifier(ty: &Term) -> Option<Term> {
    match ty {
        Term::PureFunction(inner) => Some((**inner).clone()),
        Term::Closure {
            environment,
            signature,
        } => strip_pure_callable_qualifier(signature).map(|signature| Term::Closure {
            environment: environment.clone(),
            signature: Box::new(signature),
        }),
        Term::ContextualClosure { context, signature } => strip_pure_callable_qualifier(signature)
            .map(|signature| Term::ContextualClosure {
                context: context.clone(),
                signature: Box::new(signature),
            }),
        _ => None,
    }
}

impl Checker<'_, '_> {
    pub(in crate::program) fn check_closure_environment_binding_value(
        &mut self,
        value: &Expr<'_>,
        expected_ty: Option<&Term>,
        comptime_body: bool,
    ) -> Result<(), Error> {
        let captures = std::mem::take(&mut self.captures);
        let locals = self.locals.clone();
        let saved_control = std::mem::take(&mut self.control);
        self.control.loops = saved_control.loops.clone();
        let active_env_parameters = self.active_env_parameters.clone();
        let local_runtime_deliveries = self.local_runtime_deliveries.clone();
        let input_facts = self.input_facts.clone();
        let immutable = self.immutable.clone();
        let observing = std::mem::replace(&mut self.observing_type, true);
        let checked = (|| {
            let in_comptime_owner = self
                .signature_owner
                .and_then(|owner| self.package.item(owner))
                .is_some_and(|item| {
                    matches!(
                        &item.kind,
                        ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig)
                            if sig.modifiers.is_comptime
                    )
                });
            if comptime_body
                && !in_comptime_owner
                && !self.in_required_comptime
                && !self.in_staged_input
            {
                self.locals.clear();
            }
            if let Some(owner) = self.signature_owner
                && let Some(item) = self.package.item(owner)
                && let ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig) =
                    &item.kind
            {
                if let Some(domains) = self.signature_domains.get(&owner).cloned() {
                    for (param, (sort, domain)) in sig.params.iter().zip(domains) {
                        if comptime_body && sort == Sort::Runtime {
                            continue;
                        }
                        if let Some(domain) = domain {
                            let param_local = local(param.hir_id);
                            if self.locals.get(&param_local).is_none() {
                                self.locals.insert(param_local, domain);
                            }
                        }
                    }
                }
                if !comptime_body
                    && !sig.modifiers.is_comptime
                    && !sig.modifiers.is_normal_form_head
                    && let Some(type_params) = self.type_parameters.get(&owner).cloned()
                    && let Ok(domains) = self.trait_domains(owner)
                {
                    for (decl_id, domain) in type_params.iter().zip(domains) {
                        if let Term::Lift(inner) = domain
                            && !self.active_env_parameters.contains_key(decl_id)
                        {
                            let inner_ty = self.callable_input_view(&inner, value.span)?;
                            let binding = self.spread_binding(value.span)?;
                            self.locals.insert(binding, inner_ty.clone());
                            self.immutable.insert(binding);
                            self.active_env_parameters
                                .insert(*decl_id, (binding, inner_ty));
                        }
                    }
                }
            }
            if comptime_body {
                self.with_staged_input(true, |this| this.expr(value, expected_ty))
            } else {
                self.expr(value, expected_ty)
            }
        })();
        self.observing_type = observing;
        self.immutable = immutable;
        self.input_facts = input_facts;
        self.local_runtime_deliveries = local_runtime_deliveries;
        self.active_env_parameters = active_env_parameters;
        self.control = saved_control;
        self.locals = locals;
        self.captures = captures;
        checked.map(|_| ())
    }
}
