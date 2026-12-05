//! Incremental upstream body and open-definition caching during elaboration.
//!
//! Pre-contract-inheritance upstream bodies and open definitions are recorded
//! only when all global side-state mutations outside deterministic per-item
//! deltas (`match_plans`, `safety_contracts.{levels,decreases,predicate_roles}`,
//! and exact-base `next_temporary_binding` allocations) are absent.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

/// Pre-elaborated NIR function body and deterministic per-body side outputs.
#[derive(Clone, Debug, PartialEq)]
pub struct CachedUpstreamFunction {
    pub function: std::sync::Arc<n::Function>,
    pub is_template_behavior: bool,
    pub is_spec: bool,
    pub match_plans: Vec<(n::MatchPlanKey, n::MatchPlan)>,
    pub safety_level: Option<n::SafetyLevel>,
    pub decreases: Option<Vec<n::Expr>>,
    pub predicate_roles: Vec<(n::SourceRange, n::PredicateRole)>,
    pub expansion_sources_base: usize,
    pub added_expansion_sources: Vec<n::ExpansionSource>,
    pub temp_binding_base: u32,
    pub temp_binding_delta: u32,
    pub added_generated_functions: Vec<n::Function>,
    pub generated_next_base: u32,
    pub generated_next_delta: u32,
    pub def_identity_base: u32,
    pub def_identity_delta: u32,
    pub def_identity_escapes: bool,
}

/// Pre-checked open definition state and its deterministic side outputs.
#[derive(Clone, PartialEq)]
pub(super) struct CachedOpenDefinition {
    initial_owner: OwnerId,
    initial_requires_open: bool,
    initial_input_domains: Vec<(Sort, Option<Term>)>,
    initial_declared_signature: Option<Term>,
    initial_type_parameters: Vec<DeclarationId>,
    initial_requirements: Vec<n::TypePredicate>,
    initial_capabilities: Vec<n::TraitRequirement>,
    initial_result_guarantees: Option<(DeclarationId, Vec<n::TypePredicate>)>,
    initial_defaults: Vec<(usize, n::Expr)>,
    checked_outcome: open_functions::CheckedOpenOutcome,
    ordinary_behavior_function: Option<n::Function>,
    match_plans: Vec<(n::MatchPlanKey, n::MatchPlan)>,
    safety_level: Option<n::SafetyLevel>,
    decreases: Option<Vec<n::Expr>>,
    predicate_roles: Vec<(n::SourceRange, n::PredicateRole)>,
    expansion_sources_base: usize,
    added_expansion_sources: Vec<n::ExpansionSource>,
    temp_binding_base: u32,
    temp_binding_delta: u32,
    added_generated_functions: Vec<n::Function>,
    generated_next_base: u32,
    generated_next_delta: u32,
    def_identity_base: u32,
    def_identity_delta: u32,
    def_identity_escapes: bool,
}

impl std::fmt::Debug for CachedOpenDefinition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedOpenDefinition")
            .field("initial_requires_open", &self.initial_requires_open)
            .field(
                "has_ordinary_behavior",
                &self.ordinary_behavior_function.is_some(),
            )
            .field("match_plans", &self.match_plans.len())
            .field("predicate_roles", &self.predicate_roles.len())
            .field("temp_binding_base", &self.temp_binding_base)
            .field("temp_binding_delta", &self.temp_binding_delta)
            .finish()
    }
}

/// Elaborated upstream function bodies and open definitions reusable across compiles.
#[derive(Clone, Debug, Default)]
pub struct CachedUpstreamBodies {
    pub functions: BTreeMap<DeclarationId, CachedUpstreamFunction>,
    pub(super) open_definitions: BTreeMap<DeclarationId, CachedOpenDefinition>,
    /// Stage 5 HIR semantic hashes (`header_hash`, `body_hash`, `transparency`)
    /// keyed by canonical [`DeclarationId`].
    pub item_hashes: BTreeMap<DeclarationId, hir::HirItemHash>,
    /// Fine-grained `build.*` configuration keys actually read during
    /// elaboration/comptime evaluation of this compilation.
    pub tracked_build_keys: BTreeSet<String>,
    /// Pre-computed concrete dispatch instances for the verified upstream
    /// package prefix, avoiding re-draining upstream functions and impls on
    /// downstream-only edits.
    pub upstream_dispatch: Option<crate::materialization::CachedUpstreamDispatch>,
}

impl CachedUpstreamBodies {
    pub fn is_empty(&self) -> bool {
        self.functions.is_empty()
            && self.open_definitions.is_empty()
            && self.upstream_dispatch.is_none()
    }
}

/// Controls incremental upstream skip gates and multi-threaded verification.
#[derive(Clone, Debug, Default)]
pub struct IncrementalOptions {
    /// Semantic package identities whose source declarations and implementations
    /// already passed contract inheritance, purity, and machine-flow checks in
    /// the upstream base.
    pub verified_upstream_packages: BTreeSet<u64>,
    /// Pre-elaborated source function bodies and open definitions for verified
    /// upstream declarations.
    pub cached_upstream_bodies: Option<std::sync::Arc<CachedUpstreamBodies>>,
    /// Semantic upstream package identities whose upstream bodies/open definitions
    /// may be recorded for reuse after all checks succeed.
    pub record_upstream_packages: BTreeSet<u64>,
    /// Worker count for parallel verification passes (`None` uses default).
    pub jobs: Option<usize>,
    /// Stage 5 HIR semantic hashes from the previous compilation for Early Cutoff diffing.
    pub item_hashes: BTreeMap<DeclarationId, hir::HirItemHash>,
    /// Fine-grained `build.*` configuration keys tracked from prior compilation.
    pub tracked_build_keys: BTreeSet<String>,
}

/// Stage 5 classification of how a single top-level declaration changed between
/// two HIR snapshots (`docs/compilation/incremental-architecture.md` §二.2 Stage 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HirChangeKind {
    /// Header hash or transparency changed (or item added/removed): invalidates
    /// downstream `ExportSlot` / `ImplSlot` / signature consumers.
    HeaderChanged,
    /// Header hash unchanged, body hash changed on a `Transparent` item
    /// (`comptime fn`, `quote fn`, `inline fn`, generic fn, private fn,
    /// `const`, `typealias`): pushes `MaybeDirty` downstream while permitting
    /// secondary result-level Early Cutoff when evaluated outputs match.
    TransparentBodyChanged,
    /// Header hash unchanged, body hash changed on an `Opaque` item (ordinary
    /// non-generic `pub fn` or non-generic runtime `impl` method): triggers
    /// strong Early Cutoff so downstream stays `Clean`.
    OpaqueBodyChanged,
}

impl std::fmt::Display for HirChangeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::HeaderChanged => "header-changed",
            Self::TransparentBodyChanged => "transparent-body-changed",
            Self::OpaqueBodyChanged => "opaque-body-changed",
        })
    }
}

/// Result of Stage 5 HIR semantic diffing across two package snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HirChangeSet {
    /// Items whose header changed, transparency changed, or that were added/removed.
    pub header_changed: BTreeSet<DeclarationId>,
    /// Transparent items whose body changed with an unchanged header
    /// (push `MaybeDirty`, allow secondary result-level Early Cutoff).
    pub transparent_body_changed: BTreeSet<DeclarationId>,
    /// Opaque items whose body changed with an unchanged header
    /// (strong Early Cutoff: downstream stays `Clean`).
    pub opaque_body_changed: BTreeSet<DeclarationId>,
    /// Items whose header, body, and transparency are all identical.
    pub unchanged: BTreeSet<DeclarationId>,
}

impl HirChangeSet {
    /// Returns `true` if no declaration changed in header or body.
    pub fn is_empty(&self) -> bool {
        self.header_changed.is_empty()
            && self.transparent_body_changed.is_empty()
            && self.opaque_body_changed.is_empty()
    }

    /// Return the Stage 5 change classification for `id`, or `None` if unchanged/absent.
    pub fn classify(&self, id: DeclarationId) -> Option<HirChangeKind> {
        if self.header_changed.contains(&id) {
            Some(HirChangeKind::HeaderChanged)
        } else if self.transparent_body_changed.contains(&id) {
            Some(HirChangeKind::TransparentBodyChanged)
        } else if self.opaque_body_changed.contains(&id) {
            Some(HirChangeKind::OpaqueBodyChanged)
        } else {
            None
        }
    }

    /// Returns `true` iff `id` triggers strong Early Cutoff (downstream stays `Clean`).
    pub fn triggers_strong_cutoff(&self, id: DeclarationId) -> bool {
        self.opaque_body_changed.contains(&id)
    }

    /// Returns `true` iff `id` must push `MaybeDirty` to downstream consumers.
    pub fn pushes_maybe_dirty(&self, id: DeclarationId) -> bool {
        self.header_changed.contains(&id) || self.transparent_body_changed.contains(&id)
    }

    /// Returns `true` when secondary result-level Early Cutoff succeeds for a
    /// `TransparentBodyChanged` item (its evaluated/inferred result fingerprint matches).
    pub fn secondary_cutoff_matches(old_result_fp: [u8; 32], new_result_fp: [u8; 32]) -> bool {
        old_result_fp == new_result_fp
    }

    /// Push Stage 5 dirty propagation into a [`query::PushPullEngine`]:
    /// - `header_changed` and `transparent_body_changed` push `MaybeDirty` to dependents.
    /// - `opaque_body_changed` triggers strong Early Cutoff and does NOT push `MaybeDirty`
    ///   to downstream consumers (they remain `Clean`).
    pub fn apply_to_push_pull(
        &self,
        engine: &query::PushPullEngine,
        mut slot_for: impl FnMut(DeclarationId) -> query::SlotKey,
    ) {
        for &id in self
            .header_changed
            .iter()
            .chain(self.transparent_body_changed.iter())
        {
            engine.push_dirty(&slot_for(id));
        }
    }
}

impl std::fmt::Display for HirChangeSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(hir-change-set (header-changed")?;
        for id in &self.header_changed {
            write!(f, " {id}")?;
        }
        f.write_str(") (transparent-body-changed")?;
        for id in &self.transparent_body_changed {
            write!(f, " {id}")?;
        }
        f.write_str(") (opaque-body-changed")?;
        for id in &self.opaque_body_changed {
            write!(f, " {id}")?;
        }
        f.write_str(") (unchanged")?;
        for id in &self.unchanged {
            write!(f, " {id}")?;
        }
        f.write_str("))")
    }
}

/// Compute Stage 5 HIR semantic hashes for every owner in `package`, keyed by
/// canonical [`DeclarationId`].
pub fn compute_package_item_hashes(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
) -> BTreeMap<DeclarationId, hir::HirItemHash> {
    hir::hash::hash_package_items(package)
        .into_iter()
        .map(|(owner, item_hash)| (declaration(package, package_identities, owner), item_hash))
        .collect()
}

/// Diff two Stage 5 HIR hash maps into [`HirChangeSet`], classifying every item
/// into `HeaderChanged`, `TransparentBodyChanged`, `OpaqueBodyChanged`, or unchanged.
pub fn diff_hir_changes(
    old: &BTreeMap<DeclarationId, hir::HirItemHash>,
    new: &BTreeMap<DeclarationId, hir::HirItemHash>,
) -> HirChangeSet {
    let mut changes = HirChangeSet::default();
    for (&id, old_hash) in old {
        match new.get(&id) {
            None => {
                changes.header_changed.insert(id);
            }
            Some(new_hash) => {
                if old_hash.header_hash != new_hash.header_hash
                    || old_hash.transparency != new_hash.transparency
                {
                    changes.header_changed.insert(id);
                } else if old_hash.body_hash != new_hash.body_hash {
                    match new_hash.transparency {
                        hir::BodyTransparency::Opaque => {
                            changes.opaque_body_changed.insert(id);
                        }
                        hir::BodyTransparency::Transparent => {
                            changes.transparent_body_changed.insert(id);
                        }
                    }
                } else {
                    changes.unchanged.insert(id);
                }
            }
        }
    }
    for &id in new.keys() {
        if !old.contains_key(&id) {
            changes.header_changed.insert(id);
        }
    }
    changes
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct BodySideState {
    next_runtime_id: u32,
    generated_functions_reservations: usize,
    generated_functions_checking: usize,
    structs: usize,
    enums: usize,
    newtypes: usize,
    alias_contracts: usize,
    computed_scalar_packets: usize,
    internal_return_empty_replacements: usize,
    code_packet_nominals: usize,
    runtime_domains: usize,
    global_runtime_deliveries: usize,
    pending_default_stability: usize,
    pending_predicate_stability: usize,
    refinements: usize,
    pending_refinements: usize,
    volatile_storage: usize,
    layout_alignments: usize,
    observed_associated_types: usize,
    delivered_types: usize,
    constants: usize,
    ordinary_behavior_other: usize,
    default_behavior_functions: usize,
    safety_other_levels: usize,
    safety_other_decreases: usize,
    match_plans_other: usize,
    declared_theory_nullary: usize,
    spec_functions_other: usize,
    checked_runtime_functions_other: usize,
    checked_pattern_functions: usize,
    reflection_spans: (usize, usize, usize, usize, usize, usize),
    closed_const_regions: usize,
    open_functions_len: usize,
    checked_implementations: usize,
    signature_type_uses: usize,
    pending_const_addresses: usize,
}

fn reflection_span_counts(
    spans: &n::ReflectionSpans,
) -> (usize, usize, usize, usize, usize, usize) {
    (
        spans.structs.len(),
        spans.struct_fields.len(),
        spans.record_fields.len(),
        spans.enums.len(),
        spans.enum_variants.len(),
        spans.enum_variant_fields.len(),
    )
}

fn body_match_plan_bounds(decl_id: DeclarationId) -> (n::MatchPlanKey, n::MatchPlanKey) {
    (
        n::MatchPlanKey {
            function: Some(decl_id),
            source: n::SourceRange { start: 0, end: 0 },
        },
        n::MatchPlanKey {
            function: Some(decl_id),
            source: n::SourceRange {
                start: u32::MAX,
                end: u32::MAX,
            },
        },
    )
}

fn checker_body_side_state(
    checker: &Checker<'_, '_>,
    owner: OwnerId,
    decl_id: DeclarationId,
    expected_self_ordinary_behavior: usize,
) -> BodySideState {
    let (plan_start, plan_end) = body_match_plan_bounds(decl_id);
    let self_match_plans = checker
        .match_plans
        .plans
        .range(plan_start..=plan_end)
        .count();
    BodySideState {
        next_runtime_id: checker.next_runtime_id,
        generated_functions_reservations: checker.generated_functions.reservations_len(),
        generated_functions_checking: checker.generated_functions.checking_len(),
        structs: checker.structs.len(),
        enums: checker.enums.len(),
        newtypes: checker.newtypes.len(),
        alias_contracts: checker.alias_contracts.len(),
        computed_scalar_packets: checker.computed_scalar_packets.len(),
        internal_return_empty_replacements: checker.internal_return_empty_replacements.len(),
        code_packet_nominals: checker.code_packet_nominals.len(),
        runtime_domains: checker.runtime_domains.len(),
        global_runtime_deliveries: checker.global_runtime_deliveries.len(),
        pending_default_stability: checker.pending_default_stability.len(),
        pending_predicate_stability: checker.pending_predicate_stability.len(),
        refinements: checker.refinements.len(),
        pending_refinements: checker.pending_refinements.len(),
        volatile_storage: checker.volatile_storage.entry_count(),
        layout_alignments: checker.layout_alignments.entry_count(),
        observed_associated_types: checker.observed_associated_types.len(),
        delivered_types: checker.delivered_types.len(),
        constants: checker.constants.len(),
        ordinary_behavior_other: checker
            .ordinary_behavior_functions
            .len()
            .saturating_sub(expected_self_ordinary_behavior),
        default_behavior_functions: checker.default_behavior_functions.len(),
        safety_other_levels: checker
            .safety_contracts
            .levels
            .len()
            .saturating_sub(usize::from(
                checker.safety_contracts.levels.contains_key(&decl_id),
            )),
        safety_other_decreases: checker.safety_contracts.decreases.len().saturating_sub(
            usize::from(checker.safety_contracts.decreases.contains_key(&decl_id)),
        ),
        match_plans_other: checker
            .match_plans
            .plans
            .len()
            .saturating_sub(self_match_plans),
        declared_theory_nullary: checker.declared_theory.formed_nullary_nominals().len(),
        spec_functions_other: checker
            .spec_functions
            .len()
            .saturating_sub(usize::from(checker.spec_functions.contains_key(&owner))),
        checked_runtime_functions_other: checker.checked_runtime_functions.len().saturating_sub(
            usize::from(checker.checked_runtime_functions.contains_key(&owner)),
        ),
        checked_pattern_functions: checker.checked_pattern_functions.len(),
        reflection_spans: reflection_span_counts(&checker.reflection_spans),
        closed_const_regions: checker.closed_const_regions.len(),
        open_functions_len: checker.open_functions.len(),
        checked_implementations: checker.checked_implementations.len(),
        signature_type_uses: checker.signature_type_uses.len(),
        pending_const_addresses: checker.pending_const_addresses.len(),
    }
}

fn predicate_roles_compatible(
    checker: &Checker<'_, '_>,
    roles: &[(n::SourceRange, n::PredicateRole)],
) -> bool {
    roles.iter().all(|(site, role)| {
        checker
            .safety_contracts
            .predicate_roles
            .get(site)
            .is_none_or(|existing| existing == role)
    })
}

fn generated_and_def_id_compatible(
    checker: &Checker<'_, '_>,
    added_generated_functions: &[n::Function],
    generated_next_base: u32,
    generated_next_delta: u32,
    def_identity_base: u32,
    def_identity_delta: u32,
    def_identity_escapes: bool,
) -> bool {
    if generated_next_delta != 0
        && checker.generated_functions.next_identity() != generated_next_base
    {
        return false;
    }
    if added_generated_functions
        .iter()
        .any(|func| checker.generated_functions.body(func.declaration).is_some())
    {
        return false;
    }
    if def_identity_delta != 0
        && def_identity_escapes
        && checker.definition_identities.next() != def_identity_base
    {
        return false;
    }
    true
}

fn def_identities_escape_open(
    before_def_id: u32,
    after_def_id: u32,
    default_types: &BTreeMap<usize, Term>,
    ordinary_behavior_function: Option<&n::Function>,
    match_plans: &[(n::MatchPlanKey, n::MatchPlan)],
    decreases: Option<&Vec<n::Expr>>,
    added_generated_functions: &[n::Function],
) -> bool {
    if before_def_id >= after_def_id {
        return false;
    }
    if default_types.is_empty()
        && ordinary_behavior_function.is_none()
        && match_plans.is_empty()
        && decreases.is_none()
        && added_generated_functions.is_empty()
    {
        return false;
    }
    let mut enc = nir::codec::Encoder::new();
    enc.set_watched_declaration_local_range(before_def_id, after_def_id);
    let check = (|| -> nir::codec::CodecResult {
        for ty in default_types.values() {
            enc.write_term(ty)?;
        }
        if let Some(func) = ordinary_behavior_function {
            enc.write_function(func)?;
        }
        for (key, plan) in match_plans {
            enc.write_match_plan_key(*key);
            enc.write_match_plan(plan)?;
        }
        if let Some(exprs) = decreases {
            for expr in exprs {
                enc.write_expr(expr)?;
            }
        }
        for func in added_generated_functions {
            enc.write_function(func)?;
        }
        Ok(())
    })();
    check.is_err() || enc.watched_declaration_local_hit()
}

fn def_identities_escape_function(
    before_def_id: u32,
    after_def_id: u32,
    function: &n::Function,
    match_plans: &[(n::MatchPlanKey, n::MatchPlan)],
    decreases: Option<&Vec<n::Expr>>,
    added_generated_functions: &[n::Function],
) -> bool {
    if before_def_id >= after_def_id {
        return false;
    }
    let mut enc = nir::codec::Encoder::new();
    enc.set_watched_declaration_local_range(before_def_id, after_def_id);
    let check = (|| -> nir::codec::CodecResult {
        enc.write_function(function)?;
        for (key, plan) in match_plans {
            enc.write_match_plan_key(*key);
            enc.write_match_plan(plan)?;
        }
        if let Some(exprs) = decreases {
            for expr in exprs {
                enc.write_expr(expr)?;
            }
        }
        for func in added_generated_functions {
            enc.write_function(func)?;
        }
        Ok(())
    })();
    check.is_err() || enc.watched_declaration_local_hit()
}

#[allow(clippy::too_many_arguments)]
fn replay_side_outputs(
    checker: &mut Checker<'_, '_>,
    decl_id: DeclarationId,
    match_plans: &[(n::MatchPlanKey, n::MatchPlan)],
    safety_level: Option<n::SafetyLevel>,
    decreases: Option<&Vec<n::Expr>>,
    predicate_roles: &[(n::SourceRange, n::PredicateRole)],
    added_expansion_sources: &[n::ExpansionSource],
    temp_binding_delta: u32,
    added_generated_functions: &[n::Function],
    generated_next_delta: u32,
    def_identity_delta: u32,
) {
    for (key, plan) in match_plans {
        checker.match_plans.insert(*key, plan.clone());
    }
    if let Some(level) = safety_level {
        checker.safety_contracts.levels.insert(decl_id, level);
    }
    if let Some(decreases) = decreases {
        checker
            .safety_contracts
            .decreases
            .insert(decl_id, decreases.clone());
    }
    for (site, role) in predicate_roles {
        checker
            .safety_contracts
            .predicate_roles
            .insert(*site, *role);
    }
    checker
        .expansion_sources
        .extend_from_slice(added_expansion_sources);
    checker.next_temporary_binding += temp_binding_delta;
    if generated_next_delta != 0 {
        checker
            .generated_functions
            .advance_next(generated_next_delta);
    }
    for func in added_generated_functions {
        checker.generated_functions.publish(func.clone());
    }
    if def_identity_delta != 0 {
        checker
            .definition_identities
            .advance(def_identity_delta)
            .expect("definition identity cursor overflow");
    }
}

fn collect_body_match_plans(
    checker: &Checker<'_, '_>,
    decl_id: DeclarationId,
) -> Vec<(n::MatchPlanKey, n::MatchPlan)> {
    let (plan_start, plan_end) = body_match_plan_bounds(decl_id);
    checker
        .match_plans
        .plans
        .range(plan_start..=plan_end)
        .map(|(key, plan)| (*key, plan.clone()))
        .collect()
}

pub(super) fn expected_package_defaults(
    checker: &Checker<'_, '_>,
    owner: OwnerId,
    template_behavior: bool,
) -> Vec<(usize, n::Expr)> {
    if template_behavior {
        return Vec::new();
    }
    checker.defaults.get(&owner).map_or_else(Vec::new, |slots| {
        slots
            .iter()
            .enumerate()
            .filter_map(|(index, value)| value.clone().map(|value| (index, value)))
            .collect()
    })
}

pub(super) struct UpstreamBodyRecorder {
    pub(super) bodies: CachedUpstreamBodies,
    known_predicate_roles: BTreeSet<n::SourceRange>,
    known_unchecked_open: BTreeSet<OwnerId>,
    attempted_functions: BTreeSet<DeclarationId>,
}

pub(super) struct PendingOpenRecord {
    owner: OwnerId,
    decl_id: DeclarationId,
    initial_requires_open: bool,
    initial_input_domains: Vec<(Sort, Option<Term>)>,
    initial_declared_signature: Option<Term>,
    initial_type_parameters: Vec<DeclarationId>,
    initial_requirements: Vec<n::TypePredicate>,
    initial_capabilities: Vec<n::TraitRequirement>,
    initial_result_guarantees: Option<(DeclarationId, Vec<n::TypePredicate>)>,
    initial_defaults: Vec<(usize, n::Expr)>,
    before_state: BodySideState,
    before_expansion_len: usize,
    before_temp: u32,
    before_roles_len: usize,
    before_ordinary_len: usize,
    before_gen_next: u32,
    before_gen_bodies: usize,
    before_def_id: u32,
}

pub(super) struct PendingFunctionRecord {
    owner: OwnerId,
    decl_id: DeclarationId,
    template_behavior: bool,
    is_spec: bool,
    before_state: BodySideState,
    before_expansion_len: usize,
    before_temp: u32,
    before_roles_len: usize,
    before_gen_next: u32,
    before_gen_bodies: usize,
    before_def_id: u32,
}

impl UpstreamBodyRecorder {
    pub(super) fn new(checker: &Checker<'_, '_>) -> Self {
        let known_predicate_roles = checker
            .safety_contracts
            .predicate_roles
            .keys()
            .copied()
            .collect();
        let known_unchecked_open = checker
            .open_functions
            .iter()
            .filter(|(_, def)| !def.is_checked())
            .map(|(&owner, _)| owner)
            .collect();
        Self {
            bodies: CachedUpstreamBodies::default(),
            known_predicate_roles,
            known_unchecked_open,
            attempted_functions: BTreeSet::new(),
        }
    }

    pub(super) fn has_attempted_function(&self, decl_id: DeclarationId) -> bool {
        self.attempted_functions.contains(&decl_id)
    }

    fn take_new_predicate_roles(
        &mut self,
        checker: &Checker<'_, '_>,
        before_roles_len: usize,
    ) -> Option<Vec<(n::SourceRange, n::PredicateRole)>> {
        let after_len = checker.safety_contracts.predicate_roles.len();
        if after_len == before_roles_len {
            return Some(Vec::new());
        }
        let mut added = Vec::new();
        for (&site, &role) in &checker.safety_contracts.predicate_roles {
            if self.known_predicate_roles.insert(site) {
                added.push((site, role));
            }
        }
        if after_len == before_roles_len + added.len() {
            Some(added)
        } else {
            None
        }
    }

    pub(super) fn begin_open(
        &self,
        checker: &Checker<'_, '_>,
        owner: OwnerId,
        decl_id: DeclarationId,
    ) -> Option<PendingOpenRecord> {
        let def = checker.open_functions.get(&owner)?;
        if def.is_checked() {
            return None;
        }
        Some(PendingOpenRecord {
            owner,
            decl_id,
            initial_requires_open: def.requires_open_instance(),
            initial_input_domains: def.input_domains(),
            initial_declared_signature: checker
                .declared_signature(owner)
                .map(|sig| sig.into_owned()),
            initial_type_parameters: checker.type_parameters[&owner].clone(),
            initial_requirements: checker.definition_requirements(owner),
            initial_capabilities: checker
                .capabilities
                .get(&owner)
                .cloned()
                .unwrap_or_default(),
            initial_result_guarantees: checker.result_guarantees.get(&owner).cloned(),
            initial_defaults: expected_package_defaults(checker, owner, false),
            before_state: checker_body_side_state(checker, owner, decl_id, 0),
            before_expansion_len: checker.expansion_sources.len(),
            before_temp: checker.next_temporary_binding,
            before_roles_len: checker.safety_contracts.predicate_roles.len(),
            before_ordinary_len: checker.ordinary_behavior_functions.len(),
            before_gen_next: checker.generated_functions.next_identity(),
            before_gen_bodies: checker.generated_functions.bodies_len(),
            before_def_id: checker.definition_identities.next(),
        })
    }

    pub(super) fn finish_open(&mut self, checker: &Checker<'_, '_>, pending: PendingOpenRecord) {
        let added_roles = self.take_new_predicate_roles(checker, pending.before_roles_len);
        let mut touched_other_open = false;
        let mut newly_checked = Vec::new();
        for &other in &self.known_unchecked_open {
            if checker
                .open_functions
                .get(&other)
                .is_some_and(open_functions::Definition::is_checked)
            {
                newly_checked.push(other);
                if other != pending.owner {
                    touched_other_open = true;
                }
            }
        }
        for id in newly_checked {
            self.known_unchecked_open.remove(&id);
        }
        if touched_other_open {
            return;
        }
        let Some(predicate_roles) = added_roles else {
            return;
        };
        let ordinary_after = checker.ordinary_behavior_functions.len();
        let added_ordinary = ordinary_after.checked_sub(pending.before_ordinary_len);
        let (ordinary_behavior_function, expected_self_ordinary) = match added_ordinary {
            Some(0) => (None, 0),
            Some(1) => {
                let candidate = &checker.ordinary_behavior_functions[pending.before_ordinary_len];
                if candidate.declaration != pending.decl_id {
                    return;
                }
                (Some(candidate.clone()), 1)
            }
            _ => {
                return;
            }
        };
        let after_state = checker_body_side_state(
            checker,
            pending.owner,
            pending.decl_id,
            expected_self_ordinary,
        );
        if after_state != pending.before_state {
            return;
        }
        let Some(temp_binding_delta) = checker
            .next_temporary_binding
            .checked_sub(pending.before_temp)
        else {
            return;
        };
        if checker.expansion_sources.len() < pending.before_expansion_len {
            return;
        }
        let Some(generated_next_delta) = checker
            .generated_functions
            .next_identity()
            .checked_sub(pending.before_gen_next)
        else {
            return;
        };
        if checker.generated_functions.bodies_len() < pending.before_gen_bodies {
            return;
        }
        let after_def_id = checker.definition_identities.next();
        let Some(def_identity_delta) = after_def_id.checked_sub(pending.before_def_id) else {
            return;
        };
        let added_expansion_sources =
            checker.expansion_sources[pending.before_expansion_len..].to_vec();
        let added_generated_functions = checker
            .generated_functions
            .bodies_since(pending.before_gen_bodies)
            .to_vec();
        let Some(checked_outcome) = checker
            .open_functions
            .get(&pending.owner)
            .and_then(open_functions::Definition::checked_outcome)
        else {
            return;
        };
        let match_plans = collect_body_match_plans(checker, pending.decl_id);
        let decreases = checker
            .safety_contracts
            .decreases
            .get(&pending.decl_id)
            .cloned();
        let def_identity_escapes = def_identities_escape_open(
            pending.before_def_id,
            after_def_id,
            &checked_outcome.default_types,
            ordinary_behavior_function.as_ref(),
            &match_plans,
            decreases.as_ref(),
            &added_generated_functions,
        );
        self.bodies.open_definitions.insert(
            pending.decl_id,
            CachedOpenDefinition {
                initial_owner: pending.owner,
                initial_requires_open: pending.initial_requires_open,
                initial_input_domains: pending.initial_input_domains,
                initial_declared_signature: pending.initial_declared_signature,
                initial_type_parameters: pending.initial_type_parameters,
                initial_requirements: pending.initial_requirements,
                initial_capabilities: pending.initial_capabilities,
                initial_result_guarantees: pending.initial_result_guarantees,
                initial_defaults: pending.initial_defaults,
                checked_outcome,
                ordinary_behavior_function,
                match_plans,
                safety_level: checker
                    .safety_contracts
                    .levels
                    .get(&pending.decl_id)
                    .copied(),
                decreases,
                predicate_roles,
                expansion_sources_base: pending.before_expansion_len,
                added_expansion_sources,
                temp_binding_base: pending.before_temp,
                temp_binding_delta,
                added_generated_functions,
                generated_next_base: pending.before_gen_next,
                generated_next_delta,
                def_identity_base: pending.before_def_id,
                def_identity_delta,
                def_identity_escapes,
            },
        );
    }

    pub(super) fn begin_function(
        &self,
        checker: &Checker<'_, '_>,
        owner: OwnerId,
        decl_id: DeclarationId,
        template_behavior: bool,
        is_spec: bool,
    ) -> PendingFunctionRecord {
        PendingFunctionRecord {
            owner,
            decl_id,
            template_behavior,
            is_spec,
            before_state: checker_body_side_state(checker, owner, decl_id, 0),
            before_expansion_len: checker.expansion_sources.len(),
            before_temp: checker.next_temporary_binding,
            before_roles_len: checker.safety_contracts.predicate_roles.len(),
            before_gen_next: checker.generated_functions.next_identity(),
            before_gen_bodies: checker.generated_functions.bodies_len(),
            before_def_id: checker.definition_identities.next(),
        }
    }

    pub(super) fn finish_function(
        &mut self,
        checker: &Checker<'_, '_>,
        pending: PendingFunctionRecord,
        function: std::sync::Arc<n::Function>,
    ) {
        self.attempted_functions.insert(pending.decl_id);
        let Some(predicate_roles) =
            self.take_new_predicate_roles(checker, pending.before_roles_len)
        else {
            return;
        };
        let after_state = checker_body_side_state(checker, pending.owner, pending.decl_id, 0);
        if after_state != pending.before_state {
            return;
        }
        let Some(temp_binding_delta) = checker
            .next_temporary_binding
            .checked_sub(pending.before_temp)
        else {
            return;
        };
        if checker.expansion_sources.len() < pending.before_expansion_len {
            return;
        }
        let Some(generated_next_delta) = checker
            .generated_functions
            .next_identity()
            .checked_sub(pending.before_gen_next)
        else {
            return;
        };
        if checker.generated_functions.bodies_len() < pending.before_gen_bodies {
            return;
        }
        let after_def_id = checker.definition_identities.next();
        let Some(def_identity_delta) = after_def_id.checked_sub(pending.before_def_id) else {
            return;
        };
        let added_expansion_sources =
            checker.expansion_sources[pending.before_expansion_len..].to_vec();
        let added_generated_functions = checker
            .generated_functions
            .bodies_since(pending.before_gen_bodies)
            .to_vec();
        let match_plans = collect_body_match_plans(checker, pending.decl_id);
        let decreases = checker
            .safety_contracts
            .decreases
            .get(&pending.decl_id)
            .cloned();
        let def_identity_escapes = def_identities_escape_function(
            pending.before_def_id,
            after_def_id,
            &function,
            &match_plans,
            decreases.as_ref(),
            &added_generated_functions,
        );
        self.bodies.functions.insert(
            pending.decl_id,
            CachedUpstreamFunction {
                function,
                is_template_behavior: pending.template_behavior,
                is_spec: pending.is_spec,
                match_plans,
                safety_level: checker
                    .safety_contracts
                    .levels
                    .get(&pending.decl_id)
                    .copied(),
                decreases,
                predicate_roles,
                expansion_sources_base: pending.before_expansion_len,
                added_expansion_sources,
                temp_binding_base: pending.before_temp,
                temp_binding_delta,
                added_generated_functions,
                generated_next_base: pending.before_gen_next,
                generated_next_delta,
                def_identity_base: pending.before_def_id,
                def_identity_delta,
                def_identity_escapes,
            },
        );
    }
}

pub(super) fn try_reuse_open_definition(
    checker: &mut Checker<'_, '_>,
    incremental: &IncrementalOptions,
    owner: OwnerId,
    decl_id: DeclarationId,
) -> bool {
    if !incremental
        .verified_upstream_packages
        .contains(&decl_id.package)
        || checker.source_declarations.owner(decl_id) != Some(owner)
    {
        return false;
    }
    let Some(cache) = incremental.cached_upstream_bodies.as_ref() else {
        return false;
    };
    let Some(cached) = cache.open_definitions.get(&decl_id) else {
        return false;
    };
    let Some(current) = checker.open_functions.get(&owner) else {
        return false;
    };
    let needs_default_behavior = checker.default_behavior_functions.contains(&owner)
        && !checker
            .ordinary_behavior_functions
            .iter()
            .any(|function| function.declaration == decl_id);
    if current.is_checked() && !needs_default_behavior {
        return true;
    }
    if owner != cached.initial_owner
        || current.requires_open_instance() != cached.initial_requires_open
        || current.input_domain_refs().ne(cached
            .initial_input_domains
            .iter()
            .map(|(sort, domain)| (*sort, domain.as_ref())))
        || checker.declared_signature(owner).as_deref()
            != cached.initial_declared_signature.as_ref()
        || checker.type_parameters[&owner] != cached.initial_type_parameters
        || !checker.definition_requirements_eq(owner, &cached.initial_requirements)
        || checker
            .capabilities
            .get(&owner)
            .map_or(&[][..], Vec::as_slice)
            != cached.initial_capabilities.as_slice()
        || checker.result_guarantees.get(&owner) != cached.initial_result_guarantees.as_ref()
        || expected_package_defaults(checker, owner, false) != cached.initial_defaults
    {
        return false;
    }
    if !cached.added_expansion_sources.is_empty()
        && checker.expansion_sources.len() != cached.expansion_sources_base
    {
        return false;
    }
    if cached.temp_binding_delta != 0 && checker.next_temporary_binding != cached.temp_binding_base
    {
        return false;
    }
    if !generated_and_def_id_compatible(
        checker,
        &cached.added_generated_functions,
        cached.generated_next_base,
        cached.generated_next_delta,
        cached.def_identity_base,
        cached.def_identity_delta,
        cached.def_identity_escapes,
    ) {
        return false;
    }
    if !predicate_roles_compatible(checker, &cached.predicate_roles) {
        return false;
    }
    if let Some(behavior) = &cached.ordinary_behavior_function {
        if behavior.interface.type_parameters != checker.type_parameters[&owner]
            || !checker.definition_requirements_eq(owner, &behavior.interface.requirements)
            || behavior.interface.capabilities
                != checker
                    .capabilities
                    .get(&owner)
                    .map_or(&[][..], Vec::as_slice)
        {
            return false;
        }
    }
    checker
        .open_functions
        .get_mut(&owner)
        .expect("verified open function definition")
        .apply_checked_outcome(&cached.checked_outcome);
    if let Some(behavior) = &cached.ordinary_behavior_function {
        checker.ordinary_behavior_functions.push(behavior.clone());
    }
    replay_side_outputs(
        checker,
        decl_id,
        &cached.match_plans,
        cached.safety_level,
        cached.decreases.as_ref(),
        &cached.predicate_roles,
        &cached.added_expansion_sources,
        cached.temp_binding_delta,
        &cached.added_generated_functions,
        cached.generated_next_delta,
        cached.def_identity_delta,
    );
    true
}

#[allow(clippy::too_many_arguments)]
fn lookup_reusable_function<'a>(
    checker: &Checker<'_, '_>,
    incremental: &'a IncrementalOptions,
    owner: OwnerId,
    decl_id: DeclarationId,
    signature: &Term,
    template_behavior: bool,
    is_spec: bool,
    eligible_upstream_decl: bool,
) -> Option<&'a CachedUpstreamFunction> {
    if !eligible_upstream_decl
        || !incremental
            .verified_upstream_packages
            .contains(&decl_id.package)
    {
        return None;
    }
    let cache = incremental.cached_upstream_bodies.as_ref()?;
    let cached_fn = cache.functions.get(&decl_id)?;
    let (expected_result_binder, expected_result_guarantees) = checker
        .result_guarantees
        .get(&owner)
        .map_or((None, &[][..]), |(binder, guarantees)| {
            (Some(*binder), guarantees.as_slice())
        });
    if cached_fn.is_template_behavior != template_behavior
        || cached_fn.is_spec != is_spec
        || cached_fn.function.declaration != decl_id
        || cached_fn.function.interface.signature != *signature
        || cached_fn.function.interface.result_type_binder != expected_result_binder
        || cached_fn.function.interface.result_guarantees.as_slice() != expected_result_guarantees
        || cached_fn.function.interface.type_parameters != checker.type_parameters[&owner]
        || !checker.definition_requirements_eq(owner, &cached_fn.function.interface.requirements)
        || cached_fn.function.interface.capabilities
            != checker
                .capabilities
                .get(&owner)
                .map_or(&[][..], Vec::as_slice)
        || cached_fn.function.interface.defaults
            != expected_package_defaults(checker, owner, template_behavior)
    {
        return None;
    }
    if !cached_fn.added_expansion_sources.is_empty()
        && checker.expansion_sources.len() != cached_fn.expansion_sources_base
    {
        return None;
    }
    if cached_fn.temp_binding_delta != 0
        && checker.next_temporary_binding != cached_fn.temp_binding_base
    {
        return None;
    }
    if !generated_and_def_id_compatible(
        checker,
        &cached_fn.added_generated_functions,
        cached_fn.generated_next_base,
        cached_fn.generated_next_delta,
        cached_fn.def_identity_base,
        cached_fn.def_identity_delta,
        cached_fn.def_identity_escapes,
    ) {
        return None;
    }
    if !predicate_roles_compatible(checker, &cached_fn.predicate_roles) {
        return None;
    }
    Some(cached_fn)
}

pub(super) fn try_reuse_splice_runtime_function(
    checker: &mut Checker<'_, '_>,
    incremental: &IncrementalOptions,
    owner: OwnerId,
    decl_id: DeclarationId,
    signature: &Term,
    eligible_upstream_decl: bool,
) -> bool {
    let Some(cached_fn) = lookup_reusable_function(
        checker,
        incremental,
        owner,
        decl_id,
        signature,
        false,
        false,
        eligible_upstream_decl,
    ) else {
        return false;
    };
    checker
        .checked_runtime_functions
        .entry(owner)
        .or_insert_with(|| std::sync::Arc::clone(&cached_fn.function));
    replay_side_outputs(
        checker,
        decl_id,
        &cached_fn.match_plans,
        cached_fn.safety_level,
        cached_fn.decreases.as_ref(),
        &cached_fn.predicate_roles,
        &cached_fn.added_expansion_sources,
        cached_fn.temp_binding_delta,
        &cached_fn.added_generated_functions,
        cached_fn.generated_next_delta,
        cached_fn.def_identity_delta,
    );
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_reuse_function(
    checker: &mut Checker<'_, '_>,
    output: &mut n::Package,
    incremental: &IncrementalOptions,
    owner: OwnerId,
    decl_id: DeclarationId,
    signature: &Term,
    template_behavior: bool,
    is_spec: bool,
    is_plain_runtime: bool,
    eligible_upstream_decl: bool,
) -> bool {
    let Some(cached_fn) = lookup_reusable_function(
        checker,
        incremental,
        owner,
        decl_id,
        signature,
        template_behavior,
        is_spec,
        eligible_upstream_decl,
    ) else {
        return false;
    };
    if is_spec {
        checker
            .spec_functions
            .entry(owner)
            .or_insert_with(|| (*cached_fn.function).clone());
    } else if is_plain_runtime {
        checker
            .checked_runtime_functions
            .entry(owner)
            .or_insert_with(|| std::sync::Arc::clone(&cached_fn.function));
    }
    if template_behavior {
        checker
            .ordinary_behavior_functions
            .push((*cached_fn.function).clone());
    } else {
        output.functions.push((*cached_fn.function).clone());
    }
    replay_side_outputs(
        checker,
        decl_id,
        &cached_fn.match_plans,
        cached_fn.safety_level,
        cached_fn.decreases.as_ref(),
        &cached_fn.predicate_roles,
        &cached_fn.added_expansion_sources,
        cached_fn.temp_binding_delta,
        &cached_fn.added_generated_functions,
        cached_fn.generated_next_delta,
        cached_fn.def_identity_delta,
    );
    true
}

const CACHED_UPSTREAM_BODIES_MAGIC: [u8; 4] = *b"FLUB";
const CACHED_UPSTREAM_BODIES_CODEC_VERSION: u32 = 4;

fn encode_cached_function_entry(
    enc: &mut nir::codec::Encoder,
    decl_id: DeclarationId,
    cached: &CachedUpstreamFunction,
) -> nir::codec::CodecResult {
    enc.write_declaration_id(decl_id);
    enc.write_function(&cached.function)?;
    let flags = u8::from(cached.is_template_behavior)
        | (u8::from(cached.is_spec) << 1)
        | (u8::from(cached.def_identity_escapes) << 2);
    enc.write_u8(flags);
    enc.write_slice(&cached.match_plans, |enc, (key, plan)| {
        enc.write_match_plan_key(*key);
        enc.write_match_plan(plan)
    })?;
    enc.write_option(cached.safety_level.as_ref(), |enc, level| {
        enc.write_safety_level(*level);
        Ok(())
    })?;
    enc.write_option(cached.decreases.as_ref(), |enc, exprs| {
        enc.write_slice(exprs, |enc, expr| enc.write_expr(expr))
    })?;
    enc.write_slice(&cached.predicate_roles, |enc, (range, role)| {
        enc.write_source_range(*range);
        enc.write_predicate_role(*role);
        Ok(())
    })?;
    enc.write_usize(cached.expansion_sources_base);
    enc.write_slice(&cached.added_expansion_sources, |enc, source| {
        enc.write_expansion_source(source);
        Ok(())
    })?;
    enc.write_var_u32(cached.temp_binding_base);
    enc.write_var_u32(cached.temp_binding_delta);
    enc.write_slice(&cached.added_generated_functions, |enc, func| {
        enc.write_function(func)
    })?;
    enc.write_var_u32(cached.generated_next_base);
    enc.write_var_u32(cached.generated_next_delta);
    enc.write_var_u32(cached.def_identity_base);
    enc.write_var_u32(cached.def_identity_delta);
    Ok(())
}

fn decode_cached_function_entry(
    dec: &mut nir::codec::Decoder<'_>,
) -> nir::codec::CodecResult<(DeclarationId, CachedUpstreamFunction)> {
    let decl_id = dec.read_declaration_id()?;
    let function = std::sync::Arc::new(dec.read_function()?);
    let flags = dec.read_u8()?;
    if (flags & !0x07) != 0 {
        return Err(nir::codec::CodecError::InvalidValue(
            "CachedUpstreamFunction flags",
        ));
    }
    let is_template_behavior = (flags & 0x01) != 0;
    let is_spec = (flags & 0x02) != 0;
    let def_identity_escapes = (flags & 0x04) != 0;
    let match_plans = dec.read_vec(2, |dec| {
        let key = dec.read_match_plan_key()?;
        let plan = dec.read_match_plan()?;
        Ok((key, plan))
    })?;
    let safety_level = dec.read_option(|dec| dec.read_safety_level())?;
    let decreases = dec.read_option(|dec| dec.read_vec(1, |dec| dec.read_expr()))?;
    let predicate_roles = dec.read_vec(3, |dec| {
        let range = dec.read_source_range()?;
        let role = dec.read_predicate_role()?;
        Ok((range, role))
    })?;
    let expansion_sources_base = dec.read_usize()?;
    let added_expansion_sources = dec.read_vec(4, |dec| dec.read_expansion_source())?;
    let temp_binding_base = dec.read_var_u32()?;
    let temp_binding_delta = dec.read_var_u32()?;
    let added_generated_functions = dec.read_vec(8, |dec| dec.read_function())?;
    let generated_next_base = dec.read_var_u32()?;
    let generated_next_delta = dec.read_var_u32()?;
    let def_identity_base = dec.read_var_u32()?;
    let def_identity_delta = dec.read_var_u32()?;
    Ok((
        decl_id,
        CachedUpstreamFunction {
            function,
            is_template_behavior,
            is_spec,
            match_plans,
            safety_level,
            decreases,
            predicate_roles,
            expansion_sources_base,
            added_expansion_sources,
            temp_binding_base,
            temp_binding_delta,
            added_generated_functions,
            generated_next_base,
            generated_next_delta,
            def_identity_base,
            def_identity_delta,
            def_identity_escapes,
        },
    ))
}

fn encode_cached_open_definition_entry(
    enc: &mut nir::codec::Encoder,
    decl_id: DeclarationId,
    cached: &CachedOpenDefinition,
) -> nir::codec::CodecResult {
    enc.write_declaration_id(decl_id);
    enc.write_var_u32(cached.initial_owner.def_id.raw());
    let flags = u8::from(cached.initial_requires_open)
        | (u8::from(cached.checked_outcome.requires_open_instance) << 1)
        | (u8::from(cached.def_identity_escapes) << 2);
    enc.write_u8(flags);
    enc.write_slice(&cached.initial_input_domains, |enc, (sort, domain)| {
        enc.write_sort(*sort);
        enc.write_option(domain.as_ref(), |enc, term| enc.write_term(term))
    })?;
    enc.write_option(cached.initial_declared_signature.as_ref(), |enc, term| {
        enc.write_term(term)
    })?;
    enc.write_slice(&cached.initial_type_parameters, |enc, id| {
        enc.write_declaration_id(*id);
        Ok(())
    })?;
    enc.write_slice(&cached.initial_requirements, |enc, pred| {
        enc.write_type_predicate(pred)
    })?;
    enc.write_slice(&cached.initial_capabilities, |enc, cap| {
        enc.write_trait_requirement(cap)
    })?;
    enc.write_option(
        cached.initial_result_guarantees.as_ref(),
        |enc, (binder, guarantees)| {
            enc.write_declaration_id(*binder);
            enc.write_slice(guarantees, |enc, pred| enc.write_type_predicate(pred))
        },
    )?;
    enc.write_slice(&cached.initial_defaults, |enc, (slot, expr)| {
        enc.write_usize(*slot);
        enc.write_expr(expr)
    })?;
    enc.write_usize(cached.checked_outcome.default_types.len());
    for (&slot, ty) in &cached.checked_outcome.default_types {
        enc.write_usize(slot);
        enc.write_term(ty)?;
    }
    enc.write_usize(cached.checked_outcome.default_dependencies.len());
    for (&slot, deps) in &cached.checked_outcome.default_dependencies {
        enc.write_usize(slot);
        enc.write_usize(deps.len());
        for &dep in deps {
            enc.write_usize(dep);
        }
    }
    enc.write_usize(cached.checked_outcome.regions.tuple_loops.len());
    for &id in &cached.checked_outcome.regions.tuple_loops {
        enc.write_local_id(id);
    }
    enc.write_usize(
        cached
            .checked_outcome
            .regions
            .const_continuation_blocks
            .len(),
    );
    for &id in &cached.checked_outcome.regions.const_continuation_blocks {
        enc.write_local_id(id);
    }
    enc.write_option(cached.ordinary_behavior_function.as_ref(), |enc, func| {
        enc.write_function(func)
    })?;
    enc.write_slice(&cached.match_plans, |enc, (key, plan)| {
        enc.write_match_plan_key(*key);
        enc.write_match_plan(plan)
    })?;
    enc.write_option(cached.safety_level.as_ref(), |enc, level| {
        enc.write_safety_level(*level);
        Ok(())
    })?;
    enc.write_option(cached.decreases.as_ref(), |enc, exprs| {
        enc.write_slice(exprs, |enc, expr| enc.write_expr(expr))
    })?;
    enc.write_slice(&cached.predicate_roles, |enc, (range, role)| {
        enc.write_source_range(*range);
        enc.write_predicate_role(*role);
        Ok(())
    })?;
    enc.write_usize(cached.expansion_sources_base);
    enc.write_slice(&cached.added_expansion_sources, |enc, source| {
        enc.write_expansion_source(source);
        Ok(())
    })?;
    enc.write_var_u32(cached.temp_binding_base);
    enc.write_var_u32(cached.temp_binding_delta);
    enc.write_slice(&cached.added_generated_functions, |enc, func| {
        enc.write_function(func)
    })?;
    enc.write_var_u32(cached.generated_next_base);
    enc.write_var_u32(cached.generated_next_delta);
    enc.write_var_u32(cached.def_identity_base);
    enc.write_var_u32(cached.def_identity_delta);
    Ok(())
}

fn decode_cached_open_definition_entry(
    dec: &mut nir::codec::Decoder<'_>,
) -> nir::codec::CodecResult<(DeclarationId, CachedOpenDefinition)> {
    let decl_id = dec.read_declaration_id()?;
    let initial_owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
    let flags = dec.read_u8()?;
    if (flags & !0x07) != 0 {
        return Err(nir::codec::CodecError::InvalidValue(
            "CachedOpenDefinition flags",
        ));
    }
    let initial_requires_open = (flags & 0x01) != 0;
    let requires_open_instance = (flags & 0x02) != 0;
    let def_identity_escapes = (flags & 0x04) != 0;
    let initial_input_domains = dec.read_vec(2, |dec| {
        let sort = dec.read_sort()?;
        let domain = dec.read_option(|dec| dec.read_term())?;
        Ok((sort, domain))
    })?;
    let initial_declared_signature = dec.read_option(|dec| dec.read_term())?;
    let initial_type_parameters = dec.read_vec(2, |dec| dec.read_declaration_id())?;
    let initial_requirements = dec.read_vec(1, |dec| dec.read_type_predicate())?;
    let initial_capabilities = dec.read_vec(2, |dec| dec.read_trait_requirement())?;
    let initial_result_guarantees = dec.read_option(|dec| {
        let binder = dec.read_declaration_id()?;
        let guarantees = dec.read_vec(1, |dec| dec.read_type_predicate())?;
        Ok((binder, guarantees))
    })?;
    let initial_defaults = dec.read_vec(2, |dec| {
        let slot = dec.read_usize()?;
        let expr = dec.read_expr()?;
        Ok((slot, expr))
    })?;
    let default_types_len = dec.read_bounded_len(2)?;
    let mut default_types = BTreeMap::new();
    for _ in 0..default_types_len {
        let slot = dec.read_usize()?;
        let ty = dec.read_term()?;
        default_types.insert(slot, ty);
    }
    let default_deps_len = dec.read_bounded_len(2)?;
    let mut default_dependencies = BTreeMap::new();
    for _ in 0..default_deps_len {
        let slot = dec.read_usize()?;
        let deps_len = dec.read_bounded_len(1)?;
        let mut deps = BTreeSet::new();
        for _ in 0..deps_len {
            deps.insert(dec.read_usize()?);
        }
        default_dependencies.insert(slot, deps);
    }
    let tuple_loops_len = dec.read_bounded_len(2)?;
    let mut tuple_loops = BTreeSet::new();
    for _ in 0..tuple_loops_len {
        tuple_loops.insert(dec.read_local_id()?);
    }
    let const_blocks_len = dec.read_bounded_len(2)?;
    let mut const_continuation_blocks = BTreeSet::new();
    for _ in 0..const_blocks_len {
        const_continuation_blocks.insert(dec.read_local_id()?);
    }
    let ordinary_behavior_function = dec.read_option(|dec| dec.read_function())?;
    let match_plans = dec.read_vec(2, |dec| {
        let key = dec.read_match_plan_key()?;
        let plan = dec.read_match_plan()?;
        Ok((key, plan))
    })?;
    let safety_level = dec.read_option(|dec| dec.read_safety_level())?;
    let decreases = dec.read_option(|dec| dec.read_vec(1, |dec| dec.read_expr()))?;
    let predicate_roles = dec.read_vec(3, |dec| {
        let range = dec.read_source_range()?;
        let role = dec.read_predicate_role()?;
        Ok((range, role))
    })?;
    let expansion_sources_base = dec.read_usize()?;
    let added_expansion_sources = dec.read_vec(4, |dec| dec.read_expansion_source())?;
    let temp_binding_base = dec.read_var_u32()?;
    let temp_binding_delta = dec.read_var_u32()?;
    let added_generated_functions = dec.read_vec(8, |dec| dec.read_function())?;
    let generated_next_base = dec.read_var_u32()?;
    let generated_next_delta = dec.read_var_u32()?;
    let def_identity_base = dec.read_var_u32()?;
    let def_identity_delta = dec.read_var_u32()?;
    Ok((
        decl_id,
        CachedOpenDefinition {
            initial_owner,
            initial_requires_open,
            initial_input_domains,
            initial_declared_signature,
            initial_type_parameters,
            initial_requirements,
            initial_capabilities,
            initial_result_guarantees,
            initial_defaults,
            checked_outcome: open_functions::CheckedOpenOutcome {
                default_types,
                default_dependencies,
                regions: open_functions::CheckedRegions {
                    tuple_loops,
                    const_continuation_blocks,
                },
                requires_open_instance,
            },
            ordinary_behavior_function,
            match_plans,
            safety_level,
            decreases,
            predicate_roles,
            expansion_sources_base,
            added_expansion_sources,
            temp_binding_base,
            temp_binding_delta,
            added_generated_functions,
            generated_next_base,
            generated_next_delta,
            def_identity_base,
            def_identity_delta,
            def_identity_escapes,
        },
    ))
}

/// Serialize [`CachedUpstreamBodies`] into a deterministic binary payload for
/// cross-process `.flpkg` persistence (`ArtifactKind::ElaboratedBase`).
///
/// Individual functions or open definitions containing session-local handles
/// (`Term::Value`, `DescriptionLiteral::Refined` / `Application`) are skipped
/// cleanly so the remaining upstream items can still be persisted and reused on
/// disk.
pub fn encode_cached_upstream_bodies(
    bodies: &CachedUpstreamBodies,
) -> nir::codec::CodecResult<Vec<u8>> {
    let mut entries_buf = Vec::new();
    let mut entry_enc = nir::codec::Encoder::new();
    let mut encoded_functions = 0usize;
    for (&decl_id, cached) in &bodies.functions {
        entry_enc.clear();
        match encode_cached_function_entry(&mut entry_enc, decl_id, cached) {
            Ok(()) => {
                entries_buf.extend_from_slice(entry_enc.as_slice());
                encoded_functions += 1;
            }
            Err(nir::codec::CodecError::Unserializable(_)) => continue,
            Err(err) => return Err(err),
        }
    }

    let mut open_buf = Vec::new();
    let mut encoded_open = 0usize;
    for (&decl_id, cached) in &bodies.open_definitions {
        entry_enc.clear();
        match encode_cached_open_definition_entry(&mut entry_enc, decl_id, cached) {
            Ok(()) => {
                open_buf.extend_from_slice(entry_enc.as_slice());
                encoded_open += 1;
            }
            Err(nir::codec::CodecError::Unserializable(_)) => continue,
            Err(err) => return Err(err),
        }
    }

    let mut enc = nir::codec::Encoder::with_capacity(entries_buf.len() + open_buf.len() + 64);
    enc.write_raw_bytes(&CACHED_UPSTREAM_BODIES_MAGIC);
    enc.write_u32(CACHED_UPSTREAM_BODIES_CODEC_VERSION);
    enc.write_u32(nir::codec::NIR_CODEC_VERSION);
    enc.write_usize(encoded_functions);
    enc.write_raw_bytes(&entries_buf);
    enc.write_usize(encoded_open);
    enc.write_raw_bytes(&open_buf);

    enc.write_usize(bodies.item_hashes.len());
    for (&decl_id, hash) in &bodies.item_hashes {
        enc.write_declaration_id(decl_id);
        enc.write_raw_bytes(&hash.header_hash);
        enc.write_raw_bytes(&hash.body_hash);
        enc.write_u8(match hash.transparency {
            hir::BodyTransparency::Opaque => 0,
            hir::BodyTransparency::Transparent => 1,
        });
    }

    enc.write_usize(bodies.tracked_build_keys.len());
    for key in &bodies.tracked_build_keys {
        enc.write_str(key);
    }

    let mut dispatch_buf = None;
    if let Some(dispatch) = &bodies.upstream_dispatch {
        entry_enc.clear();
        let encoded = (|| -> nir::codec::CodecResult {
            entry_enc.write_usize(dispatch.packages.len());
            for &pkg in &dispatch.packages {
                entry_enc.write_u64(pkg);
            }
            entry_enc.write_slice(&dispatch.instances, |enc, instance| {
                enc.write_dispatch_instance(instance)
            })
        })();
        match encoded {
            Ok(()) => dispatch_buf = Some(entry_enc.as_slice().to_vec()),
            Err(nir::codec::CodecError::Unserializable(_)) => {}
            Err(err) => return Err(err),
        }
    }
    match dispatch_buf {
        Some(bytes) => {
            enc.write_u8(1);
            enc.write_raw_bytes(&bytes);
        }
        None => enc.write_u8(0),
    }
    Ok(enc.into_bytes())
}

/// Deserialize a [`CachedUpstreamBodies`] payload previously encoded by
/// [`encode_cached_upstream_bodies`].
pub fn decode_cached_upstream_bodies(
    bytes: &[u8],
) -> nir::codec::CodecResult<CachedUpstreamBodies> {
    let mut dec = nir::codec::Decoder::new(bytes);
    let magic = dec.read_raw_bytes(4)?;
    if magic != CACHED_UPSTREAM_BODIES_MAGIC {
        return Err(nir::codec::CodecError::InvalidValue(
            "CachedUpstreamBodies magic",
        ));
    }
    let version = dec.read_u32()?;
    if version != CACHED_UPSTREAM_BODIES_CODEC_VERSION {
        return Err(nir::codec::CodecError::InvalidValue(
            "CachedUpstreamBodies version",
        ));
    }
    let nir_version = dec.read_u32()?;
    if nir_version != nir::codec::NIR_CODEC_VERSION {
        return Err(nir::codec::CodecError::InvalidValue(
            "NIR codec version mismatch",
        ));
    }

    let fn_count = dec.read_bounded_len(16)?;
    let mut functions = BTreeMap::new();
    for _ in 0..fn_count {
        let (decl_id, cached) = decode_cached_function_entry(&mut dec)?;
        functions.insert(decl_id, cached);
    }

    let open_count = dec.read_bounded_len(16)?;
    let mut open_definitions = BTreeMap::new();
    for _ in 0..open_count {
        let (decl_id, cached) = decode_cached_open_definition_entry(&mut dec)?;
        open_definitions.insert(decl_id, cached);
    }

    let hash_count = dec.read_bounded_len(74)?;
    let mut item_hashes = BTreeMap::new();
    for _ in 0..hash_count {
        let decl_id = dec.read_declaration_id()?;
        let mut header_hash = [0u8; 32];
        header_hash.copy_from_slice(dec.read_raw_bytes(32)?);
        let mut body_hash = [0u8; 32];
        body_hash.copy_from_slice(dec.read_raw_bytes(32)?);
        let transparency = match dec.read_u8()? {
            0 => hir::BodyTransparency::Opaque,
            1 => hir::BodyTransparency::Transparent,
            tag => {
                return Err(nir::codec::CodecError::InvalidTag(
                    "BodyTransparency",
                    u32::from(tag),
                ));
            }
        };
        item_hashes.insert(
            decl_id,
            hir::HirItemHash {
                header_hash,
                body_hash,
                transparency,
            },
        );
    }

    let key_count = dec.read_bounded_len(1)?;
    let mut tracked_build_keys = BTreeSet::new();
    for _ in 0..key_count {
        tracked_build_keys.insert(dec.read_string()?);
    }

    let upstream_dispatch = match dec.read_u8()? {
        0 => None,
        1 => {
            let pkg_count = dec.read_bounded_len(8)?;
            let mut packages = Vec::with_capacity(pkg_count);
            for _ in 0..pkg_count {
                packages.push(dec.read_u64()?);
            }
            let instances = dec.read_vec(8, |dec| dec.read_dispatch_instance())?;
            Some(crate::materialization::CachedUpstreamDispatch {
                packages,
                instances,
            })
        }
        tag => {
            return Err(nir::codec::CodecError::InvalidTag(
                "CachedUpstreamDispatch tag",
                u32::from(tag),
            ));
        }
    };

    dec.finish()?;
    Ok(CachedUpstreamBodies {
        functions,
        open_definitions,
        item_hashes,
        tracked_build_keys,
        upstream_dispatch,
    })
}

#[cfg(test)]
mod codec_tests {
    use super::*;

    #[test]
    fn cached_upstream_bodies_round_trip_and_skip_unserializable() {
        let good_id = DeclarationId {
            package: 100,
            local: 1,
        };
        let bad_id = DeclarationId {
            package: 100,
            local: 2,
        };
        let range = n::SourceRange { start: 0, end: 12 };
        let good_fn = n::Function {
            interface: n::FunctionDeclaration {
                source: range,
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: true,
                is_unsafe: false,
                preconditions: vec![],
                postconditions: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                capabilities: vec![],
                requirements: vec![],
                type_parameters: vec![],
                declaration: good_id,
                name: "good".to_owned(),
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(Term::Primitive(P::U32)),
                },
                parameters: vec![],
                env_parameters: vec![],
                defaults: vec![],
            },
            body: n::Expr {
                ty: Term::Primitive(P::U32),
                source: range,
                kind: K::Literal(n::Literal::UnsignedInteger(42)),
            },
            runtime_deliveries: BTreeMap::new(),
        };
        let mut bad_fn = good_fn.clone();
        bad_fn.interface.declaration = bad_id;
        bad_fn.interface.name = "bad".to_owned();
        bad_fn.body = n::Expr {
            ty: Term::Primitive(P::U32),
            source: range,
            kind: K::ComptimeValue(Term::Value { store: 1, index: 9 }),
        };

        let mut gen_fn = good_fn.clone();
        gen_fn.interface.declaration = DeclarationId {
            package: u64::MAX - 1,
            local: 0,
        };
        gen_fn.interface.name = "gen_op".to_owned();

        let mut bodies = CachedUpstreamBodies::default();
        bodies.functions.insert(
            good_id,
            CachedUpstreamFunction {
                function: std::sync::Arc::new(good_fn),
                is_template_behavior: false,
                is_spec: true,
                match_plans: vec![],
                safety_level: Some(n::SafetyLevel::Verified),
                decreases: Some(vec![n::Expr {
                    ty: Term::Primitive(P::U32),
                    source: range,
                    kind: K::Literal(n::Literal::UnsignedInteger(1)),
                }]),
                predicate_roles: vec![(range, n::PredicateRole::Assert)],
                expansion_sources_base: 3,
                added_expansion_sources: vec![n::ExpansionSource {
                    original: range,
                    site: range,
                }],
                temp_binding_base: 10,
                temp_binding_delta: 2,
                added_generated_functions: vec![gen_fn],
                generated_next_base: 0,
                generated_next_delta: 1,
                def_identity_base: 50,
                def_identity_delta: 1,
                def_identity_escapes: false,
            },
        );
        bodies.functions.insert(
            bad_id,
            CachedUpstreamFunction {
                function: std::sync::Arc::new(bad_fn),
                is_template_behavior: false,
                is_spec: false,
                match_plans: vec![],
                safety_level: None,
                decreases: None,
                predicate_roles: vec![],
                expansion_sources_base: 0,
                added_expansion_sources: vec![],
                temp_binding_base: 0,
                temp_binding_delta: 0,
                added_generated_functions: vec![],
                generated_next_base: 0,
                generated_next_delta: 0,
                def_identity_base: 0,
                def_identity_delta: 0,
                def_identity_escapes: false,
            },
        );
        let open_good_id = DeclarationId {
            package: 100,
            local: 3,
        };
        let open_bad_id = DeclarationId {
            package: 100,
            local: 4,
        };
        let mut default_types = BTreeMap::new();
        default_types.insert(0, Term::Primitive(P::U32));
        let mut default_dependencies = BTreeMap::new();
        default_dependencies.insert(1, BTreeSet::from([0]));
        let good_open = CachedOpenDefinition {
            initial_owner: OwnerId::new(hir::LocalDefId::new(7)),
            initial_requires_open: true,
            initial_input_domains: vec![(Sort::Runtime, Some(Term::Primitive(P::U32)))],
            initial_declared_signature: Some(Term::Function {
                parameters: vec![],
                result: Box::new(Term::Primitive(P::U32)),
            }),
            initial_type_parameters: vec![good_id],
            initial_requirements: vec![],
            initial_capabilities: vec![],
            initial_result_guarantees: None,
            initial_defaults: vec![],
            checked_outcome: open_functions::CheckedOpenOutcome {
                default_types,
                default_dependencies,
                regions: open_functions::CheckedRegions {
                    tuple_loops: BTreeSet::from([n::LocalId { owner: 7, index: 2 }]),
                    const_continuation_blocks: BTreeSet::from([n::LocalId { owner: 7, index: 5 }]),
                },
                requires_open_instance: false,
            },
            ordinary_behavior_function: None,
            match_plans: vec![],
            safety_level: Some(n::SafetyLevel::Verified),
            decreases: None,
            predicate_roles: vec![(range, n::PredicateRole::Assert)],
            expansion_sources_base: 1,
            added_expansion_sources: vec![],
            temp_binding_base: 4,
            temp_binding_delta: 3,
            added_generated_functions: vec![],
            generated_next_base: 0,
            generated_next_delta: 0,
            def_identity_base: 40,
            def_identity_delta: 2,
            def_identity_escapes: false,
        };
        let mut bad_open = good_open.clone();
        bad_open
            .checked_outcome
            .default_types
            .insert(0, Term::Value { store: 2, index: 9 });
        bodies.open_definitions.insert(open_good_id, good_open);
        bodies.open_definitions.insert(open_bad_id, bad_open);
        bodies.item_hashes.insert(
            good_id,
            hir::HirItemHash {
                header_hash: [0x11; 32],
                body_hash: [0x22; 32],
                transparency: hir::BodyTransparency::Opaque,
            },
        );
        bodies
            .tracked_build_keys
            .insert("build.target.os".to_owned());
        bodies.upstream_dispatch = Some(crate::materialization::CachedUpstreamDispatch {
            packages: vec![1, 2],
            instances: vec![n::DispatchInstance {
                interface_arguments: vec![Term::Primitive(P::U32)],
                interface: good_id,
                subject: Term::Primitive(P::Bool),
                implementation: bad_id,
                arguments: vec![],
                methods: vec![n::MethodInstance {
                    method_arguments: vec![],
                    member: good_id,
                    body: bad_id,
                    arguments: vec![Term::Primitive(P::U32)],
                }],
                associated: vec![(
                    good_id,
                    n::Expr {
                        ty: Term::Primitive(P::U32),
                        source: range,
                        kind: K::Literal(n::Literal::UnsignedInteger(9)),
                    },
                )],
                associated_initializers: vec![],
            }],
        });

        let bytes = encode_cached_upstream_bodies(&bodies).expect("encode");
        let decoded = decode_cached_upstream_bodies(&bytes).expect("decode");
        assert_eq!(decoded.functions.len(), 1);
        assert_eq!(
            decoded.functions.get(&good_id),
            bodies.functions.get(&good_id)
        );
        assert!(!decoded.functions.contains_key(&bad_id));
        assert_eq!(decoded.open_definitions.len(), 1);
        assert_eq!(
            decoded.open_definitions.get(&open_good_id),
            bodies.open_definitions.get(&open_good_id)
        );
        assert!(!decoded.open_definitions.contains_key(&open_bad_id));
        assert_eq!(decoded.item_hashes, bodies.item_hashes);
        assert_eq!(decoded.tracked_build_keys, bodies.tracked_build_keys);
        assert_eq!(decoded.upstream_dispatch, bodies.upstream_dispatch);
    }
}
