//! Ownership boundaries for source checking attempts. A probe may inspect a
//! generated expression's type, but must not commit its construction effects,
//! warnings, match plans, safety predicates, pending const addresses, local
//! type views, or transient modal flags.
//!
//! # 262-Field `Checker` Ownership & Rollback Taxonomy (ACT-P0-12)
//!
//! Every field of [`Checker`] falls into one of seven ownership layers:
//!
//! 1. **Immutable world & configuration** (never rolled back):
//!    `package`, `package_identities`, `package_metadata`, `source_declarations`,
//!    `protocols`, `target`, `effect_parents`, `comptime_fn_local_owners`,
//!    `lexical_source_protocols`, `verified_upstream_packages`,
//!    `cached_upstream_bodies`, `incremental_jobs`, `declaration_paths`,
//!    `short_name_counts`, `clause_param_names`.
//! 2. **Monotonic declaration publication & fuel** (intentionally persistent
//!    across expression probes; fuel is never refunded):
//!    `declared_theory`, `definition_identities`, `delivered_types`, `signatures`,
//!    `open_functions`, `open_trait_forwarders`, `closed_const_regions`,
//!    `structs`, `enums`, `enum_sources`, `newtypes`, `alias_contracts`, `statics`,
//!    `checked_traits`, `checked_implementations`, `base_required_traits`,
//!    `cached_normal_forms`, `observed_associated_types`, `implementation_*`,
//!    `associated_*`, `complementary_associated`, `named_implementations`,
//!    `mounted_named_impls`, `tracked_build_keys`, `trait_parameter_types`,
//!    `parameter_domain_owners`, `nominal_input_prefixes`, `inherent_index`,
//!    `type_parameters`, `normal_parameters`, `normal_input_prefixes`,
//!    `lexical_input_*`, `callable_type_inputs`, `signature_domains`,
//!    `requirements`, `result_guarantees`, `program_*`, `contract_boundaries`,
//!    `safety_contracts.{levels,decreases}`, `spec_functions`,
//!    `checked_runtime_functions`, `capabilities`, `defaults`, `refinements`,
//!    `definition_refinements` (except `behavior_values`), `interface_signatures`,
//!    `self_types`, `self_containers`, `trait_memberships`, `interfaces_ready`,
//!    `member_phases`, `packed_structs*`, `bit_packed_validation_ready`,
//!    `validated_bit_packed_instances`, `volatile_storage`, `layout_alignments`,
//!    `pattern_stable_cases`, `intrinsic_enums`, `direct_passing_effects`,
//!    `inherited_pure_methods`, `quote_fn_*`, `checked_pattern_functions`,
//!    `pattern_fn_arm_targets`, `internal_return_empty_replacements`,
//!    `definition_attributes`, `member_attributes`, `attribute_demands`,
//!    `pattern_generators`, `code_generators`, `data_consumers`,
//!    `template_code_values`, `code_method_*`, `code_packet_nominals`,
//!    `computed_scalar_packets`, `completed_aliases`, `checked_alias_definitions`,
//!    `abstract_alias_types`, `alias_scopes`, `constants`, `default_uses`,
//!    `contract_uses`, `member_sources`, `next_runtime_id`, `runtime_domains`,
//!    `global_runtime_*`, `reflection_spans`, `expansion_sources`,
//!    `flow_verified_required_functions`, `checked_required_functions`,
//!    `required_steps`, `lexical_dependency_steps`, `alias_expression_budget`,
//!    `optional_branch_probe_budget`, `next_temporary_binding`.
//! 3. **Candidate-private lexical scope** ([`LexicalCheckpoint`], rolled back on
//!    `Probe`, `RetainCode`, or error):
//!    `locals`, `code_values`, `pattern_codes`, `aliases`, `control`, `captures`,
//!    `immutable`, `context`, `field_defaults`, `input_facts`,
//!    `open_staged_locals`, `open_member_locals`, `open_pending_callables`,
//!    `local_write_versions`, `pending_type_uses`, `local_type_views`,
//!    `any_result_code_locals`, `open_loop_transfers`,
//!    `unselected_prior_negations`, `pending_spread_inputs`.
//! 4. **Retained NIR & side-table artifacts** ([`RetainedCheckpoint`], rolled
//!    back on `Probe` or error; retained on `RetainCode` + `Ok` and `Commit` + `Ok`):
//!    `checking_constructor_operands`, `operand_scope`,
//!    `abstract_code_dependencies`, `local_runtime_origins`,
//!    `local_runtime_deliveries`, `pending_refinements`,
//!    `pending_contract_projections`, `signature_type_uses`,
//!    `pending_default_stability`, `pending_predicate_stability`, `match_plans`,
//!    `safety_contracts.{predicate_roles,predicate_labels}`,
//!    `pending_const_addresses*`, `{list,range,bitvec,case}_pattern_infos`,
//!    `generated_functions`, `quote_holes`, `pattern_quote_pending`.
//! 5. **Speculative diagnostics** ([`DiagnosticCheckpoint`], rolled back on
//!    `Probe` or error):
//!    `warnings`, `warned_unreachable_match_arms`, `warned_bit_packed_instances`.
//! 6. **Generator / staged storage** ([`StorageCheckpoint`], rolled back on
//!    `Probe` or error):
//!    `ordinary_behavior_inputs`, `definition_refinements.behavior_values`,
//!    `generator_data`, `generator_schema_invalidated`, `generator_cells`, VM
//!    owned graph checkpoint.
//! 7. **Transient checking modal cursors** ([`CheckingModeSnapshot`] /
//!    [`CheckingFlags`], `numeric_defaults` always restored; full modal frame
//!    restored on `Probe`, `RetainCode`, or error so early `?` returns cannot
//!    leak modal state across expressions).
//!    Active cycle-detection `active_*`/`observing_*` sets remain scoped to
//!    their owning declaration guards.
use super::*;

/// O(1) checkpoint cursor for an undo-logged collection (`log_pos`, `saved_len`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct UndoCheckpoint {
    log_pos: usize,
    saved_len: usize,
}

/// Undo-logged wrapper around [`n::MatchPlans`] so `Attempt::begin` is O(1)
/// and inserting a match plan inside an active attempt never triggers an
/// O(|package|) `Arc::make_mut` clone of all previously compiled match DAGs.
#[derive(Default)]
pub(super) struct UndoMatchPlans {
    inner: n::MatchPlans,
    depth: usize,
    log: Vec<(n::MatchPlanKey, Option<n::MatchPlan>)>,
}

impl UndoMatchPlans {
    pub(super) fn from_plans(inner: n::MatchPlans) -> Self {
        Self {
            inner,
            depth: 0,
            log: Vec::new(),
        }
    }

    pub(super) fn into_plans(self) -> n::MatchPlans {
        self.inner
    }

    pub(super) fn clone_plans(&self) -> n::MatchPlans {
        self.inner.clone()
    }

    pub(super) fn depth(&self) -> usize {
        self.depth
    }

    pub(super) fn log_len(&self) -> usize {
        self.log.len()
    }

    /// Returns the final entry for every match plan written since `log_pos`.
    /// Because `match_plans` is write-only during elaboration, replaying these
    /// writes in deterministic source order matches sequential execution exactly.
    pub(super) fn written_entries_since(&self, log_pos: usize) -> Vec<(n::MatchPlanKey, n::MatchPlan)> {
        if log_pos >= self.log.len() {
            return Vec::new();
        }
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for (key, _) in &self.log[log_pos..] {
            if seen.insert(*key)
                && let Some(plan) = self.inner.plans.get(key)
            {
                out.push((*key, plan.clone()));
            }
        }
        out
    }

    /// Returns newly inserted match plans since `log_pos`, or `None` if any
    /// key that already existed prior to `log_pos` was overwritten.
    pub(super) fn new_entries_since(&self, log_pos: usize) -> Option<Vec<(n::MatchPlanKey, n::MatchPlan)>> {
        if log_pos >= self.log.len() {
            return Some(Vec::new());
        }
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for (key, old) in &self.log[log_pos..] {
            if seen.insert(*key) {
                if old.is_some() {
                    return None;
                }
                if let Some(plan) = self.inner.plans.get(key) {
                    out.push((*key, plan.clone()));
                }
            }
        }
        Some(out)
    }

    pub(super) fn insert(&mut self, key: n::MatchPlanKey, plan: n::MatchPlan) {
        let old = self.inner.insert(key, plan);
        if self.depth > 0 {
            self.log.push((key, old));
        }
    }

    pub(super) fn checkpoint(&mut self) -> UndoCheckpoint {
        self.depth += 1;
        UndoCheckpoint {
            log_pos: self.log.len(),
            saved_len: self.inner.len(),
        }
    }

    pub(super) fn commit(&mut self) {
        self.depth = self.depth.saturating_sub(1);
        if self.depth == 0 {
            self.log.clear();
        }
    }

    pub(super) fn rollback(&mut self, cp: UndoCheckpoint) {
        self.depth = self.depth.saturating_sub(1);
        while self.log.len() > cp.log_pos {
            let (key, old) = self.log.pop().unwrap();
            let map = std::sync::Arc::make_mut(&mut self.inner.plans);
            match old {
                Some(prev) => {
                    map.insert(key, prev);
                }
                None => {
                    map.remove(&key);
                }
            }
        }
        if self.depth == 0 {
            self.log.clear();
        }
    }
}

impl std::ops::Deref for UndoMatchPlans {
    type Target = n::MatchPlans;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

/// Undo-logged `BTreeMap` for package-wide maps mutated rarely during checking
/// attempts (`*_pattern_infos`), eliminating O(|package|) clones in `Attempt::begin`.
pub(super) struct UndoBTreeMap<K, V> {
    inner: BTreeMap<K, V>,
    depth: usize,
    log: Vec<(K, Option<V>)>,
}

impl<K, V> Default for UndoBTreeMap<K, V> {
    fn default() -> Self {
        Self {
            inner: BTreeMap::new(),
            depth: 0,
            log: Vec::new(),
        }
    }
}

impl<K: Ord + Clone, V> UndoBTreeMap<K, V> {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn from_map(inner: BTreeMap<K, V>) -> Self {
        Self {
            inner,
            depth: 0,
            log: Vec::new(),
        }
    }

    pub(super) fn into_map(self) -> BTreeMap<K, V> {
        self.inner
    }

    pub(super) fn clone_unlogged(&self) -> Self
    where
        V: Clone,
    {
        Self {
            inner: self.inner.clone(),
            depth: 0,
            log: Vec::new(),
        }
    }

    pub(super) fn log_len(&self) -> usize {
        self.log.len()
    }

    pub(super) fn new_entries_since(&self, log_pos: usize) -> Vec<(K, V)>
    where
        V: Clone,
    {
        if log_pos >= self.log.len() {
            return Vec::new();
        }
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for (key, _) in &self.log[log_pos..] {
            if seen.insert(key.clone())
                && let Some(val) = self.inner.get(key)
            {
                out.push((key.clone(), val.clone()));
            }
        }
        out
    }

    pub(super) fn insert(&mut self, key: K, value: V) -> Option<V> {
        let old = if self.depth > 0 {
            let old = self.inner.insert(key.clone(), value);
            self.log.push((key, old));
            return None;
        } else {
            self.inner.insert(key, value)
        };
        old
    }

    pub(super) fn checkpoint(&mut self) -> UndoCheckpoint {
        self.depth += 1;
        UndoCheckpoint {
            log_pos: self.log.len(),
            saved_len: self.inner.len(),
        }
    }

    pub(super) fn commit(&mut self) {
        self.depth = self.depth.saturating_sub(1);
        if self.depth == 0 {
            self.log.clear();
        }
    }

    pub(super) fn rollback(&mut self, cp: UndoCheckpoint) {
        self.depth = self.depth.saturating_sub(1);
        while self.log.len() > cp.log_pos {
            let (key, old) = self.log.pop().unwrap();
            match old {
                Some(prev) => {
                    self.inner.insert(key, prev);
                }
                None => {
                    self.inner.remove(&key);
                }
            }
        }
        if self.depth == 0 {
            self.log.clear();
        }
    }
}

impl<K, V> std::ops::Deref for UndoBTreeMap<K, V> {
    type Target = BTreeMap<K, V>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

/// Undo-logged `BTreeSet` for monotonic warning deduplication sets.
pub(super) struct UndoBTreeSet<K> {
    inner: BTreeSet<K>,
    depth: usize,
    log: Vec<K>,
}

impl<K> Default for UndoBTreeSet<K> {
    fn default() -> Self {
        Self {
            inner: BTreeSet::new(),
            depth: 0,
            log: Vec::new(),
        }
    }
}

impl<K: Ord + Clone> UndoBTreeSet<K> {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn clone_unlogged(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            depth: 0,
            log: Vec::new(),
        }
    }

    pub(super) fn log_len(&self) -> usize {
        self.log.len()
    }

    pub(super) fn new_entries_since(&self, log_pos: usize) -> Vec<K> {
        if log_pos >= self.log.len() {
            return Vec::new();
        }
        self.log[log_pos..].to_vec()
    }

    pub(super) fn insert(&mut self, key: K) -> bool {
        let inserted = if self.depth > 0 {
            if self.inner.insert(key.clone()) {
                self.log.push(key);
                true
            } else {
                false
            }
        } else {
            self.inner.insert(key)
        };
        inserted
    }

    pub(super) fn checkpoint(&mut self) -> UndoCheckpoint {
        self.depth += 1;
        UndoCheckpoint {
            log_pos: self.log.len(),
            saved_len: self.inner.len(),
        }
    }

    pub(super) fn commit(&mut self) {
        self.depth = self.depth.saturating_sub(1);
        if self.depth == 0 {
            self.log.clear();
        }
    }

    pub(super) fn rollback(&mut self, cp: UndoCheckpoint) {
        self.depth = self.depth.saturating_sub(1);
        while self.log.len() > cp.log_pos {
            let key = self.log.pop().unwrap();
            self.inner.remove(&key);
        }
        if self.depth == 0 {
            self.log.clear();
        }
    }
}

impl<K> std::ops::Deref for UndoBTreeSet<K> {
    type Target = BTreeSet<K>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

/// Undo-logged `HashSet` for monotonic warning deduplication sets.
pub(super) struct UndoHashSet<K> {
    inner: std::collections::HashSet<K>,
    depth: usize,
    log: Vec<K>,
}

impl<K> Default for UndoHashSet<K> {
    fn default() -> Self {
        Self {
            inner: std::collections::HashSet::new(),
            depth: 0,
            log: Vec::new(),
        }
    }
}

impl<K: Eq + std::hash::Hash + Clone> UndoHashSet<K> {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn clone_unlogged(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            depth: 0,
            log: Vec::new(),
        }
    }

    pub(super) fn log_len(&self) -> usize {
        self.log.len()
    }

    pub(super) fn new_entries_since(&self, log_pos: usize) -> Vec<K> {
        if log_pos >= self.log.len() {
            return Vec::new();
        }
        self.log[log_pos..].to_vec()
    }

    pub(super) fn insert(&mut self, key: K) -> bool {
        if self.depth > 0 {
            if self.inner.insert(key.clone()) {
                self.log.push(key);
                true
            } else {
                false
            }
        } else {
            self.inner.insert(key)
        }
    }

    pub(super) fn checkpoint(&mut self) -> UndoCheckpoint {
        self.depth += 1;
        UndoCheckpoint {
            log_pos: self.log.len(),
            saved_len: self.inner.len(),
        }
    }

    pub(super) fn commit(&mut self) {
        self.depth = self.depth.saturating_sub(1);
        if self.depth == 0 {
            self.log.clear();
        }
    }

    pub(super) fn rollback(&mut self, cp: UndoCheckpoint) {
        self.depth = self.depth.saturating_sub(1);
        while self.log.len() > cp.log_pos {
            let key = self.log.pop().unwrap();
            self.inner.remove(&key);
        }
        if self.depth == 0 {
            self.log.clear();
        }
    }
}

impl<K> std::ops::Deref for UndoHashSet<K> {
    type Target = std::collections::HashSet<K>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Disposition {
    Commit,
    Probe,
    RetainCode,
}

impl std::fmt::Display for Disposition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Commit => "(checking-disposition commit)",
            Self::Probe => "(checking-disposition probe)",
            Self::RetainCode => "(checking-disposition retain-code)",
        })
    }
}

/// Zero-allocation `Copy` modal flags snapshot extracted from [`Checker`].
/// Serves as the Phase-1 modular state grouping for transient checking modes
/// (`ACT-P0-12`) without disrupting concurrent edits to `program.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CheckingFlags {
    pub(super) numeric_defaults: bool,
    pub(super) allow_packed_pointer_projection: bool,
    pub(super) unsafe_depth: usize,
    pub(super) in_spec_context: usize,
    pub(super) in_program_predicate: usize,
    pub(super) in_required_comptime: bool,
    pub(super) in_staged_input: bool,
    pub(super) observing_type: bool,
    pub(super) probing_optional_branch: bool,
    pub(super) optional_target_probe: Option<hir::HirId>,
    pub(super) checking_open_behavior: bool,
    pub(super) in_unreachable_open_code: bool,
    pub(super) checking_default_behavior: bool,
    pub(super) describing_open_spread: bool,
    pub(super) describing_open_call: bool,
    pub(super) checking_method_contract: bool,
    pub(super) checking_contract: bool,
    pub(super) checking_code_generator: bool,
    pub(super) in_code_body: bool,
    pub(super) in_unselected_inline: bool,
    pub(super) in_unresolved_inline_branch: bool,
    pub(super) dependent_result_instantiation: bool,
    pub(super) dependent_signature_instantiation: bool,
    pub(super) preserve_effect_value: bool,
    pub(super) signature_owner: Option<OwnerId>,
    pub(super) comptime_callee_result: Option<hir::HirId>,
    pub(super) inline_selection: Option<(hir::HirId, usize)>,
    pub(super) required_entry_call: Option<(hir::HirId, Span)>,
    pub(super) executable_refinement_owner: Option<OwnerId>,
    pub(super) pending_initializer: Option<(OwnerId, bool)>,
    pub(super) refinement_subjects_len: usize,
}

impl CheckingFlags {
    pub(super) fn capture(checker: &Checker<'_, '_>) -> Self {
        Self {
            numeric_defaults: checker.numeric_defaults,
            allow_packed_pointer_projection: checker.allow_packed_pointer_projection,
            unsafe_depth: checker.unsafe_depth,
            in_spec_context: checker.in_spec_context,
            in_program_predicate: checker.in_program_predicate,
            in_required_comptime: checker.in_required_comptime,
            in_staged_input: checker.in_staged_input,
            observing_type: checker.observing_type,
            probing_optional_branch: checker.probing_optional_branch,
            optional_target_probe: checker.optional_target_probe,
            checking_open_behavior: checker.checking_open_behavior,
            in_unreachable_open_code: checker.in_unreachable_open_code,
            checking_default_behavior: checker.checking_default_behavior,
            describing_open_spread: checker.describing_open_spread,
            describing_open_call: checker.describing_open_call,
            checking_method_contract: checker.checking_method_contract,
            checking_contract: checker.checking_contract,
            checking_code_generator: checker.checking_code_generator,
            in_code_body: checker.in_code_body,
            in_unselected_inline: checker.in_unselected_inline,
            in_unresolved_inline_branch: checker.in_unresolved_inline_branch,
            dependent_result_instantiation: checker.dependent_result_instantiation,
            dependent_signature_instantiation: checker.dependent_signature_instantiation,
            preserve_effect_value: checker.preserve_effect_value,
            signature_owner: checker.signature_owner,
            comptime_callee_result: checker.comptime_callee_result,
            inline_selection: checker.inline_selection,
            required_entry_call: checker.required_entry_call,
            executable_refinement_owner: checker.executable_refinement_owner,
            pending_initializer: checker.pending_initializer,
            refinement_subjects_len: checker.refinement_subjects.len(),
        }
    }

    pub(super) fn restore(self, checker: &mut Checker<'_, '_>) {
        checker.numeric_defaults = self.numeric_defaults;
        checker.allow_packed_pointer_projection = self.allow_packed_pointer_projection;
        checker.unsafe_depth = self.unsafe_depth;
        checker.in_spec_context = self.in_spec_context;
        checker.in_program_predicate = self.in_program_predicate;
        checker.in_required_comptime = self.in_required_comptime;
        checker.in_staged_input = self.in_staged_input;
        checker.observing_type = self.observing_type;
        checker.probing_optional_branch = self.probing_optional_branch;
        checker.optional_target_probe = self.optional_target_probe;
        checker.checking_open_behavior = self.checking_open_behavior;
        checker.in_unreachable_open_code = self.in_unreachable_open_code;
        checker.checking_default_behavior = self.checking_default_behavior;
        checker.describing_open_spread = self.describing_open_spread;
        checker.describing_open_call = self.describing_open_call;
        checker.checking_method_contract = self.checking_method_contract;
        checker.checking_contract = self.checking_contract;
        checker.checking_code_generator = self.checking_code_generator;
        checker.in_code_body = self.in_code_body;
        checker.in_unselected_inline = self.in_unselected_inline;
        checker.in_unresolved_inline_branch = self.in_unresolved_inline_branch;
        checker.dependent_result_instantiation = self.dependent_result_instantiation;
        checker.dependent_signature_instantiation = self.dependent_signature_instantiation;
        checker.preserve_effect_value = self.preserve_effect_value;
        checker.signature_owner = self.signature_owner;
        checker.comptime_callee_result = self.comptime_callee_result;
        checker.inline_selection = self.inline_selection;
        checker.required_entry_call = self.required_entry_call;
        checker.executable_refinement_owner = self.executable_refinement_owner;
        checker.pending_initializer = self.pending_initializer;
        checker
            .refinement_subjects
            .truncate(self.refinement_subjects_len);
    }
}

/// Complete transient modal state snapshot (copyable flags + scoped cursors).
/// Restored on `Probe`, `RetainCode`, or error so early `?` exits cannot leak
/// unsafe/spec/effect/inline/predicate modes across expressions.
struct CheckingModeSnapshot {
    flags: CheckingFlags,
    effect_environment: Option<Vec<nir::effects::Operation>>,
    effect_resume_result: Option<Term>,
    structural_result_context: Option<(hir::HirId, crate::calls::InputContext)>,
    inline_match_input: Option<(hir::HirId, n::Expr, Term)>,
    old_scope: Option<OldScope>,
    tactic_frame: Option<(n::SourceRange, Vec<hir::HirId>, bool)>,
}

impl CheckingModeSnapshot {
    fn capture(checker: &Checker<'_, '_>) -> Self {
        Self {
            flags: CheckingFlags::capture(checker),
            effect_environment: checker.effect_environment.clone(),
            effect_resume_result: checker.effect_resume_result.clone(),
            structural_result_context: checker.structural_result_context.clone(),
            inline_match_input: checker.inline_match_input.clone(),
            old_scope: checker.old_scope.as_ref().map(|old| OldScope {
                owner: old.owner,
                active: old.active,
                bindings: old.bindings.clone(),
            }),
            tactic_frame: checker.tactic_frame.clone(),
        }
    }

    fn restore(self, checker: &mut Checker<'_, '_>) {
        self.flags.restore(checker);
        checker.effect_environment = self.effect_environment;
        checker.effect_resume_result = self.effect_resume_result;
        checker.structural_result_context = self.structural_result_context;
        checker.inline_match_input = self.inline_match_input;
        checker.old_scope = self.old_scope;
        checker.tactic_frame = self.tactic_frame;
    }
}

/// Speculative diagnostic state rolled back on `Probe` or error so rejected
/// candidates neither emit ghost warnings nor suppress warnings on the winning
/// branch.
struct DiagnosticCheckpoint {
    warnings_len: usize,
    warned_unreachable_match_arms: UndoCheckpoint,
    warned_bit_packed_instances: UndoCheckpoint,
}

impl DiagnosticCheckpoint {
    fn capture(checker: &mut Checker<'_, '_>) -> Self {
        Self {
            warnings_len: checker.warnings.len(),
            warned_unreachable_match_arms: checker.warned_unreachable_match_arms.checkpoint(),
            warned_bit_packed_instances: checker.warned_bit_packed_instances.checkpoint(),
        }
    }

    fn commit(self, checker: &mut Checker<'_, '_>) {
        checker.warned_unreachable_match_arms.commit();
        checker.warned_bit_packed_instances.commit();
    }

    fn restore(self, checker: &mut Checker<'_, '_>) {
        checker.warnings.truncate(self.warnings_len);
        checker
            .warned_unreachable_match_arms
            .rollback(self.warned_unreachable_match_arms);
        checker
            .warned_bit_packed_instances
            .rollback(self.warned_bit_packed_instances);
    }
}

impl std::fmt::Display for DiagnosticCheckpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(checking-diagnostics (warnings {}) (warned-unreachable {}) (warned-bit-packed {}))",
            self.warnings_len,
            self.warned_unreachable_match_arms.saved_len,
            self.warned_bit_packed_instances.saved_len,
        )
    }
}

/// Roll back any `pending_const_addresses` appended after `saved_len`, keeping
/// `pending_const_address_ids` and `pending_const_address_expectations`
/// synchronized with zero allocation when nothing was appended.
fn rollback_pending_const_addresses(
    addresses: &mut Vec<PendingConstAddress>,
    address_ids: &mut std::collections::HashMap<(DeclarationId, Term), nir::RuntimeId>,
    expectations: &mut Vec<(nir::RuntimeId, Term, Span)>,
    saved_addresses_len: usize,
    saved_expectations_len: usize,
) {
    expectations.truncate(saved_expectations_len);
    if addresses.len() > saved_addresses_len {
        let removed_ids: BTreeSet<nir::RuntimeId> = addresses
            .drain(saved_addresses_len..)
            .map(|entry| entry.id)
            .collect();
        address_ids.retain(|_, id| !removed_ids.contains(id));
    }
}

/// Retains original cell identities and owned graph contents, not cloned VM
/// values with new identities. Work is charged before snapshotting; restoration
/// consumes prepaid work, and never refunds checking/invocation fuel.
struct StorageCheckpoint {
    behavior_inputs: LocalBindings<Term>,
    behavior_values: LocalBindings<n::Expr>,
    data: BTreeMap<n::LocalId, Option<n::Expr>>,
    schema_invalidated: bool,
    cells: BTreeMap<n::LocalId, (n::Expr, GeneratorCell)>,
    graph: Option<comptime_interpretor::OwnedGraphCheckpoint>,
}

impl StorageCheckpoint {
    fn capture(checker: &mut Checker<'_, '_>, span: Span) -> Result<Self, Error> {
        let work = checker
            .generator_data
            .len()
            .saturating_add(checker.generator_cells.len())
            .saturating_add(checker.quote_holes.len());
        checker.required_steps = checker
            .required_steps
            .checked_sub(work as u64)
            .ok_or_else(|| error(span, "checking storage snapshot budget exhausted"))?;
        for value in checker.generator_data.values().flatten() {
            constants::charge_copy(value, &mut checker.required_steps, span)?;
        }
        for (value, _) in checker.generator_cells.values() {
            constants::charge_copy(value, &mut checker.required_steps, span)?;
        }
        let graph = if checker.generator_cells.is_empty() {
            None
        } else {
            let roots = checker
                .generator_cells
                .values()
                .map(|(_, cell)| cell.value())
                .collect::<Vec<_>>();
            Some(
                comptime_interpretor::OwnedGraphCheckpoint::capture_retained(
                    &roots,
                    &mut checker.required_steps,
                )
                .map_err(|failure| {
                    error(
                        span,
                        format!("checking storage checkpoint failed: {failure:?}"),
                    )
                })?,
            )
        };
        Ok(Self {
            behavior_inputs: checker.ordinary_behavior_inputs.clone(),
            behavior_values: checker.definition_refinements.behavior_values.clone(),
            data: checker.generator_data.clone(),
            schema_invalidated: checker.generator_schema_invalidated,
            cells: checker.generator_cells.clone(),
            graph,
        })
    }

    fn restore(self, checker: &mut Checker<'_, '_>, span: Span) -> Result<(), Error> {
        let restored = self.graph.map_or(Ok(()), |graph| graph.restore());
        checker.ordinary_behavior_inputs = self.behavior_inputs;
        checker.definition_refinements.behavior_values = self.behavior_values;
        checker.generator_data = self.data;
        checker.generator_schema_invalidated = self.schema_invalidated;
        checker.generator_cells = self.cells;
        restored.map_err(|failure| {
            error(
                span,
                format!("checking storage restoration failed: {failure:?}"),
            )
        })
    }
}

impl std::fmt::Display for StorageCheckpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(checking-storage (data")?;
        for (binding, value) in &self.data {
            write!(f, " (binding {binding}")?;
            if let Some(value) = value {
                write!(f, " {value}")?;
            }
            f.write_str(")")?;
        }
        write!(
            f,
            ") (schema-invalidated {}) (behavior-inputs",
            self.schema_invalidated
        )?;
        for (binding, ty) in &self.behavior_inputs {
            write!(f, " (binding {binding} {ty})")?;
        }
        f.write_str(") (behavior-values")?;
        for (binding, value) in &self.behavior_values {
            write!(f, " (binding {binding} {value})")?;
        }
        f.write_str(") (cells")?;
        for (binding, (snapshot, _)) in &self.cells {
            write!(f, " (binding {binding} {snapshot})")?;
        }
        f.write_str(")")?;
        if let Some(graph) = &self.graph {
            write!(f, " {graph}")?;
        }
        f.write_str(")")
    }
}

/// Candidate-private lexical observations. This is not a persistent world or
/// a VM checkpoint: shared declaration tables retain their existing owners.
struct LexicalCheckpoint {
    locals: LocalBindings<Term>,
    code: LocalBindings<cmtt::ExpressionCode>,
    patterns: LocalBindings<cmtt::patterns::PatternCode>,
    aliases: BTreeSet<OwnerId>,
    control: control::Context,
    captures: Vec<CaptureFrame>,
    immutable: BTreeSet<n::LocalId>,
    context: crate::ptc::Context,
    field_defaults: SourceBindings<n::Expr>,
    inputs: input_facts::State,
    open_staged_locals: BTreeSet<n::LocalId>,
    open_member_locals: BTreeSet<n::LocalId>,
    open_pending_callables: BTreeMap<n::LocalId, (usize, Option<Term>)>,
    local_write_versions: BTreeMap<n::LocalId, u64>,
    local_type_views: LocalBindings<Vec<Term>>,
    any_result_code_locals: BTreeSet<n::LocalId>,
    open_loop_transfers: BTreeMap<n::LocalId, open_functions::LoopTransfers>,
    unselected_prior_negations_len: usize,
    pending_spread_input_keys: BTreeSet<n::LocalId>,
    pending_len: Option<usize>,
}

impl LexicalCheckpoint {
    fn capture(checker: &Checker<'_, '_>) -> Self {
        Self {
            locals: checker.locals.clone(),
            code: checker.code_values.clone(),
            patterns: checker.pattern_codes.clone(),
            aliases: checker.aliases.clone(),
            control: checker.control.clone(),
            captures: checker.captures.clone(),
            immutable: checker.immutable.clone(),
            context: checker.context.clone(),
            field_defaults: checker.field_defaults.clone(),
            inputs: checker.input_facts.clone(),
            open_staged_locals: checker.open_staged_locals.clone(),
            open_member_locals: checker.open_member_locals.clone(),
            open_pending_callables: checker.open_pending_callables.clone(),
            local_write_versions: checker.local_write_versions.clone(),
            local_type_views: checker.local_type_views.clone(),
            any_result_code_locals: checker.any_result_code_locals.clone(),
            open_loop_transfers: checker.open_loop_transfers.clone(),
            unselected_prior_negations_len: checker.unselected_prior_negations.len(),
            pending_spread_input_keys: checker.pending_spread_inputs.keys().copied().collect(),
            pending_len: checker.pending_type_uses.as_ref().map(Vec::len),
        }
    }

    fn restore(self, checker: &mut Checker<'_, '_>) {
        if let (Some(pending), Some(len)) = (&mut checker.pending_type_uses, self.pending_len) {
            pending.truncate(len);
        }
        checker.locals = self.locals;
        checker.code_values = self.code;
        checker.pattern_codes = self.patterns;
        checker.aliases = self.aliases;
        checker.control = self.control;
        checker.captures = self.captures;
        checker.immutable = self.immutable;
        checker.context = self.context;
        checker.field_defaults = self.field_defaults;
        checker.input_facts = self.inputs;
        checker.open_staged_locals = self.open_staged_locals;
        checker.open_member_locals = self.open_member_locals;
        checker.open_pending_callables = self.open_pending_callables;
        checker.local_write_versions = self.local_write_versions;
        checker.local_type_views = self.local_type_views;
        checker.any_result_code_locals = self.any_result_code_locals;
        checker.open_loop_transfers = self.open_loop_transfers;
        checker
            .unselected_prior_negations
            .truncate(self.unselected_prior_negations_len);
        if checker.pending_spread_inputs.len() > self.pending_spread_input_keys.len() {
            checker
                .pending_spread_inputs
                .retain(|k, _| self.pending_spread_input_keys.contains(k));
        }
    }
}

/// Compiler state tied to retained elaborated NIR code (`Disposition::RetainCode`)
/// rather than lexical scope: rolled back only on `Probe` or error so quoted
/// blocks keep their synthetic dependency table, runtime origins/deliveries,
/// match plans, safety predicates, pending const addresses, pattern info tables,
/// and type-use stability obligations.
struct RetainedCheckpoint {
    checking_constructor_operands: Option<(OwnerId, SourceBindings<()>)>,
    operand_scope: Option<scoped_operands::Scope>,
    abstract_code_dependencies: BTreeMap<n::LocalId, BTreeSet<n::LocalId>>,
    local_runtime_origins: runtime_origins::LocalOrigins,
    local_runtime_deliveries: BTreeMap<nir::RuntimeId, LocalRuntimeDelivery>,
    pending_refinements_len: usize,
    pending_contract_projections_len: usize,
    signature_type_uses_len: usize,
    pending_default_stability_len: usize,
    pending_predicate_stability_len: usize,
    match_plans: UndoCheckpoint,
    safety_predicate_roles: BTreeMap<n::SourceRange, n::PredicateRole>,
    safety_predicate_labels: BTreeMap<n::SourceRange, String>,
    pending_const_addresses_len: usize,
    pending_const_address_expectations_len: usize,
    list_pattern_infos: UndoCheckpoint,
    range_pattern_infos: UndoCheckpoint,
    bitvec_pattern_infos: UndoCheckpoint,
    case_pattern_infos: UndoCheckpoint,
}

impl RetainedCheckpoint {
    fn capture(checker: &mut Checker<'_, '_>) -> Self {
        Self {
            checking_constructor_operands: checker.checking_constructor_operands.clone(),
            operand_scope: checker.operand_scope.clone(),
            abstract_code_dependencies: checker.abstract_code_dependencies.clone(),
            local_runtime_origins: checker.local_runtime_origins.clone(),
            local_runtime_deliveries: checker.local_runtime_deliveries.clone(),
            pending_refinements_len: checker.pending_refinements.len(),
            pending_contract_projections_len: checker.pending_contract_projections.len(),
            signature_type_uses_len: checker.signature_type_uses.len(),
            pending_default_stability_len: checker.pending_default_stability.len(),
            pending_predicate_stability_len: checker.pending_predicate_stability.len(),
            match_plans: checker.match_plans.checkpoint(),
            safety_predicate_roles: checker.safety_contracts.predicate_roles.clone(),
            safety_predicate_labels: checker.safety_contracts.predicate_labels.clone(),
            pending_const_addresses_len: checker.pending_const_addresses.len(),
            pending_const_address_expectations_len: checker
                .pending_const_address_expectations
                .len(),
            list_pattern_infos: checker.list_pattern_infos.checkpoint(),
            range_pattern_infos: checker.range_pattern_infos.checkpoint(),
            bitvec_pattern_infos: checker.bitvec_pattern_infos.checkpoint(),
            case_pattern_infos: checker.case_pattern_infos.checkpoint(),
        }
    }

    fn commit(self, checker: &mut Checker<'_, '_>) {
        checker.match_plans.commit();
        checker.list_pattern_infos.commit();
        checker.range_pattern_infos.commit();
        checker.bitvec_pattern_infos.commit();
        checker.case_pattern_infos.commit();
    }

    fn restore(self, checker: &mut Checker<'_, '_>) {
        checker.checking_constructor_operands = self.checking_constructor_operands;
        checker.operand_scope = self.operand_scope;
        checker
            .pending_refinements
            .truncate(self.pending_refinements_len);
        checker
            .pending_contract_projections
            .truncate(self.pending_contract_projections_len);
        checker
            .signature_type_uses
            .truncate(self.signature_type_uses_len);
        checker
            .pending_default_stability
            .truncate(self.pending_default_stability_len);
        checker
            .pending_predicate_stability
            .truncate(self.pending_predicate_stability_len);
        checker.abstract_code_dependencies = self.abstract_code_dependencies;
        checker.local_runtime_origins = self.local_runtime_origins;
        checker.local_runtime_deliveries = self.local_runtime_deliveries;
        checker.match_plans.rollback(self.match_plans);
        checker.safety_contracts.predicate_roles = self.safety_predicate_roles;
        checker.safety_contracts.predicate_labels = self.safety_predicate_labels;
        rollback_pending_const_addresses(
            &mut checker.pending_const_addresses,
            &mut checker.pending_const_address_ids,
            &mut checker.pending_const_address_expectations,
            self.pending_const_addresses_len,
            self.pending_const_address_expectations_len,
        );
        checker.list_pattern_infos.rollback(self.list_pattern_infos);
        checker
            .range_pattern_infos
            .rollback(self.range_pattern_infos);
        checker
            .bitvec_pattern_infos
            .rollback(self.bitvec_pattern_infos);
        checker.case_pattern_infos.rollback(self.case_pattern_infos);
    }
}

/// Owns the pre-attempt state across child checks. It deliberately cannot be
/// cloned: completion consumes rollback authority exactly once. There is no
/// Drop-based restoration because the active checker is not borrowed here.
#[must_use = "finish this checking attempt before leaving its active checker"]
pub(super) struct Attempt {
    span: Span,
    disposition: Disposition,
    lexical: LexicalCheckpoint,
    retained: RetainedCheckpoint,
    diagnostics: DiagnosticCheckpoint,
    mode: CheckingModeSnapshot,
    storage: StorageCheckpoint,
    generated_functions: generated_functions::Checkpoint,
    quote_holes: BTreeSet<n::LocalId>,
    defaults: bool,
    pattern_pending: Option<bool>,
}

impl Attempt {
    pub(super) fn begin(
        checker: &mut Checker<'_, '_>,
        span: Span,
        allow_defaults: bool,
        disposition: Disposition,
    ) -> Result<Self, Error> {
        // Failures while acquiring storage must not change the active numeric
        // mode. Fuel already spent on a failed acquisition is not restored.
        let _t = crate::timings::detail("attempt.begin");
        let storage = StorageCheckpoint::capture(checker, span)?;
        let lexical = LexicalCheckpoint::capture(checker);
        let retained = RetainedCheckpoint::capture(checker);
        let diagnostics = DiagnosticCheckpoint::capture(checker);
        let mode = CheckingModeSnapshot::capture(checker);
        let generated_functions = checker.generated_functions.checkpoint();
        Ok(Self {
            span,
            disposition,
            lexical,
            retained,
            diagnostics,
            mode,
            storage,
            generated_functions,
            quote_holes: checker.quote_holes.clone(),
            defaults: std::mem::replace(&mut checker.numeric_defaults, allow_defaults),
            pattern_pending: checker.pattern_quote_pending,
        })
    }

    pub(super) fn finish<T>(
        self,
        checker: &mut Checker<'_, '_>,
        result: Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        // Missing context is the only recoverable absence. Domain, budget and
        // restoration failures must still escape to the owning checking rule.
        match self.finish_checked(checker, result) {
            Ok(value) => Ok(Some(value)),
            Err(failure) if failure.needs_context => Ok(None),
            Err(failure) => Err(failure),
        }
    }

    /// Finish a mandatory source check without discarding its contextual
    /// diagnostic. The enclosing callable owns any retry with stronger inputs.
    pub(super) fn finish_checked<T>(
        self,
        checker: &mut Checker<'_, '_>,
        result: Result<T, Error>,
    ) -> Result<T, Error> {
        let _t = crate::timings::detail("attempt.finish");
        if self.disposition != Disposition::Commit || result.is_err() {
            self.lexical.restore(checker);
            self.mode.restore(checker);
        }
        checker.numeric_defaults = self.defaults;
        if self.disposition == Disposition::Probe || result.is_err() {
            self.retained.restore(checker);
            self.diagnostics.restore(checker);
            checker.pattern_quote_pending = self.pattern_pending;
            checker.quote_holes = self.quote_holes;
            let mut rolled_back_decls = Vec::new();
            for func in checker
                .generated_functions
                .bodies_since(self.generated_functions.bodies_count())
            {
                if func.declaration.package == u64::MAX - 1 {
                    rolled_back_decls.push(func.declaration);
                }
            }
            for (_, decl) in checker
                .generated_functions
                .reservations_since(self.generated_functions.reservations_count())
            {
                if decl.declaration.package == u64::MAX - 1 {
                    rolled_back_decls.push(decl.declaration);
                }
            }
            checker
                .generated_functions
                .rollback(self.generated_functions);
            for decl in rolled_back_decls {
                checker.contract_boundaries.remove(&decl);
                checker.safety_contracts.levels.remove(&decl);
                checker.safety_contracts.decreases.remove(&decl);
            }
            self.storage.restore(checker, self.span)?;
        } else {
            self.retained.commit(checker);
            self.diagnostics.commit(checker);
        }
        result
    }
}

impl std::fmt::Display for LexicalCheckpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(checking-lexical (locals")?;
        for (binding, ty) in &self.locals {
            write!(f, " (binding {binding} {ty})")?;
        }
        f.write_str(") (code")?;
        for (binding, code) in &self.code {
            write!(f, " (binding {binding} {code})")?;
        }
        f.write_str(") (patterns")?;
        for (binding, code) in &self.patterns {
            write!(f, " (binding {binding} {code})")?;
        }
        f.write_str(") (aliases")?;
        for alias in &self.aliases {
            write!(f, " {alias}")?;
        }
        f.write_str(") (captures")?;
        for capture in &self.captures {
            write!(f, " (capture-frame (comptime {}) (outer", capture.comptime)?;
            for binding in &capture.outer {
                write!(f, " {binding}")?;
            }
            f.write_str(") (values")?;
            for value in &capture.values {
                write!(f, " {value}")?;
            }
            f.write_str("))")?;
        }
        f.write_str(") (immutable")?;
        for binding in &self.immutable {
            write!(f, " {binding}")?;
        }
        f.write_str(") (field-defaults")?;
        for (field, value) in &self.field_defaults {
            write!(f, " (field {field} {value})")?;
        }
        f.write_str(") (open-staged-locals")?;
        for binding in &self.open_staged_locals {
            write!(f, " {binding}")?;
        }
        f.write_str(") (open-member-locals")?;
        for binding in &self.open_member_locals {
            write!(f, " {binding}")?;
        }
        f.write_str(") (local-write-versions")?;
        for (binding, version) in &self.local_write_versions {
            write!(f, " (binding {binding} {version})")?;
        }
        write!(
            f,
            ") (local-type-views {}) (pending-type-uses",
            self.local_type_views.len()
        )?;
        if let Some(len) = self.pending_len {
            write!(f, " {len}")?;
        }
        write!(f, ") {} {} {})", self.control, self.context, self.inputs)
    }
}

impl std::fmt::Display for RetainedCheckpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(checking-retained")?;
        if let Some((owner, sites)) = &self.checking_constructor_operands {
            write!(f, " (constructor-type-operands {owner}")?;
            for (site, ()) in sites {
                write!(f, " {}", local(*site))?;
            }
            f.write_str(")")?;
        }
        f.write_str(" (abstract-code-dependencies")?;
        for (binding, deps) in &self.abstract_code_dependencies {
            write!(f, " (binding {binding}")?;
            for dep in deps {
                write!(f, " {dep}")?;
            }
            f.write_str(")")?;
        }
        write!(
            f,
            ") (local-runtime-origins {}) (local-runtime-deliveries {}) (pending-refinements {}) (pending-contract-projections {}) (signature-type-uses {}) (pending-default-stability {}) (pending-predicate-stability {}) (match-plans {}) (safety-predicates {} {}) (pending-const-addresses {} {}))",
            self.local_runtime_origins.ids.len(),
            self.local_runtime_deliveries.len(),
            self.pending_refinements_len,
            self.pending_contract_projections_len,
            self.signature_type_uses_len,
            self.pending_default_stability_len,
            self.pending_predicate_stability_len,
            self.match_plans.saved_len,
            self.safety_predicate_roles.len(),
            self.safety_predicate_labels.len(),
            self.pending_const_addresses_len,
            self.pending_const_address_expectations_len,
        )
    }
}

impl std::fmt::Display for Attempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(checking-attempt (source {}) {} (parent-defaults {}) (pattern-pending",
            source(self.span),
            self.disposition,
            self.defaults
        )?;
        if let Some(pending) = self.pattern_pending {
            write!(f, " {pending}")?;
        }
        f.write_str(") (quote-holes")?;
        for hole in &self.quote_holes {
            write!(f, " {hole}")?;
        }
        write!(
            f,
            ") {} {} {} {} {})",
            self.generated_functions,
            self.lexical,
            self.retained,
            self.diagnostics,
            self.storage
        )
    }
}

impl Checker<'_, '_> {
    /// Synchronous adapter over the owned attempt boundary. Child drivers may
    /// retain the same boundary without retaining this Rust closure frame.
    pub(super) fn checking_attempt(
        &mut self,
        span: Span,
        allow_defaults: bool,
        disposition: Disposition,
        check: impl FnOnce(&mut Self) -> Result<n::Expr, Error>,
    ) -> Result<Option<n::Expr>, Error> {
        let attempt = Attempt::begin(self, span, allow_defaults, disposition)?;
        let result = check(self);
        attempt.finish(self, result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_flags() -> CheckingFlags {
        CheckingFlags {
            numeric_defaults: false,
            allow_packed_pointer_projection: false,
            unsafe_depth: 0,
            in_spec_context: 0,
            in_program_predicate: 0,
            in_required_comptime: false,
            in_staged_input: false,
            observing_type: false,
            probing_optional_branch: false,
            optional_target_probe: None,
            checking_open_behavior: false,
            in_unreachable_open_code: false,
            checking_default_behavior: false,
            describing_open_spread: false,
            describing_open_call: false,
            checking_method_contract: false,
            checking_contract: false,
            checking_code_generator: false,
            in_code_body: false,
            in_unselected_inline: false,
            in_unresolved_inline_branch: false,
            dependent_result_instantiation: false,
            dependent_signature_instantiation: false,
            preserve_effect_value: false,
            signature_owner: None,
            comptime_callee_result: None,
            inline_selection: None,
            required_entry_call: None,
            executable_refinement_owner: None,
            pending_initializer: None,
            refinement_subjects_len: 0,
        }
    }

    #[test]
    fn owned_attempt_dump_separates_lexical_observations_and_storage() {
        let id = n::LocalId { owner: 2, index: 3 };
        let lexical = LexicalCheckpoint {
            locals: LocalBindings::from([(
                id,
                Term::NormalForm {
                    head: DeclarationId {
                        package: 1,
                        local: 4,
                    },
                    sort: Sort::Type,
                    arguments: vec![Term::String("parent\"\n".into())],
                },
            )]),
            code: LocalBindings::default(),
            patterns: LocalBindings::default(),
            aliases: BTreeSet::new(),
            control: control::Context {
                result: Some(p(P::Bool)),
                ..Default::default()
            },
            captures: vec![],
            immutable: BTreeSet::from([id]),
            context: crate::ptc::Context::default(),
            field_defaults: SourceBindings::default(),
            inputs: input_facts::State::default(),
            open_staged_locals: BTreeSet::new(),
            open_member_locals: BTreeSet::new(),
            open_pending_callables: BTreeMap::new(),
            local_write_versions: BTreeMap::new(),
            local_type_views: LocalBindings::default(),
            any_result_code_locals: BTreeSet::new(),
            open_loop_transfers: BTreeMap::new(),
            unselected_prior_negations_len: 0,
            pending_spread_input_keys: BTreeSet::new(),
            pending_len: Some(7),
        };
        let retained = RetainedCheckpoint {
            checking_constructor_operands: None,
            operand_scope: None,
            abstract_code_dependencies: BTreeMap::new(),
            local_runtime_origins: Default::default(),
            local_runtime_deliveries: BTreeMap::new(),
            pending_refinements_len: 0,
            pending_contract_projections_len: 0,
            signature_type_uses_len: 0,
            pending_default_stability_len: 0,
            pending_predicate_stability_len: 0,
            match_plans: UndoCheckpoint::default(),
            safety_predicate_roles: BTreeMap::new(),
            safety_predicate_labels: BTreeMap::new(),
            pending_const_addresses_len: 0,
            pending_const_address_expectations_len: 0,
            list_pattern_infos: UndoCheckpoint::default(),
            range_pattern_infos: UndoCheckpoint::default(),
            bitvec_pattern_infos: UndoCheckpoint::default(),
            case_pattern_infos: UndoCheckpoint::default(),
        };
        let attempt = Attempt {
            span: Span::default(),
            disposition: Disposition::RetainCode,
            lexical,
            retained,
            diagnostics: DiagnosticCheckpoint {
                warnings_len: 0,
                warned_unreachable_match_arms: UndoCheckpoint::default(),
                warned_bit_packed_instances: UndoCheckpoint::default(),
            },
            mode: CheckingModeSnapshot {
                flags: empty_flags(),
                effect_environment: None,
                effect_resume_result: None,
                structural_result_context: None,
                inline_match_input: None,
                old_scope: None,
                tactic_frame: None,
            },
            storage: StorageCheckpoint {
                behavior_inputs: LocalBindings::default(),
                behavior_values: LocalBindings::default(),
                data: BTreeMap::new(),
                schema_invalidated: true,
                cells: BTreeMap::new(),
                graph: None,
            },
            generated_functions: generated_functions::GeneratedFunctions::default().checkpoint(),
            quote_holes: BTreeSet::from([n::LocalId {
                owner: 1,
                index: 11,
            }]),
            defaults: false,
            pattern_pending: Some(true),
        };
        let dump = attempt.to_string();
        assert!(dump.starts_with("(checking-attempt "), "{dump}");
        for expected in [
            "(checking-disposition retain-code)",
            "(parent-defaults false)",
            "(pattern-pending true)",
            "(quote-holes (local 1 11))",
            "(pending-type-uses 7)",
            "(checking-lexical ",
            "(checking-retained ",
            "(checking-diagnostics ",
            "(checking-storage ",
            "(schema-invalidated true)",
            "parent\\\"\\n",
        ] {
            assert!(dump.contains(expected), "missing {expected}: {dump}");
        }
        assert!(!dump.contains('\n'), "{dump}");
    }

    #[test]
    fn rollback_pending_const_addresses_removes_only_speculative_tail_and_ids() {
        let decl_keep = DeclarationId {
            package: 1,
            local: 1,
        };
        let decl_drop = DeclarationId {
            package: 1,
            local: 2,
        };
        let id_keep = nir::RuntimeId {
            instance: 0,
            local: 10,
        };
        let id_drop = nir::RuntimeId {
            instance: 0,
            local: 11,
        };
        let dummy_expr = n::Expr {
            ty: p(P::Bool),
            kind: K::Literal(n::Literal::Bool(true)),
            source: n::SourceRange { start: 0, end: 0 },
        };

        let mut addresses = vec![
            PendingConstAddress {
                id: id_keep,
                declaration: decl_keep,
                ref_span: Span::default(),
                inner_hir_id: hir::HirId::make_owner(OwnerId::INVALID),
                inner_span: Span::default(),
                const_expr: dummy_expr.clone(),
            },
            PendingConstAddress {
                id: id_drop,
                declaration: decl_drop,
                ref_span: Span::default(),
                inner_hir_id: hir::HirId::make_owner(OwnerId::INVALID),
                inner_span: Span::default(),
                const_expr: dummy_expr,
            },
        ];
        let mut address_ids = std::collections::HashMap::from([
            ((decl_keep, p(P::Bool)), id_keep),
            ((decl_drop, p(P::Bool)), id_drop),
        ]);
        let mut expectations = vec![
            (id_keep, p(P::Bool), Span::default()),
            (id_drop, p(P::Bool), Span::default()),
        ];

        rollback_pending_const_addresses(&mut addresses, &mut address_ids, &mut expectations, 1, 1);
        assert_eq!(addresses.len(), 1);
        assert_eq!(addresses[0].id, id_keep);
        assert_eq!(expectations.len(), 1);
        assert_eq!(expectations[0].0, id_keep);
        assert!(address_ids.contains_key(&(decl_keep, p(P::Bool))));
        assert!(!address_ids.contains_key(&(decl_drop, p(P::Bool))));
    }

    #[test]
    fn checking_flags_is_copy_and_preserves_every_modal_field() {
        let mut flags = empty_flags();
        flags.unsafe_depth = 2;
        flags.in_spec_context = 1;
        flags.in_program_predicate = 3;
        flags.allow_packed_pointer_projection = true;
        flags.observing_type = true;
        flags.probing_optional_branch = true;
        let copy = flags;
        assert_eq!(flags, copy);
        assert_eq!(copy.unsafe_depth, 2);
        assert_eq!(copy.in_spec_context, 1);
        assert_eq!(copy.in_program_predicate, 3);
        assert!(copy.allow_packed_pointer_projection);
        assert!(copy.observing_type);
        assert!(copy.probing_optional_branch);
    }
}
