//! Snapshot, binary codec, and direct hydration of the closed-upstream
//! declaration world (`UpstreamDeclarationWorld`) at the exact Phase A -> Phase B
//! boundary of [`elaborate_candidate`].
//!
//! When the upstream package prefix is unchanged and verified, hydrating
//! `Checker` directly from `UpstreamDeclarationWorld` skips re-running all
//! upstream telescope, self-type, clause, attribute, interface/coherence,
//! nominal, alias, constant, contract, and default passes while leaving
//! `Checker` bit-identical entering downstream Phase B elaboration.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Owner-ID half-open filter controlling stratified Phase A (closed upstream
/// prefix) vs Phase B (downstream suffix) elaboration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OwnerRange {
    All,
    Prefix(u32),
    Suffix(u32),
}

impl OwnerRange {
    #[inline]
    pub(super) fn contains(self, owner: OwnerId) -> bool {
        let raw = owner.def_id.raw();
        match self {
            Self::All => true,
            Self::Prefix(end) => raw < end,
            Self::Suffix(end) => raw >= end,
        }
    }
}

/// Return the exclusive upper bound (`OwnerId.def_id.raw()`) of the closed
/// upstream package prefix recorded by `ast_lowering`, verifying that every
/// owner strictly below `end` with a resolved definition belongs to
/// `upstream_packages`.
pub(super) fn compute_upstream_owner_end(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    upstream_packages: &BTreeSet<u64>,
) -> Option<u32> {
    if upstream_packages.is_empty() {
        return None;
    }
    let end = package.upstream_owner_end?;
    if end == 0 {
        return None;
    }
    for (owner, _) in package.owners() {
        if let Some(def) = package.owner_definition(owner) {
            let pkg = semantic_package(package_identities, def.pkg);
            if owner.def_id.raw() < end {
                if !upstream_packages.contains(&pkg) {
                    return None;
                }
            } else if upstream_packages.contains(&pkg) {
                // An upstream item lives past `upstream_owner_end` (for example an
                // un-pre-expanded upstream `derive`), so `[0..end)` is not closed.
                return None;
            }
        }
    }
    Some(end)
}

#[derive(Clone, Debug, PartialEq)]
enum SerializedOpenAnnotation {
    Known(Term),
    Description(n::DescriptionLiteral),
    InputType { slot: usize },
    Suspended { owner: OwnerId, slot: usize },
}

#[derive(Clone, Debug, PartialEq)]
struct SerializedOpenDefinition {
    parameters: Vec<(Sort, SerializedOpenAnnotation)>,
    result: SerializedOpenAnnotation,
    default_types: BTreeMap<usize, Term>,
    default_dependencies: BTreeMap<usize, BTreeSet<usize>>,
    regions: open_functions::CheckedRegions,
    checked: bool,
    requires_open_instance: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct SerializedObservedAssoc {
    projection: Term,
    implementation: DeclarationId,
    member: DeclarationId,
    arguments: Vec<Term>,
    result: Term,
    source: n::SourceRange,
    conflict: Option<n::SourceRange>,
}

/// Runtime-only pre-built indices computed in parallel during `FLUB` decoding
/// so `hydrate` / `hydrate_owned` can move them directly into `Checker` in O(1).
pub(super) struct PrebakedWorldIndices {
    builtin_implementation_packages: BTreeSet<u64>,
    target: Option<nir::target::TargetData>,
    checked_traits: Arc<interfaces::CheckedTraits>,
    checked_traits_steps: u64,
    implementation_index: crate::implementation::Index,
    inherent_index: crate::implementation::InherentIndex,
}

#[derive(Default)]
struct PrebakedSlot(std::sync::Mutex<Option<Box<PrebakedWorldIndices>>>);

impl PrebakedSlot {
    fn put(&self, indices: PrebakedWorldIndices) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = Some(Box::new(indices));
        }
    }

    fn take(&self) -> Option<Box<PrebakedWorldIndices>> {
        self.0.lock().ok().and_then(|mut guard| guard.take())
    }
}

impl Clone for PrebakedSlot {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for PrebakedSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrebakedSlot")
    }
}

/// Compact match metadata copied out of [`UpstreamDeclarationWorld`] so
/// pre-hydration checks (`world_matches_upstream`, `derivation_defaults`) never
/// need to hold or clone the full declaration world when moving it in single-shot mode.
#[derive(Clone, Debug)]
pub struct WorldMatchMeta {
    pub upstream_owner_end: u32,
    pub upstream_packages: BTreeSet<u64>,
    pub def_identity_base: u32,
    pub def_identity_delta: u32,
    pub def_identity_escapes: bool,
    pub(super) derivation_defaults: BTreeMap<(OwnerId, u32), OwnerId>,
    pub(super) validated_deriver_attrs: BTreeSet<OwnerId>,
}

impl WorldMatchMeta {
    pub(super) fn matches(
        &self,
        checker: &Checker<'_, '_>,
        upstream_owner_end: u32,
        verified_upstream_packages: &BTreeSet<u64>,
    ) -> bool {
        if self.upstream_owner_end != upstream_owner_end
            || self.upstream_packages != *verified_upstream_packages
        {
            return false;
        }
        if self.def_identity_delta != 0
            && self.def_identity_escapes
            && checker.definition_identities.next() != self.def_identity_base
        {
            return false;
        }
        true
    }
}

/// Complete, immutable snapshot of `Checker` after elaborating the closed
/// upstream prefix `[0 .. upstream_owner_end)` through Phase A (all declaration,
/// attribute, interface, coherence, nominal, alias, constant, contract, and
/// default passes).
#[derive(Clone, Debug)]
pub struct UpstreamDeclarationWorld {
    pub upstream_owner_end: u32,
    pub upstream_packages: BTreeSet<u64>,
    pub(super) upstream_function_owners: Vec<OwnerId>,
    pub(super) refinements: nir::refinements::Refinements,

    // Telescopes, self types, and signatures.
    type_parameters: BTreeMap<OwnerId, Vec<DeclarationId>>,
    trait_parameter_types: BTreeMap<OwnerId, Vec<Term>>,
    parameter_domain_owners: Vec<(DeclarationId, OwnerId)>,
    self_types: BTreeMap<OwnerId, Term>,
    self_containers: BTreeMap<OwnerId, OwnerId>,
    trait_memberships: Vec<(OwnerId, Vec<OwnerId>)>,
    signatures: BTreeMap<OwnerId, Term>,
    interface_signatures: BTreeMap<OwnerId, Term>,
    signature_domains: BTreeMap<OwnerId, Vec<(Sort, Option<Term>)>>,
    normal_parameters: BTreeMap<OwnerId, Vec<(DeclarationId, n::LocalId, Term)>>,
    lexical_input_domains: BTreeMap<DeclarationId, Term>,
    lexical_input_plans: BTreeMap<OwnerId, Vec<(DeclarationId, Sort, Option<hir::HirId>)>>,
    callable_type_inputs: BTreeMap<n::LocalId, Option<(DeclarationId, Term)>>,

    // Contracts and capabilities.
    requirements: BTreeMap<OwnerId, Vec<n::TypePredicate>>,
    result_guarantees: BTreeMap<OwnerId, (DeclarationId, Vec<n::TypePredicate>)>,
    capabilities: BTreeMap<OwnerId, Vec<n::TraitRequirement>>,
    /// `(owner, req_clause_indices, ensures_clause_indices, decreases_clause_indices, outcome_clause_index)`
    /// into each owner's HIR `clause_constraints` slice for O(1) reconstruction
    /// of `program_requirements`, `program_postconditions`, `program_decreases`, and `program_outcomes`.
    program_contract_indices: Vec<(OwnerId, Vec<usize>, Vec<usize>, Vec<usize>, Option<usize>)>,

    // Nominals, statics, aliases, constants, defaults.
    structs: BTreeMap<DeclarationId, n::Struct>,
    enums: BTreeMap<DeclarationId, n::Enum>,
    newtypes: BTreeMap<DeclarationId, nir::newtypes::Newtype>,
    alias_contracts: BTreeMap<DeclarationId, nir::type_aliases::Contract>,
    statics: BTreeMap<OwnerId, n::Static>,
    aliases: BTreeSet<OwnerId>,
    completed_aliases: Vec<(OwnerId, Vec<Term>, Vec<Term>, CompletedType)>,
    checked_alias_definitions: BTreeSet<OwnerId>,
    abstract_alias_types: BTreeSet<DeclarationId>,
    alias_scopes: BTreeMap<OwnerId, Option<OwnerId>>,
    alias_type_views: BTreeMap<OwnerId, Vec<Term>>,
    constants: BTreeMap<OwnerId, n::Expr>,
    defaults: BTreeMap<OwnerId, Vec<Option<n::Expr>>>,
    field_defaults: Vec<(hir::HirId, n::Expr)>,

    // Interfaces and implementations.
    checked_traits: Vec<n::Trait>,
    checked_implementations: Vec<n::Implementation>,
    named_implementations: BTreeMap<DeclarationId, NamedImplInfo>,
    associated_initializers: BTreeMap<(DeclarationId, DeclarationId), interfaces::AssociatedRecipe>,
    implementation_relationships: BTreeMap<DeclarationId, DeclarationId>,
    complementary_associated: Vec<((DeclarationId, DeclarationId), interfaces::AssociatedRecipe)>,
    associated_definition_equations: BTreeMap<DeclarationId, Vec<(Term, Term)>>,
    observed_associated_types: Vec<SerializedObservedAssoc>,
    member_phases: BTreeMap<OwnerId, n::TraitPhase>,
    inherited_pure_methods: BTreeSet<OwnerId>,

    // Attributes, layout, storage, reflection, phase flags.
    definition_attributes: n::DefinitionAttributes,
    member_attributes: n::MemberAttributes,
    packed_structs: BTreeMap<OwnerId, n::PackedMode>,
    packed_struct_sources: BTreeMap<OwnerId, n::SourceRange>,
    volatile_storage: n::VolatileStorage,
    layout_alignments: n::LayoutAlignments,
    intrinsic_enums: BTreeSet<OwnerId>,
    direct_passing_effects: BTreeMap<OwnerId, bool>,
    pattern_stable_cases: BTreeSet<OwnerId>,
    quote_fn_template_flags: BTreeMap<OwnerId, attributes::QuoteFnTemplateFlags>,
    quote_fn_arms_by_template: BTreeMap<OwnerId, Vec<OwnerId>>,
    pattern_fn_arm_targets: BTreeMap<OwnerId, OwnerId>,
    computed_scalar_packets: BTreeSet<DeclarationId>,
    code_packet_nominals: BTreeSet<DeclarationId>,
    internal_return_empty_replacements: BTreeMap<(u32, u32), DeclarationId>,
    reflection_spans: n::ReflectionSpans,

    // Open functions, generators, runtime domains, side tables, cursors.
    open_functions: BTreeMap<OwnerId, SerializedOpenDefinition>,
    default_behavior_functions: BTreeSet<OwnerId>,
    closed_const_regions: BTreeMap<OwnerId, open_functions::CheckedRegions>,
    code_generators: BTreeMap<OwnerId, cmtt::Generator>,
    pattern_generators: BTreeMap<OwnerId, cmtt::patterns::PatternGenerator>,
    data_consumers: BTreeMap<OwnerId, cmtt::Generator<Term>>,
    runtime_domains: BTreeMap<nir::RuntimeId, Term>,
    global_runtime_origin_ids: Vec<(GlobalRuntimeOrigin, nir::RuntimeId)>,
    global_runtime_deliveries: BTreeMap<nir::RuntimeId, n::Expr>,
    next_runtime_id: u32,
    next_temporary_binding: u32,
    def_identity_base: u32,
    def_identity_delta: u32,
    def_identity_escapes: bool,
    expansion_sources: Vec<n::ExpansionSource>,
    generated_functions_next: u32,
    generated_functions_bodies: Vec<n::Function>,
    match_plans: n::MatchPlans,
    safety_contracts: n::SafetyContracts,
    contract_boundaries: BTreeMap<DeclarationId, n::ContractBoundary>,
    ordinary_behavior_functions: Vec<n::Function>,
    checked_runtime_functions: BTreeMap<OwnerId, n::Function>,
    spec_functions: BTreeMap<OwnerId, n::Function>,
    published_local_implementations: Vec<n::Implementation>,
    published_local_method_templates: BTreeMap<DeclarationId, OwnerId>,
    tracked_build_keys: BTreeSet<String>,
    /// Upstream `ResolveDerivationDefaults` results (owners strictly `< upstream_owner_end`),
    /// enabling downstream-only compiles with no downstream derivation defaults/attrs to
    /// skip the full pre-expansion `ResolveDerivationDefaults` pass.
    pub(super) derivation_defaults: BTreeMap<(OwnerId, u32), OwnerId>,
    pub(super) validated_deriver_attrs: BTreeSet<OwnerId>,
    /// Inputs needed to prebake `CheckedTraits`, `implementation_index`, and
    /// `inherent_index` standalone on a background worker thread.
    builtin_implementation_packages: BTreeSet<u64>,
    target: Option<nir::target::TargetData>,
    normal_form_metadata: Vec<nir::normal_forms::Head>,
    normal_form_results: BTreeMap<DeclarationId, Term>,
    /// Pre-computed canonical declaration paths for upstream owners `< upstream_owner_end`.
    declaration_paths: BTreeMap<DeclarationId, n::CanonicalDeclarationPath>,
    prebaked: PrebakedSlot,
}

fn item_clause_constraints<'h>(
    item: &'h hir::item::Item<'h>,
) -> &'h [hir::clause::ClauseConstraint<'h>] {
    match &item.kind {
        ItemKind::Fn(sig, _)
        | ItemKind::Case(sig, _)
        | ItemKind::FnDeclaration(sig)
        | ItemKind::Effect(sig, _) => sig.clause_constraints,
        ItemKind::EffectGroup(group) => group.clause_constraints,
        ItemKind::TypeAlias(_, _, constraints) | ItemKind::Newtype(_, _, constraints) => {
            constraints
        }
        ItemKind::Struct(def) => def.clause_constraints,
        ItemKind::Enum(def) => def.clause_constraints,
        ItemKind::Impl(def) => def.clause_constraints,
        ItemKind::Deriver(def) => def.clause_constraints,
        ItemKind::Derive(req) => req.clause_constraints,
        ItemKind::Trait(def) => def.clause_constraints,
        ItemKind::Associated(def) => def.clause_constraints,
        _ => &[],
    }
}

fn clause_inner_expr<'h>(clause: &'h hir::clause::ClauseConstraint<'h>) -> Option<&'h Expr<'h>> {
    match &clause.kind {
        hir::clause::ClauseConstraintKind::Requires(e)
        | hir::clause::ClauseConstraintKind::Ensures(e)
        | hir::clause::ClauseConstraintKind::Decreases(e) => Some(*e),
        _ => None,
    }
}

fn serialize_annotation(
    owner: OwnerId,
    slot: usize,
    ann: &open_functions::Annotation,
) -> SerializedOpenAnnotation {
    match ann {
        open_functions::Annotation::Known(ty) => SerializedOpenAnnotation::Known(ty.clone()),
        open_functions::Annotation::Description(d) => {
            SerializedOpenAnnotation::Description(d.clone())
        }
        open_functions::Annotation::InputType { slot } => {
            SerializedOpenAnnotation::InputType { slot: *slot }
        }
        open_functions::Annotation::Suspended { owner, slot } => {
            SerializedOpenAnnotation::Suspended {
                owner: *owner,
                slot: *slot,
            }
        }
        // `Pending(Arc<PreparedRequired>)` is a session-local memoized
        // compilation of the `defer` annotation expression; `Suspended`
        // preserves identical on-demand evaluation semantics without re-running
        // declaration-side signature elaboration during hydration.
        open_functions::Annotation::Pending(_) => {
            SerializedOpenAnnotation::Suspended { owner, slot }
        }
    }
}

fn deserialize_annotation(ann: SerializedOpenAnnotation) -> open_functions::Annotation {
    match ann {
        SerializedOpenAnnotation::Known(ty) => open_functions::Annotation::Known(ty),
        SerializedOpenAnnotation::Description(d) => open_functions::Annotation::Description(d),
        SerializedOpenAnnotation::InputType { slot } => {
            open_functions::Annotation::InputType { slot }
        }
        SerializedOpenAnnotation::Suspended { owner, slot } => {
            open_functions::Annotation::Suspended { owner, slot }
        }
    }
}

impl UpstreamDeclarationWorld {
    /// Capture the complete closed-upstream declaration world immediately after
    /// Phase A finishes (before any downstream owner has been elaborated).
    ///
    /// Returns `None` if session-local state (`refinements`, pending const
    /// addresses, or non-empty generated function reservations) prevents an
    /// exact cross-process snapshot.
    pub(super) fn capture(
        checker: &Checker<'_, '_>,
        upstream_owner_end: u32,
        upstream_packages: BTreeSet<u64>,
        upstream_function_owners: Vec<OwnerId>,
        before_phase_a_def_id: u32,
    ) -> Option<Self> {
        if !checker.pending_refinements.is_empty()
            || !checker.pending_const_addresses.is_empty()
            || checker.generated_functions.reservations_len() != 0
            || checker.generated_functions.checking_len() != 0
        {
            return None;
        }
        let after_def_id = checker.definition_identities.next();
        let def_identity_delta = after_def_id.checked_sub(before_phase_a_def_id)?;

        // Map `program_requirements` / `program_postconditions` / `program_decreases`
        // `&'h Expr<'h>` slices back to indices into each owner's `clause_constraints`.
        let mut program_contract_indices = Vec::new();
        let mut contract_owners: BTreeSet<OwnerId> = BTreeSet::new();
        for (&o, v) in &checker.program_requirements {
            if !v.is_empty() || !checker.requirements.contains_key(&o) {
                contract_owners.insert(o);
            }
        }
        for (&o, v) in &checker.program_postconditions {
            if !v.is_empty() || !checker.requirements.contains_key(&o) {
                contract_owners.insert(o);
            }
        }
        for (&o, v) in &checker.program_decreases {
            if !v.is_empty() || !checker.requirements.contains_key(&o) {
                contract_owners.insert(o);
            }
        }
        for &o in checker.program_outcomes.keys() {
            contract_owners.insert(o);
        }
        for owner in contract_owners {
            let item = checker.package.item(owner)?;
            let clauses = item_clause_constraints(item);
            let find_indices = |exprs: Option<&Vec<&Expr<'_>>>| -> Option<Vec<usize>> {
                let Some(exprs) = exprs else {
                    return Some(Vec::new());
                };
                let mut out = Vec::with_capacity(exprs.len());
                for &expr in exprs {
                    let idx = clauses.iter().position(|c| {
                        clause_inner_expr(c).is_some_and(|inner| std::ptr::eq(inner, expr))
                    })?;
                    out.push(idx);
                }
                Some(out)
            };
            let req = find_indices(checker.program_requirements.get(&owner))?;
            let post = find_indices(checker.program_postconditions.get(&owner))?;
            let dec = find_indices(checker.program_decreases.get(&owner))?;
            let outcome = match checker.program_outcomes.get(&owner) {
                None => None,
                Some((_, span)) => Some(clauses.iter().position(|c| {
                    matches!(c.kind, hir::clause::ClauseConstraintKind::Outcome(_))
                        && c.span == *span
                })?),
            };
            program_contract_indices.push((owner, req, post, dec, outcome));
        }

        // Capture open functions (`Pending` memoized annotations downgrade
        // cleanly to `Suspended` for zero-drift hydration).
        let mut open_functions = BTreeMap::new();
        for (&owner, def) in &checker.open_functions {
            let (params, result, default_types, default_deps, regions, checked, req_open) =
                def.raw_parts();
            let ser_params: Vec<(Sort, SerializedOpenAnnotation)> = params
                .iter()
                .enumerate()
                .map(|(slot, (sort, ann))| (*sort, serialize_annotation(owner, slot, ann)))
                .collect();
            let ser_res = serialize_annotation(owner, params.len(), result);
            open_functions.insert(
                owner,
                SerializedOpenDefinition {
                    parameters: ser_params,
                    result: ser_res,
                    default_types: default_types.clone(),
                    default_dependencies: default_deps.clone(),
                    regions: regions.clone(),
                    checked,
                    requires_open_instance: req_open,
                },
            );
        }

        // Capture `observed_associated_types` by resolving each `ProgramIdentity`
        // back to `(implementation, member)` in `checked_implementations`.
        let mut observed_associated_types = Vec::new();
        if !checker.observed_associated_types.is_empty() {
            let mut program_to_member: Vec<(
                DeclarationId,
                DeclarationId,
                nir::associated_initializers::ProgramIdentity,
            )> = Vec::new();
            for imp in checker.checked_implementations.iter() {
                for (member, init) in &imp.associated_initializers {
                    program_to_member.push((imp.declaration, *member, init.identity()));
                }
            }
            for (projection, fact, conflict) in checker.observed_associated_types.raw_entries() {
                let member = program_to_member
                    .iter()
                    .find(|(imp_id, _, prog)| {
                        *imp_id == fact.implementation && *prog == fact.program
                    })
                    .map(|(_, member, _)| *member)?;
                observed_associated_types.push(SerializedObservedAssoc {
                    projection: projection.clone(),
                    implementation: fact.implementation,
                    member,
                    arguments: fact.arguments.clone(),
                    result: fact.result.clone(),
                    source: fact.source,
                    conflict,
                });
            }
        }

        let mut parameter_domain_owners: Vec<(DeclarationId, OwnerId)> = checker
            .parameter_domain_owners
            .iter()
            .map(|(&id, &owner)| (id, owner))
            .collect();
        parameter_domain_owners.sort_unstable();

        let mut trait_memberships: Vec<(OwnerId, Vec<OwnerId>)> = checker
            .trait_memberships
            .iter()
            .map(|(&owner, list)| (owner, list.clone()))
            .collect();
        trait_memberships.sort_unstable_by_key(|(owner, _)| *owner);

        let mut completed_aliases: Vec<(OwnerId, Vec<Term>, Vec<Term>, CompletedType)> = checker
            .completed_aliases
            .iter()
            .map(|(app, completed)| {
                let (owner, args, caps) = app.raw_parts();
                (owner, args.to_vec(), caps.to_vec(), (**completed).clone())
            })
            .collect();
        completed_aliases.sort_by_key(|(owner, _, _, _)| *owner);

        let mut field_defaults: Vec<(hir::HirId, n::Expr)> = checker
            .field_defaults
            .iter()
            .map(|(&hir_id, expr)| (hir_id, expr.clone()))
            .collect();
        field_defaults.sort_by_key(|(id, _)| (id.owner, id.local_id));

        let mut global_runtime_origin_ids: Vec<(GlobalRuntimeOrigin, nir::RuntimeId)> = checker
            .global_runtime_origin_ids
            .iter()
            .map(|(origin, &id)| (origin.clone(), id))
            .collect();
        global_runtime_origin_ids.sort_by_key(|(_, id)| *id);

        let lexical_input_plans = checker
            .lexical_input_plans
            .iter()
            .map(|(&owner, plan)| (owner, plan.raw_parts()))
            .collect();

        let callable_type_inputs = checker
            .callable_type_inputs
            .iter()
            .map(|(&local_id, staged)| {
                (
                    local_id,
                    staged.as_ref().map(|s| (s.declaration, s.domain.clone())),
                )
            })
            .collect();

        let checked_runtime_functions = checker
            .checked_runtime_functions
            .iter()
            .map(|(&owner, func)| (owner, (**func).clone()))
            .collect();

        debug_assert!(
            checker
                .member_phases
                .keys()
                .all(|owner| owner.def_id.raw() < upstream_owner_end),
            "downstream owner leaked into upstream world member_phases"
        );
        debug_assert!(
            checker
                .packed_structs
                .keys()
                .all(|owner| owner.def_id.raw() < upstream_owner_end),
            "downstream owner leaked into upstream world packed_structs"
        );
        debug_assert!(
            checker
                .direct_passing_effects
                .keys()
                .all(|owner| owner.def_id.raw() < upstream_owner_end),
            "downstream owner leaked into upstream world direct_passing_effects"
        );
        debug_assert!(
            checker
                .quote_fn_template_flags
                .keys()
                .all(|owner| owner.def_id.raw() < upstream_owner_end),
            "downstream owner leaked into upstream world quote_fn_template_flags"
        );
        debug_assert!(
            checker
                .pattern_stable_cases
                .iter()
                .all(|owner| owner.def_id.raw() < upstream_owner_end),
            "downstream owner leaked into upstream world pattern_stable_cases"
        );
        debug_assert!(
            checker
                .intrinsic_enums
                .iter()
                .all(|owner| owner.def_id.raw() < upstream_owner_end),
            "downstream owner leaked into upstream world intrinsic_enums"
        );
        debug_assert!(
            checker
                .inherited_pure_methods
                .iter()
                .all(|owner| owner.def_id.raw() < upstream_owner_end),
            "downstream owner leaked into upstream world inherited_pure_methods"
        );

        let mut world = Self {
            upstream_owner_end,
            upstream_packages,
            upstream_function_owners,
            refinements: checker.refinements.clone(),
            type_parameters: (*checker.type_parameters).clone(),
            trait_parameter_types: (*checker.trait_parameter_types).clone(),
            parameter_domain_owners,
            self_types: (*checker.self_types).clone(),
            self_containers: (*checker.self_containers).clone(),
            trait_memberships,
            signatures: (*checker.signatures).clone(),
            interface_signatures: (*checker.interface_signatures).clone(),
            signature_domains: (*checker.signature_domains).clone(),
            normal_parameters: (*checker.normal_parameters).clone(),
            lexical_input_domains: (*checker.lexical_input_domains).clone(),
            lexical_input_plans,
            callable_type_inputs,
            requirements: (*checker.requirements).clone(),
            result_guarantees: (*checker.result_guarantees).clone(),
            capabilities: (*checker.capabilities).clone(),
            program_contract_indices,
            structs: (*checker.structs).clone(),
            enums: (*checker.enums).clone(),
            newtypes: (*checker.newtypes).clone(),
            alias_contracts: (*checker.alias_contracts).clone(),
            statics: (*checker.statics).clone(),
            aliases: checker.aliases.clone(),
            completed_aliases,
            checked_alias_definitions: checker.checked_alias_definitions.clone(),
            abstract_alias_types: checker.abstract_alias_types.clone(),
            alias_scopes: (*checker.alias_scopes).clone(),
            alias_type_views: (*checker.alias_type_views).clone(),
            constants: (*checker.constants).clone(),
            defaults: (*checker.defaults).clone(),
            field_defaults,
            checked_traits: checker.checked_traits.to_vec(),
            checked_implementations: checker.checked_implementations.to_vec(),
            named_implementations: (*checker.named_implementations).clone(),
            associated_initializers: (*checker.associated_initializers).clone(),
            implementation_relationships: (*checker.implementation_relationships).clone(),
            complementary_associated: checker.complementary_associated.clone(),
            associated_definition_equations: (*checker.associated_definition_equations).clone(),
            observed_associated_types,
            member_phases: (*checker.member_phases).clone(),
            inherited_pure_methods: checker.inherited_pure_methods.clone(),
            definition_attributes: checker.definition_attributes.clone(),
            member_attributes: (*checker.member_attributes).clone(),
            packed_structs: checker.packed_structs.clone(),
            packed_struct_sources: checker.packed_struct_sources.clone(),
            volatile_storage: checker.volatile_storage.clone(),
            layout_alignments: checker.layout_alignments.clone(),
            intrinsic_enums: checker.intrinsic_enums.clone(),
            direct_passing_effects: checker.direct_passing_effects.clone(),
            pattern_stable_cases: checker.pattern_stable_cases.clone(),
            quote_fn_template_flags: checker.quote_fn_template_flags.clone(),
            quote_fn_arms_by_template: checker.quote_fn_arms_by_template.clone(),
            pattern_fn_arm_targets: checker.pattern_fn_arm_targets.clone(),
            computed_scalar_packets: checker.computed_scalar_packets.clone(),
            code_packet_nominals: checker.code_packet_nominals.clone(),
            internal_return_empty_replacements: checker.internal_return_empty_replacements.clone(),
            reflection_spans: checker.reflection_spans.clone(),
            open_functions,
            default_behavior_functions: checker.default_behavior_functions.clone(),
            closed_const_regions: checker.closed_const_regions.clone(),
            code_generators: (*checker.code_generators).clone(),
            pattern_generators: (*checker.pattern_generators).clone(),
            data_consumers: (*checker.data_consumers).clone(),
            runtime_domains: checker.runtime_domains.clone(),
            global_runtime_origin_ids,
            global_runtime_deliveries: checker.global_runtime_deliveries.clone(),
            next_runtime_id: checker.next_runtime_id,
            next_temporary_binding: checker.next_temporary_binding,
            def_identity_base: before_phase_a_def_id,
            def_identity_delta,
            def_identity_escapes: false,
            expansion_sources: checker.expansion_sources.clone(),
            generated_functions_next: checker.generated_functions.next_identity(),
            generated_functions_bodies: checker.generated_functions.bodies_since(0).to_vec(),
            match_plans: checker.match_plans.clone_plans(),
            safety_contracts: checker.safety_contracts.clone(),
            contract_boundaries: checker.contract_boundaries.clone(),
            ordinary_behavior_functions: checker.ordinary_behavior_functions.clone(),
            checked_runtime_functions,
            spec_functions: checker.spec_functions.clone(),
            published_local_implementations: checker.published_local_implementations.clone(),
            published_local_method_templates: checker.published_local_method_templates.clone(),
            tracked_build_keys: checker.tracked_build_keys.clone(),
            derivation_defaults: BTreeMap::new(),
            validated_deriver_attrs: BTreeSet::new(),
            builtin_implementation_packages: checker
                .protocols
                .builtin_implementation_packages
                .clone(),
            target: checker.target,
            normal_form_metadata: checker.normal_form_metadata().to_vec(),
            normal_form_results: checker.normal_form_results(),
            declaration_paths: build_declaration_paths_range(
                checker.package,
                &checker.package_identities,
                OwnerRange::Prefix(upstream_owner_end),
            ),
            prebaked: PrebakedSlot::default(),
        };

        if def_identity_delta > 0 {
            let mut probe = nir::codec::Encoder::new();
            probe.set_watched_declaration_local_range(before_phase_a_def_id, after_def_id);
            let probe_res = world.encode(&mut probe);
            world.def_identity_escapes =
                probe_res.is_err() || probe.watched_declaration_local_hit();
        }
        Some(world)
    }

    pub(super) fn match_meta(&self) -> WorldMatchMeta {
        WorldMatchMeta {
            upstream_owner_end: self.upstream_owner_end,
            upstream_packages: self.upstream_packages.clone(),
            def_identity_base: self.def_identity_base,
            def_identity_delta: self.def_identity_delta,
            def_identity_escapes: self.def_identity_escapes,
            derivation_defaults: self.derivation_defaults.clone(),
            validated_deriver_attrs: self.validated_deriver_attrs.clone(),
        }
    }

    /// Pre-build `CheckedTraits`, `implementation_index`, and `inherent_index`
    /// standalone (without touching `hir::Package` or `Checker`) so a background
    /// prefetch thread can complete index construction in parallel with HIR lowering.
    pub(super) fn prebake_indices(&self) {
        let trait_map: BTreeMap<DeclarationId, n::Trait> = self
            .checked_traits
            .iter()
            .map(|tr| (tr.declaration, tr.clone()))
            .collect();
        let initial_steps = u64::MAX / 4;
        let mut steps = initial_steps;
        let Ok(checked_traits) = interfaces::CheckedTraits::new(trait_map, &mut steps) else {
            return;
        };
        let checked_traits_steps = initial_steps.saturating_sub(steps);

        let mut implementation_index = crate::implementation::Index::for_builtin_packages(
            self.target,
            self.builtin_implementation_packages.iter().copied(),
        );
        let mut inherent_index = crate::implementation::InherentIndex::for_builtin_packages(
            self.target,
            self.builtin_implementation_packages.iter().copied(),
        );

        for (&owner, domains) in &self.trait_parameter_types {
            if let Some(params) = self.type_parameters.get(&owner) {
                for (&param_id, domain) in params.iter().zip(domains.iter()) {
                    if implementation_index
                        .register_parameter_domain(param_id, domain.clone())
                        .is_err()
                        || inherent_index
                            .register_parameter_domain(param_id, domain.clone())
                            .is_err()
                    {
                        return;
                    }
                }
            }
        }
        let mut complementary_decl_by_primary: BTreeMap<DeclarationId, DeclarationId> =
            BTreeMap::new();
        for (&source_decl, &primary_decl) in &self.implementation_relationships {
            if source_decl != primary_decl {
                complementary_decl_by_primary.insert(primary_decl, source_decl);
            }
        }
        let normal_forms = nir::SharedVec::from_vec(self.normal_form_metadata.clone());
        let normal_form_results = self.normal_form_results.clone();
        implementation_index.set_normal_form_metadata(normal_forms.clone());
        implementation_index.set_normal_form_results(normal_form_results.clone());
        inherent_index.set_normal_form_metadata(normal_forms);
        inherent_index.set_normal_form_results(normal_form_results);

        let budget = crate::ptc::Budget::default();
        for imp in &self.checked_implementations {
            if let Some(named) = self.named_implementations.get(&imp.declaration) {
                let head = crate::implementation::ImplementationHead {
                    parameter_types: named.parameter_types.clone(),
                    declaration: named.declaration,
                    interface: named.interface,
                    subject: named.subject.clone(),
                    type_parameters: named.type_parameters.clone(),
                    interface_arguments: named.interface_arguments.clone(),
                    requirements: named.requirements.clone(),
                };
                let ok = if named.interface.is_some() {
                    implementation_index
                        .insert_named_phase(named.name.clone(), head, named.phase, budget)
                        .is_ok()
                } else {
                    implementation_index
                        .insert_named(named.name.clone(), head, budget)
                        .is_ok()
                };
                if !ok {
                    return;
                }
            } else if imp.interface.is_some() {
                let head = crate::implementation::ImplementationHead {
                    parameter_types: imp.parameter_types.clone(),
                    declaration: imp.declaration,
                    interface: imp.interface,
                    subject: imp.subject.clone(),
                    type_parameters: imp.type_parameters.clone(),
                    interface_arguments: imp.interface_arguments.clone(),
                    requirements: imp.requirements.clone(),
                };
                let comp = complementary_decl_by_primary.get(&imp.declaration).copied();
                if implementation_index
                    .insert_hydrated_entry(head, imp.phases, comp, budget)
                    .is_err()
                {
                    return;
                }
            } else if inherent_index
                .insert(
                    crate::implementation::InherentHead {
                        parameter_types: imp.parameter_types.clone(),
                        declaration: imp.declaration,
                        subject: imp.subject.clone(),
                        type_parameters: imp.type_parameters.clone(),
                        requirements: imp.requirements.clone(),
                        members: imp.methods.iter().map(|(name, _)| name.clone()).collect(),
                    },
                    budget,
                )
                .is_err()
            {
                return;
            }
        }
        let structs_snap = nir::SharedVec::from_vec(self.structs.values().cloned().collect());
        let enums_snap = nir::SharedVec::from_vec(self.enums.values().cloned().collect());
        let newtypes_snap = nir::SharedVec::from_vec(self.newtypes.values().cloned().collect());
        implementation_index.set_nominal_layouts(
            structs_snap.clone(),
            enums_snap.clone(),
            newtypes_snap.clone(),
        );
        inherent_index.set_nominal_layouts(structs_snap, enums_snap, newtypes_snap);
        for (&id, domain) in &self.runtime_domains {
            if implementation_index
                .register_runtime_domain(id, domain.clone())
                .is_err()
                || inherent_index
                    .register_runtime_domain(id, domain.clone())
                    .is_err()
            {
                return;
            }
        }
        self.prebaked.put(PrebakedWorldIndices {
            builtin_implementation_packages: self.builtin_implementation_packages.clone(),
            target: self.target,
            checked_traits: Arc::new(checked_traits),
            checked_traits_steps,
            implementation_index,
            inherent_index,
        });
    }

    /// Check whether this cached world matches the current upstream prefix and
    /// definition-identity frontier.
    pub(super) fn matches(
        &self,
        checker: &Checker<'_, '_>,
        upstream_owner_end: u32,
        verified_upstream_packages: &BTreeSet<u64>,
    ) -> bool {
        if self.upstream_owner_end != upstream_owner_end
            || self.upstream_packages != *verified_upstream_packages
        {
            return false;
        }
        if self.def_identity_delta != 0
            && self.def_identity_escapes
            && checker.definition_identities.next() != self.def_identity_base
        {
            return false;
        }
        true
    }

    /// Hydrate `checker` directly to the exact post-Phase-A state represented by
    /// this snapshot, reusing any prebaked indices without cloning them.
    pub(super) fn hydrate(&self, checker: &mut Checker<'_, '_>) -> Result<Vec<OwnerId>, Error> {
        let prebaked = self.prebaked.take();
        self.clone().hydrate_owned_inner(checker, prebaked)
    }

    /// Zero-copy owned hydration: moves every map, vector, and prebaked index
    /// directly from `self` into `checker` without deep cloning.
    pub(super) fn hydrate_owned(
        self,
        checker: &mut Checker<'_, '_>,
    ) -> Result<Vec<OwnerId>, Error> {
        let prebaked = self.prebaked.take();
        self.hydrate_owned_inner(checker, prebaked)
    }

    fn hydrate_owned_inner(
        self,
        checker: &mut Checker<'_, '_>,
        prebaked: Option<Box<PrebakedWorldIndices>>,
    ) -> Result<Vec<OwnerId>, Error> {
        let use_prebaked = prebaked.filter(|p| {
            p.builtin_implementation_packages == checker.protocols.builtin_implementation_packages
                && p.target == checker.target
        });
        if !self.declaration_paths.is_empty() {
            let mut merged_paths = self.declaration_paths;
            extend_declaration_paths_range(
                checker.package,
                &checker.package_identities,
                OwnerRange::Suffix(self.upstream_owner_end),
                &mut merged_paths,
            );
            let _ = checker.declaration_paths.set(Arc::new(merged_paths));
        }
        checker.refinements = self.refinements;
        checker.type_parameters = TypeParametersMap::from_map(self.type_parameters);
        *checker.trait_parameter_types = self.trait_parameter_types;
        *checker.parameter_domain_owners = self.parameter_domain_owners.into_iter().collect();
        *checker.self_types = self.self_types;
        *checker.self_containers = self.self_containers;
        *checker.trait_memberships = self.trait_memberships.into_iter().collect();
        *checker.signatures = self.signatures;
        *checker.interface_signatures = self.interface_signatures;
        *checker.signature_domains = self.signature_domains;
        *checker.normal_parameters = self.normal_parameters;
        *checker.lexical_input_domains = self.lexical_input_domains;
        *checker.lexical_input_plans = self
            .lexical_input_plans
            .into_iter()
            .map(|(owner, parts)| {
                (
                    owner,
                    lexical_inputs::LexicalInputPlan::from_raw_parts(parts),
                )
            })
            .collect();
        checker.callable_type_inputs = self
            .callable_type_inputs
            .into_iter()
            .map(|(local_id, staged)| {
                (
                    local_id,
                    staged.map(|(declaration, domain)| function_types::StagedParameter {
                        declaration,
                        domain,
                    }),
                )
            })
            .collect();

        for &owner in self.requirements.keys() {
            checker.program_requirements.insert(owner, Vec::new());
            checker.program_postconditions.insert(owner, Vec::new());
            checker.program_decreases.insert(owner, Vec::new());
        }
        *checker.requirements = self.requirements;
        *checker.result_guarantees = self.result_guarantees;
        *checker.capabilities = self.capabilities;
        for (owner, req_idx, post_idx, dec_idx, outcome_idx) in self.program_contract_indices {
            let item = checker
                .package
                .item(owner)
                .ok_or_else(|| error(Span::default(), "hydrated contract owner missing in HIR"))?;
            let clauses = item_clause_constraints(item);
            let resolve_list = |indices: &[usize]| -> Result<Vec<_>, Error> {
                indices
                    .iter()
                    .map(|&idx| {
                        clauses.get(idx).and_then(clause_inner_expr).ok_or_else(|| {
                            error(item.span, "hydrated contract clause index out of bounds")
                        })
                    })
                    .collect()
            };
            checker
                .program_requirements
                .insert(owner, resolve_list(&req_idx)?);
            checker
                .program_postconditions
                .insert(owner, resolve_list(&post_idx)?);
            checker
                .program_decreases
                .insert(owner, resolve_list(&dec_idx)?);
            if let Some(idx) = outcome_idx {
                let clause = clauses.get(idx).ok_or_else(|| {
                    error(item.span, "hydrated outcomes clause index out of bounds")
                })?;
                let hir::clause::ClauseConstraintKind::Outcome(outcome) = &clause.kind else {
                    return Err(error(
                        item.span,
                        "hydrated outcomes clause index did not point to an outcomes clause",
                    ));
                };
                checker
                    .program_outcomes
                    .insert(owner, (*outcome, clause.span));
            }
        }

        // Reconstruct `enum_sources` directly from HIR for hydrated upstream enums.
        for &enum_id in self.enums.keys() {
            if let Some(owner) = checker.source_declarations.owner(enum_id)
                && let Some(item) = checker.package.item(owner)
                && let ItemKind::Enum(def) = &item.kind
            {
                let (leaves, _) = nominal::enum_leaves(def.variants)?;
                checker.enum_sources.insert(
                    enum_id,
                    leaves.into_iter().map(|(variant, _)| variant).collect(),
                );
            }
        }
        *checker.structs = self.structs;
        *checker.enums = self.enums;
        *checker.newtypes = self.newtypes;
        *checker.alias_contracts = self.alias_contracts;
        *checker.statics = self.statics;
        checker.aliases = self.aliases;
        checker.completed_aliases = self
            .completed_aliases
            .into_iter()
            .map(|(owner, args, caps, completed)| {
                (
                    aliases::Application::from_raw_parts(owner, args, caps),
                    Arc::new(completed),
                )
            })
            .collect();
        checker.checked_alias_definitions = self.checked_alias_definitions;
        checker.abstract_alias_types = self.abstract_alias_types;
        *checker.alias_scopes = self.alias_scopes;
        *checker.alias_type_views = self.alias_type_views;
        *checker.constants = self.constants;
        *checker.defaults = self.defaults;
        for (hir_id, expr) in self.field_defaults {
            checker.field_defaults.insert(hir_id, expr);
        }

        // Hydrate attributes, layout, storage, reflection, and flags.
        *checker.member_phases = self.member_phases;
        checker.inherited_pure_methods = self.inherited_pure_methods;
        checker.definition_attributes = self.definition_attributes;
        *checker.member_attributes = self.member_attributes;
        checker.packed_structs = self.packed_structs;
        checker.packed_struct_sources = self.packed_struct_sources;
        checker.bit_packed_validation_ready = true;
        checker.volatile_storage = self.volatile_storage;
        checker.layout_alignments = self.layout_alignments;
        checker.intrinsic_enums = self.intrinsic_enums;
        checker.direct_passing_effects = self.direct_passing_effects;
        checker.pattern_stable_cases = self.pattern_stable_cases;
        checker.quote_fn_template_flags = self.quote_fn_template_flags;
        checker.quote_fn_arms_by_template = self.quote_fn_arms_by_template;
        checker.pattern_fn_arm_targets = self.pattern_fn_arm_targets;
        checker.computed_scalar_packets = self.computed_scalar_packets;
        checker.code_packet_nominals = self.code_packet_nominals;
        checker.internal_return_empty_replacements = self.internal_return_empty_replacements;
        checker.reflection_spans = self.reflection_spans;

        // Hydrate interfaces, implementations, and indices.
        *checker.implementation_positions = self
            .checked_implementations
            .iter()
            .enumerate()
            .map(|(idx, imp)| (imp.declaration, idx))
            .collect();
        *checker.checked_implementations = self.checked_implementations;
        *checker.named_implementations = self.named_implementations;
        *checker.associated_initializers = self.associated_initializers;
        *checker.implementation_relationships = self.implementation_relationships;
        checker.complementary_associated = self.complementary_associated;
        *checker.associated_definition_equations = self.associated_definition_equations;

        // Reconnect `ObservedAssociatedTypes` `ProgramIdentity` weak pointers.
        if !self.observed_associated_types.is_empty() {
            let mut init_lookup: BTreeMap<
                (DeclarationId, DeclarationId),
                nir::associated_initializers::ProgramIdentity,
            > = BTreeMap::new();
            for imp in checker.checked_implementations.iter() {
                for (member, init) in &imp.associated_initializers {
                    init_lookup.insert((imp.declaration, *member), init.identity());
                }
            }
            let mut observed = n::ObservedAssociatedTypes::default();
            for entry in self.observed_associated_types {
                let program = init_lookup
                    .get(&(entry.implementation, entry.member))
                    .cloned()
                    .ok_or_else(|| {
                        error(
                            Span::default(),
                            "hydrated observed associated type missing initializer",
                        )
                    })?;
                observed.insert_decoded(
                    entry.projection,
                    nir::program::ObservedAssociatedType {
                        implementation: entry.implementation,
                        arguments: entry.arguments,
                        program,
                        result: entry.result,
                        source: entry.source,
                    },
                    entry.conflict,
                );
            }
            checker.observed_associated_types = observed;
        }

        if let Some(prebaked) = use_prebaked {
            checker.required_steps = checker
                .required_steps
                .checked_sub(prebaked.checked_traits_steps)
                .ok_or_else(|| {
                    error(
                        Span::default(),
                        "source interface directory budget exhausted",
                    )
                })?;
            checker.checked_traits = prebaked.checked_traits;
            checker.implementation_index = prebaked.implementation_index;
            checker.inherent_index = prebaked.inherent_index;
        } else {
            let trait_map: BTreeMap<DeclarationId, n::Trait> = self
                .checked_traits
                .into_iter()
                .map(|tr| (tr.declaration, tr))
                .collect();
            checker.checked_traits = Arc::new(interfaces::CheckedTraits::new(
                trait_map,
                &mut checker.required_steps,
            )?);
            for (&owner, domains) in &checker.trait_parameter_types {
                if let Some(params) = checker.type_parameters.get(&owner) {
                    for (&param_id, domain) in params.iter().zip(domains.iter()) {
                        checker
                            .implementation_index
                            .register_parameter_domain(param_id, domain.clone())
                            .map_err(|msg| error(Span::default(), msg))?;
                        checker
                            .inherent_index
                            .register_parameter_domain(param_id, domain.clone())
                            .map_err(|msg| error(Span::default(), msg))?;
                    }
                }
            }
            let mut complementary_decl_by_primary: BTreeMap<DeclarationId, DeclarationId> =
                BTreeMap::new();
            for (&source_decl, &primary_decl) in &checker.implementation_relationships {
                if source_decl != primary_decl {
                    complementary_decl_by_primary.insert(primary_decl, source_decl);
                }
            }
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

            let budget = crate::ptc::Budget::default();
            for imp in checker.checked_implementations.iter() {
                if let Some(named) = checker.named_implementations.get(&imp.declaration) {
                    let head = crate::implementation::ImplementationHead {
                        parameter_types: named.parameter_types.clone(),
                        declaration: named.declaration,
                        interface: named.interface,
                        subject: named.subject.clone(),
                        type_parameters: named.type_parameters.clone(),
                        interface_arguments: named.interface_arguments.clone(),
                        requirements: named.requirements.clone(),
                    };
                    if named.interface.is_some() {
                        checker
                            .implementation_index
                            .insert_named_phase(named.name.clone(), head, named.phase, budget)
                            .map_err(|e| error(Span::default(), checker.fmt_impl_error(&e)))?;
                    } else {
                        checker
                            .implementation_index
                            .insert_named(named.name.clone(), head, budget)
                            .map_err(|e| error(Span::default(), checker.fmt_impl_error(&e)))?;
                    }
                } else if imp.interface.is_some() {
                    let head = crate::implementation::ImplementationHead {
                        parameter_types: imp.parameter_types.clone(),
                        declaration: imp.declaration,
                        interface: imp.interface,
                        subject: imp.subject.clone(),
                        type_parameters: imp.type_parameters.clone(),
                        interface_arguments: imp.interface_arguments.clone(),
                        requirements: imp.requirements.clone(),
                    };
                    let comp = complementary_decl_by_primary.get(&imp.declaration).copied();
                    checker
                        .implementation_index
                        .insert_hydrated_entry(head, imp.phases, comp, budget)
                        .map_err(|e| error(Span::default(), checker.fmt_impl_error(&e)))?;
                } else {
                    checker
                        .inherent_index
                        .insert(
                            crate::implementation::InherentHead {
                                parameter_types: imp.parameter_types.clone(),
                                declaration: imp.declaration,
                                subject: imp.subject.clone(),
                                type_parameters: imp.type_parameters.clone(),
                                requirements: imp.requirements.clone(),
                                members: imp.methods.iter().map(|(name, _)| name.clone()).collect(),
                            },
                            budget,
                        )
                        .map_err(|e| error(Span::default(), checker.fmt_impl_error(&e)))?;
                }
            }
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
            for (&id, domain) in &self.runtime_domains {
                checker
                    .implementation_index
                    .register_runtime_domain(id, domain.clone())
                    .map_err(|msg| error(Span::default(), msg))?;
                checker
                    .inherent_index
                    .register_runtime_domain(id, domain.clone())
                    .map_err(|msg| error(Span::default(), msg))?;
            }
        }

        // Admit normal-form heads and nominal structures into `declared_theory`
        // BEFORE running any Phase B / body checks.
        let normal_owners: Vec<OwnerId> = checker.normal_parameters.keys().copied().collect();
        for owner in normal_owners {
            checker.publish_normal_head(owner);
        }
        for (&id, def) in checker.structs.iter() {
            checker
                .declared_theory
                .admit_nominal_kind(id, nir::NominalKind::Struct);
            if let Ok(binders) = def.parameter_binders() {
                checker
                    .declared_theory
                    .admit_struct_fields(id, binders, def.fields.clone());
            }
            let admit_checked = match checker.source_declarations.owner(id) {
                Some(owner) => {
                    !checker.self_containers.contains_key(&owner)
                        && !checker.package.lexical_parents.contains_key(&owner)
                        && checker.requirements.contains_key(&owner)
                        && checker
                            .program_requirements
                            .get(&owner)
                            .is_none_or(Vec::is_empty)
                }
                None => true,
            };
            if admit_checked {
                checker
                    .declared_theory
                    .admit_checked_nominal(nir::normal_forms::NominalValueDeclaration::Struct(def));
            }
        }
        for (&id, def) in checker.enums.iter() {
            checker
                .declared_theory
                .admit_nominal_kind(id, nir::NominalKind::Enum);
            if let Ok(binders) = def.parameter_binders() {
                let variant_names: Vec<String> =
                    def.variants.iter().map(|v| v.name.clone()).collect();
                checker
                    .declared_theory
                    .admit_enum_variants(id, binders, variant_names);
            }
            let admit_checked = match checker.source_declarations.owner(id) {
                Some(owner) => {
                    !checker.self_containers.contains_key(&owner)
                        && !checker.package.lexical_parents.contains_key(&owner)
                        && checker.requirements.contains_key(&owner)
                        && checker
                            .program_requirements
                            .get(&owner)
                            .is_none_or(Vec::is_empty)
                }
                None => true,
            };
            if admit_checked {
                checker
                    .declared_theory
                    .admit_checked_nominal(nir::normal_forms::NominalValueDeclaration::Enum(def));
            }
        }
        for (&id, def) in checker.newtypes.iter() {
            checker
                .declared_theory
                .admit_nominal_kind(id, nir::NominalKind::Newtype);
            let admit_checked = match checker.source_declarations.owner(id) {
                Some(owner) => {
                    !checker.self_containers.contains_key(&owner)
                        && !checker.package.lexical_parents.contains_key(&owner)
                        && checker.requirements.contains_key(&owner)
                        && checker
                            .program_requirements
                            .get(&owner)
                            .is_none_or(Vec::is_empty)
                }
                None => true,
            };
            if admit_checked {
                checker.declared_theory.admit_checked_nominal(
                    nir::normal_forms::NominalValueDeclaration::Newtype(def),
                );
            }
        }
        *checker.member_sources = required::MemberSources::capture(checker)?;
        checker.interfaces_ready = true;
        checker.bit_packed_validation_ready = true;

        // Hydrate open functions, runtime domains, side tables, and cursors.
        for (owner, def) in self.open_functions {
            let params = def
                .parameters
                .into_iter()
                .map(|(sort, ann)| (sort, deserialize_annotation(ann)))
                .collect();
            let result = deserialize_annotation(def.result);
            checker.open_functions.insert(
                owner,
                open_functions::Definition::from_raw_parts(
                    params,
                    result,
                    def.default_types,
                    def.default_dependencies,
                    def.regions,
                    def.checked,
                    def.requires_open_instance,
                ),
            );
        }
        checker.default_behavior_functions = self.default_behavior_functions;
        checker.closed_const_regions = self.closed_const_regions;
        checker.runtime_domains = self.runtime_domains;
        checker.global_runtime_origin_ids = self.global_runtime_origin_ids.into_iter().collect();
        checker.global_runtime_deliveries = self.global_runtime_deliveries;
        checker.next_runtime_id = self.next_runtime_id;
        checker.next_temporary_binding = self.next_temporary_binding;
        if self.def_identity_delta != 0 {
            checker
                .definition_identities
                .advance(self.def_identity_delta)
                .expect("definition identity cursor overflow");
        }
        checker.expansion_sources = self.expansion_sources;
        checker.generated_functions.restore_hydrated(
            self.generated_functions_next,
            self.generated_functions_bodies,
        );
        checker.match_plans = checking_attempts::UndoMatchPlans::from_plans(self.match_plans);
        checker.safety_contracts = self.safety_contracts;
        checker.contract_boundaries = self.contract_boundaries;
        checker.ordinary_behavior_functions = self.ordinary_behavior_functions;
        *checker.checked_runtime_functions = self
            .checked_runtime_functions
            .into_iter()
            .map(|(owner, func)| (owner, Arc::new(func)))
            .collect();
        checker.spec_functions = self.spec_functions;
        checker.published_local_implementations = self.published_local_implementations;
        checker.published_local_method_templates = self.published_local_method_templates;
        checker.tracked_build_keys = self.tracked_build_keys;
        *checker.code_generators = self.code_generators;
        *checker.pattern_generators = self.pattern_generators;
        *checker.data_consumers = self.data_consumers;
        checker.context = checker.nominal_context();
        checker.signature_owner = None;
        Ok(self.upstream_function_owners)
    }

    pub(super) fn encode(&self, enc: &mut nir::codec::Encoder) -> nir::codec::CodecResult {
        self.encode_inner(enc, None)
    }

    pub(super) fn encode_with_shared_refinements(
        &self,
        enc: &mut nir::codec::Encoder,
        shared_refinements: &nir::refinements::Refinements,
    ) -> nir::codec::CodecResult {
        self.encode_inner(enc, Some(shared_refinements))
    }

    fn encode_inner(
        &self,
        enc: &mut nir::codec::Encoder,
        shared_refinements: Option<&nir::refinements::Refinements>,
    ) -> nir::codec::CodecResult {
        enc.write_var_u32(self.upstream_owner_end);
        enc.write_usize(self.upstream_packages.len());
        for &pkg in &self.upstream_packages {
            enc.write_u64(pkg);
        }
        enc.write_slice(&self.upstream_function_owners, |enc, o| {
            enc.write_var_u32(o.def_id.raw());
            Ok(())
        })?;
        if let Some(shared) = shared_refinements {
            enc.set_refinements(Some(shared.clone()));
            enc.write_usize(self.refinements.len());
        } else {
            enc.write_refinements(&self.refinements)?;
        }

        write_owner_map(enc, &self.type_parameters, |enc, ids| {
            enc.write_slice(ids, |enc, id| {
                enc.write_declaration_id(*id);
                Ok(())
            })
        })?;
        write_owner_map(enc, &self.trait_parameter_types, |enc, terms| {
            enc.write_slice(terms, |enc, t| enc.write_term(t))
        })?;
        enc.write_slice(&self.parameter_domain_owners, |enc, (id, owner)| {
            enc.write_declaration_id(*id);
            enc.write_var_u32(owner.def_id.raw());
            Ok(())
        })?;
        write_owner_map(enc, &self.self_types, |enc, t| enc.write_term(t))?;
        write_owner_map(enc, &self.self_containers, |enc, o| {
            enc.write_var_u32(o.def_id.raw());
            Ok(())
        })?;
        enc.write_slice(&self.trait_memberships, |enc, (owner, members)| {
            enc.write_var_u32(owner.def_id.raw());
            enc.write_slice(members, |enc, m| {
                enc.write_var_u32(m.def_id.raw());
                Ok(())
            })
        })?;
        write_owner_map(enc, &self.signatures, |enc, t| enc.write_term(t))?;
        write_owner_map(enc, &self.interface_signatures, |enc, t| enc.write_term(t))?;
        write_owner_map(enc, &self.signature_domains, |enc, domains| {
            enc.write_slice(domains, |enc, (sort, ty)| {
                enc.write_sort(*sort);
                enc.write_option(ty.as_ref(), |enc, t| enc.write_term(t))
            })
        })?;
        write_owner_map(enc, &self.normal_parameters, |enc, params| {
            enc.write_slice(params, |enc, (decl, local_id, ty)| {
                enc.write_declaration_id(*decl);
                enc.write_local_id(*local_id);
                enc.write_term(ty)
            })
        })?;
        enc.write_usize(self.lexical_input_domains.len());
        for (&id, ty) in &self.lexical_input_domains {
            enc.write_declaration_id(id);
            enc.write_term(ty)?;
        }
        write_owner_map(enc, &self.lexical_input_plans, |enc, plan| {
            enc.write_slice(plan, |enc, (decl, sort, staged)| {
                enc.write_declaration_id(*decl);
                enc.write_sort(*sort);
                enc.write_option(staged.as_ref(), |enc, hid| {
                    write_hir_id(enc, *hid);
                    Ok(())
                })
            })
        })?;
        enc.write_usize(self.callable_type_inputs.len());
        for (&local_id, staged) in &self.callable_type_inputs {
            enc.write_local_id(local_id);
            enc.write_option(staged.as_ref(), |enc, (decl, domain)| {
                enc.write_declaration_id(*decl);
                enc.write_term(domain)
            })?;
        }

        write_owner_map(enc, &self.requirements, |enc, preds| {
            enc.write_slice(preds, |enc, p| enc.write_type_predicate(p))
        })?;
        write_owner_map(enc, &self.result_guarantees, |enc, (decl, preds)| {
            enc.write_declaration_id(*decl);
            enc.write_slice(preds, |enc, p| enc.write_type_predicate(p))
        })?;
        write_owner_map(enc, &self.capabilities, |enc, caps| {
            enc.write_slice(caps, |enc, c| enc.write_trait_requirement(c))
        })?;
        enc.write_slice(
            &self.program_contract_indices,
            |enc, (owner, r, p, d, o)| {
                enc.write_var_u32(owner.def_id.raw());
                enc.write_slice(r, |enc, &i| {
                    enc.write_usize(i);
                    Ok(())
                })?;
                enc.write_slice(p, |enc, &i| {
                    enc.write_usize(i);
                    Ok(())
                })?;
                enc.write_slice(d, |enc, &i| {
                    enc.write_usize(i);
                    Ok(())
                })?;
                enc.write_option(o.as_ref(), |enc, &i| {
                    enc.write_usize(i);
                    Ok(())
                })
            },
        )?;

        enc.write_usize(self.structs.len());
        for (&id, def) in &self.structs {
            enc.write_declaration_id(id);
            enc.write_struct(def)?;
        }
        enc.write_usize(self.enums.len());
        for (&id, def) in &self.enums {
            enc.write_declaration_id(id);
            enc.write_enum(def)?;
        }
        enc.write_usize(self.newtypes.len());
        for (&id, def) in &self.newtypes {
            enc.write_declaration_id(id);
            enc.write_newtype(def)?;
        }
        enc.write_usize(self.alias_contracts.len());
        for (&id, contract) in &self.alias_contracts {
            enc.write_declaration_id(id);
            enc.write_alias_contract(contract)?;
        }
        write_owner_map(enc, &self.statics, |enc, def| enc.write_static(def))?;
        write_owner_set(enc, &self.aliases);

        // Skip individual alias memo entries that hold session-local handles.
        let mut alias_buf = Vec::new();
        let mut alias_count = 0usize;
        let mut scratch = nir::codec::Encoder::new();
        for (owner, args, caps, completed) in &self.completed_aliases {
            scratch.clear();
            scratch.set_refinements(Some(self.refinements.clone()));
            let res = (|| -> nir::codec::CodecResult {
                scratch.write_var_u32(owner.def_id.raw());
                scratch.write_slice(args, |enc, t| enc.write_term(t))?;
                scratch.write_slice(caps, |enc, t| enc.write_term(t))?;
                match completed {
                    CompletedType::Identity(ty) => {
                        scratch.write_u8(0);
                        scratch.write_term(ty)
                    }
                    CompletedType::Description(desc) => {
                        scratch.write_u8(1);
                        scratch.write_description_literal(desc)
                    }
                }
            })();
            match res {
                Ok(()) => {
                    alias_buf.extend_from_slice(scratch.as_slice());
                    alias_count += 1;
                }
                Err(nir::codec::CodecError::Unserializable(_)) => continue,
                Err(err) => return Err(err),
            }
        }
        enc.write_usize(alias_count);
        enc.write_raw_bytes(&alias_buf);

        write_owner_set(enc, &self.checked_alias_definitions);
        enc.write_usize(self.abstract_alias_types.len());
        for &id in &self.abstract_alias_types {
            enc.write_declaration_id(id);
        }
        write_owner_map(enc, &self.alias_scopes, |enc, opt| {
            enc.write_option(opt.as_ref(), |enc, o| {
                enc.write_var_u32(o.def_id.raw());
                Ok(())
            })
        })?;
        write_owner_map(enc, &self.alias_type_views, |enc, terms| {
            enc.write_slice(terms, |enc, t| enc.write_term(t))
        })?;
        write_owner_map(enc, &self.constants, |enc, e| enc.write_expr(e))?;
        write_owner_map(enc, &self.defaults, |enc, slots| {
            enc.write_slice(slots, |enc, opt| {
                enc.write_option(opt.as_ref(), |enc, e| enc.write_expr(e))
            })
        })?;
        enc.write_slice(&self.field_defaults, |enc, (hid, expr)| {
            write_hir_id(enc, *hid);
            enc.write_expr(expr)
        })?;

        enc.write_slice(&self.checked_traits, |enc, tr| enc.write_trait(tr))?;
        enc.write_slice(&self.checked_implementations, |enc, imp| {
            enc.write_implementation(imp)
        })?;
        enc.write_usize(self.named_implementations.len());
        for (&id, info) in &self.named_implementations {
            enc.write_declaration_id(id);
            enc.write_str(&info.name);
            enc.write_var_u32(info.owner.def_id.raw());
            enc.write_declaration_id(info.declaration);
            enc.write_option(info.interface.as_ref(), |enc, i| {
                enc.write_declaration_id(*i);
                Ok(())
            })?;
            enc.write_slice(&info.interface_arguments, |enc, t| enc.write_term(t))?;
            enc.write_term(&info.subject)?;
            enc.write_slice(&info.type_parameters, |enc, p| {
                enc.write_declaration_id(*p);
                Ok(())
            })?;
            enc.write_slice(&info.parameter_types, |enc, t| enc.write_term(t))?;
            enc.write_slice(&info.requirements, |enc, p| enc.write_type_predicate(p))?;
            enc.write_slice(&info.capabilities, |enc, c| enc.write_trait_requirement(c))?;
            enc.write_u8(match info.phase {
                hir::ImplementationPhase::Runtime => 0,
                hir::ImplementationPhase::Comptime => 1,
            });
            enc.write_slice(&info.methods, |enc, (name, body)| {
                enc.write_str(name);
                enc.write_declaration_id(*body);
                Ok(())
            })?;
        }
        enc.write_usize(self.associated_initializers.len());
        for (&(imp_id, member_id), recipe) in &self.associated_initializers {
            enc.write_declaration_id(imp_id);
            enc.write_declaration_id(member_id);
            write_associated_recipe(enc, recipe)?;
        }
        enc.write_usize(self.implementation_relationships.len());
        for (&src, &dst) in &self.implementation_relationships {
            enc.write_declaration_id(src);
            enc.write_declaration_id(dst);
        }
        enc.write_slice(
            &self.complementary_associated,
            |enc, ((imp_id, member_id), recipe)| {
                enc.write_declaration_id(*imp_id);
                enc.write_declaration_id(*member_id);
                write_associated_recipe(enc, recipe)
            },
        )?;
        enc.write_usize(self.associated_definition_equations.len());
        for (&id, eqs) in &self.associated_definition_equations {
            enc.write_declaration_id(id);
            enc.write_slice(eqs, |enc, (lhs, rhs)| {
                enc.write_term(lhs)?;
                enc.write_term(rhs)
            })?;
        }
        enc.write_slice(&self.observed_associated_types, |enc, entry| {
            enc.write_term(&entry.projection)?;
            enc.write_declaration_id(entry.implementation);
            enc.write_declaration_id(entry.member);
            enc.write_slice(&entry.arguments, |enc, t| enc.write_term(t))?;
            enc.write_term(&entry.result)?;
            enc.write_source_range(entry.source);
            enc.write_option(entry.conflict.as_ref(), |enc, r| {
                enc.write_source_range(*r);
                Ok(())
            })
        })?;
        write_owner_map(enc, &self.member_phases, |enc, phase| {
            enc.write_trait_phase(*phase);
            Ok(())
        })?;
        write_owner_set(enc, &self.inherited_pure_methods);

        enc.write_definition_attributes(&self.definition_attributes)?;
        enc.write_member_attributes(&self.member_attributes)?;
        write_owner_map(enc, &self.packed_structs, |enc, mode| {
            enc.write_packed_mode(*mode);
            Ok(())
        })?;
        write_owner_map(enc, &self.packed_struct_sources, |enc, range| {
            enc.write_source_range(*range);
            Ok(())
        })?;
        enc.write_volatile_storage(&self.volatile_storage);
        enc.write_layout_alignments(&self.layout_alignments);
        write_owner_set(enc, &self.intrinsic_enums);
        write_owner_map(enc, &self.direct_passing_effects, |enc, &b| {
            enc.write_bool(b);
            Ok(())
        })?;
        write_owner_set(enc, &self.pattern_stable_cases);
        write_owner_map(enc, &self.quote_fn_template_flags, |enc, flags| {
            enc.write_var_u32(flags.owner.def_id.raw());
            let bits = u8::from(flags.for_match_arms)
                | (u8::from(flags.allow_non_exhaustive_instance) << 1);
            enc.write_u8(bits);
            enc.write_source_range(flags.source);
            Ok(())
        })?;
        write_owner_map(enc, &self.quote_fn_arms_by_template, |enc, arms| {
            enc.write_slice(arms, |enc, o| {
                enc.write_var_u32(o.def_id.raw());
                Ok(())
            })
        })?;
        write_owner_map(enc, &self.pattern_fn_arm_targets, |enc, target| {
            enc.write_var_u32(target.def_id.raw());
            Ok(())
        })?;
        enc.write_usize(self.computed_scalar_packets.len());
        for &id in &self.computed_scalar_packets {
            enc.write_declaration_id(id);
        }
        enc.write_usize(self.code_packet_nominals.len());
        for &id in &self.code_packet_nominals {
            enc.write_declaration_id(id);
        }
        enc.write_usize(self.internal_return_empty_replacements.len());
        for (&(a, b), &id) in &self.internal_return_empty_replacements {
            enc.write_var_u32(a);
            enc.write_var_u32(b);
            enc.write_declaration_id(id);
        }
        enc.write_reflection_spans(&self.reflection_spans);

        write_owner_map(enc, &self.open_functions, |enc, def| {
            enc.write_slice(&def.parameters, |enc, (sort, ann)| {
                enc.write_sort(*sort);
                write_open_annotation(enc, ann)
            })?;
            write_open_annotation(enc, &def.result)?;
            enc.write_usize(def.default_types.len());
            for (&slot, ty) in &def.default_types {
                enc.write_usize(slot);
                enc.write_term(ty)?;
            }
            enc.write_usize(def.default_dependencies.len());
            for (&slot, deps) in &def.default_dependencies {
                enc.write_usize(slot);
                enc.write_usize(deps.len());
                for &d in deps {
                    enc.write_usize(d);
                }
            }
            write_checked_regions(enc, &def.regions);
            let flags = u8::from(def.checked) | (u8::from(def.requires_open_instance) << 1);
            enc.write_u8(flags);
            Ok(())
        })?;
        write_owner_set(enc, &self.default_behavior_functions);
        write_owner_map(enc, &self.closed_const_regions, |enc, regions| {
            write_checked_regions(enc, regions);
            Ok(())
        })?;
        write_owner_map(enc, &self.code_generators, |enc, g| {
            g.encode_with(enc, |enc, out| enc.write_expression_code_interface(out))
        })?;
        write_owner_map(enc, &self.pattern_generators, |enc, g| g.encode(enc))?;
        write_owner_map(enc, &self.data_consumers, |enc, g| {
            g.encode_with(enc, |enc, out| enc.write_term(out))
        })?;

        enc.write_usize(self.runtime_domains.len());
        for (&id, ty) in &self.runtime_domains {
            enc.write_runtime_id(id);
            enc.write_term(ty)?;
        }
        enc.write_slice(&self.global_runtime_origin_ids, |enc, (origin, id)| {
            match origin {
                GlobalRuntimeOrigin::DefaultParam {
                    owner,
                    param,
                    prefix_args,
                } => {
                    enc.write_u8(0);
                    enc.write_var_u32(owner.def_id.raw());
                    enc.write_declaration_id(*param);
                    enc.write_slice(prefix_args, |enc, t| enc.write_term(t))?;
                }
                GlobalRuntimeOrigin::ConstAddress { declaration, ty } => {
                    enc.write_u8(1);
                    enc.write_declaration_id(*declaration);
                    enc.write_term(ty)?;
                }
            }
            enc.write_runtime_id(*id);
            Ok(())
        })?;
        enc.write_usize(self.global_runtime_deliveries.len());
        for (&id, expr) in &self.global_runtime_deliveries {
            enc.write_runtime_id(id);
            enc.write_expr(expr)?;
        }
        enc.write_var_u32(self.next_runtime_id);
        enc.write_var_u32(self.next_temporary_binding);
        enc.write_var_u32(self.def_identity_base);
        enc.write_var_u32(self.def_identity_delta);
        enc.write_bool(self.def_identity_escapes);
        enc.write_slice(&self.expansion_sources, |enc, s| {
            enc.write_expansion_source(s);
            Ok(())
        })?;
        enc.write_var_u32(self.generated_functions_next);
        enc.write_slice(&self.generated_functions_bodies, |enc, f| {
            enc.write_function(f)
        })?;
        enc.write_match_plans(&self.match_plans)?;
        enc.write_safety_contracts(&self.safety_contracts)?;
        enc.write_usize(self.contract_boundaries.len());
        for (&id, &boundary) in &self.contract_boundaries {
            enc.write_declaration_id(id);
            enc.write_contract_boundary(boundary);
        }
        enc.write_slice(&self.ordinary_behavior_functions, |enc, f| {
            enc.write_function(f)
        })?;
        write_owner_map(enc, &self.checked_runtime_functions, |enc, f| {
            enc.write_function(f)
        })?;
        write_owner_map(enc, &self.spec_functions, |enc, f| enc.write_function(f))?;
        enc.write_slice(&self.published_local_implementations, |enc, imp| {
            enc.write_implementation(imp)
        })?;
        enc.write_usize(self.published_local_method_templates.len());
        for (&id, &owner) in &self.published_local_method_templates {
            enc.write_declaration_id(id);
            enc.write_var_u32(owner.def_id.raw());
        }
        enc.write_usize(self.tracked_build_keys.len());
        for key in &self.tracked_build_keys {
            enc.write_str(key);
        }
        enc.write_usize(self.derivation_defaults.len());
        for (&(request_owner, target_index), &strategy_owner) in &self.derivation_defaults {
            enc.write_var_u32(request_owner.def_id.raw());
            enc.write_var_u32(target_index);
            enc.write_var_u32(strategy_owner.def_id.raw());
        }
        write_owner_set(enc, &self.validated_deriver_attrs);
        enc.write_usize(self.builtin_implementation_packages.len());
        for &pkg in &self.builtin_implementation_packages {
            enc.write_u64(pkg);
        }
        enc.write_option(self.target.as_ref(), |enc, t| {
            enc.write_var_u32(t.pointer_bits());
            Ok(())
        })?;
        enc.write_slice(&self.normal_form_metadata, write_nf_head)?;
        enc.write_usize(self.normal_form_results.len());
        for (&id, ty) in &self.normal_form_results {
            enc.write_declaration_id(id);
            enc.write_term(ty)?;
        }
        enc.write_usize(self.declaration_paths.len());
        for (&id, path) in &self.declaration_paths {
            enc.write_declaration_id(id);
            enc.write_u64(path.package);
            enc.write_slice(&path.modules, |enc, seg| {
                enc.write_str(seg);
                Ok(())
            })?;
            enc.write_str(&path.name);
        }
        Ok(())
    }

    pub(super) fn decode_with_shared_refinements(
        dec: &mut nir::codec::Decoder<'_>,
        shared_refinements: &nir::refinements::Refinements,
    ) -> nir::codec::CodecResult<Self> {
        let upstream_owner_end = dec.read_var_u32()?;
        let pkg_len = dec.read_bounded_len(8)?;
        let mut upstream_packages = BTreeSet::new();
        for _ in 0..pkg_len {
            upstream_packages.insert(dec.read_u64()?);
        }
        let upstream_function_owners = dec.read_vec(1, |dec| {
            Ok(OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?)))
        })?;
        let world_ref_len = dec.read_usize()?;
        if world_ref_len > shared_refinements.len() {
            return Err(nir::codec::CodecError::InvalidValue(
                "world refinement prefix exceeds shared refinements",
            ));
        }
        let refinements = shared_refinements.prefix(world_ref_len);
        dec.set_refinements(Some(shared_refinements.clone()));

        let type_parameters = read_owner_map(dec, 2, |dec| {
            dec.read_vec(2, |dec| dec.read_declaration_id())
        })?;
        let trait_parameter_types =
            read_owner_map(dec, 2, |dec| dec.read_vec(1, |dec| dec.read_term()))?;
        let parameter_domain_owners = dec.read_vec(3, |dec| {
            let id = dec.read_declaration_id()?;
            let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
            Ok((id, owner))
        })?;
        let self_types = read_owner_map(dec, 2, |dec| dec.read_term())?;
        let self_containers = read_owner_map(dec, 2, |dec| {
            Ok(OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?)))
        })?;
        let trait_memberships = dec.read_vec(2, |dec| {
            let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
            let members = dec.read_vec(1, |dec| {
                Ok(OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?)))
            })?;
            Ok((owner, members))
        })?;
        let signatures = read_owner_map(dec, 2, |dec| dec.read_term())?;
        let interface_signatures = read_owner_map(dec, 2, |dec| dec.read_term())?;
        let signature_domains = read_owner_map(dec, 2, |dec| {
            dec.read_vec(2, |dec| {
                let sort = dec.read_sort()?;
                let ty = dec.read_option(|dec| dec.read_term())?;
                Ok((sort, ty))
            })
        })?;
        let normal_parameters = read_owner_map(dec, 2, |dec| {
            dec.read_vec(4, |dec| {
                let decl = dec.read_declaration_id()?;
                let local_id = dec.read_local_id()?;
                let ty = dec.read_term()?;
                Ok((decl, local_id, ty))
            })
        })?;
        let lex_dom_len = dec.read_bounded_len(3)?;
        let mut lexical_input_domains = BTreeMap::new();
        for _ in 0..lex_dom_len {
            let id = dec.read_declaration_id()?;
            let ty = dec.read_term()?;
            lexical_input_domains.insert(id, ty);
        }
        let lexical_input_plans = read_owner_map(dec, 2, |dec| {
            dec.read_vec(4, |dec| {
                let decl = dec.read_declaration_id()?;
                let sort = dec.read_sort()?;
                let staged = dec.read_option(read_hir_id)?;
                Ok((decl, sort, staged))
            })
        })?;
        let call_in_len = dec.read_bounded_len(3)?;
        let mut callable_type_inputs = BTreeMap::new();
        for _ in 0..call_in_len {
            let local_id = dec.read_local_id()?;
            let staged = dec.read_option(|dec| {
                let decl = dec.read_declaration_id()?;
                let domain = dec.read_term()?;
                Ok((decl, domain))
            })?;
            callable_type_inputs.insert(local_id, staged);
        }

        let requirements = read_owner_map(dec, 2, |dec| {
            dec.read_vec(1, |dec| dec.read_type_predicate())
        })?;
        let result_guarantees = read_owner_map(dec, 3, |dec| {
            let decl = dec.read_declaration_id()?;
            let preds = dec.read_vec(1, |dec| dec.read_type_predicate())?;
            Ok((decl, preds))
        })?;
        let capabilities = read_owner_map(dec, 2, |dec| {
            dec.read_vec(2, |dec| dec.read_trait_requirement())
        })?;
        let program_contract_indices = dec.read_vec(5, |dec| {
            let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
            let r = dec.read_vec(1, |dec| dec.read_usize())?;
            let p = dec.read_vec(1, |dec| dec.read_usize())?;
            let d = dec.read_vec(1, |dec| dec.read_usize())?;
            let o = dec.read_option(|dec| dec.read_usize())?;
            Ok((owner, r, p, d, o))
        })?;

        let structs_len = dec.read_bounded_len(6)?;
        let mut structs = BTreeMap::new();
        for _ in 0..structs_len {
            let id = dec.read_declaration_id()?;
            let def = dec.read_struct()?;
            structs.insert(id, def);
        }
        let enums_len = dec.read_bounded_len(6)?;
        let mut enums = BTreeMap::new();
        for _ in 0..enums_len {
            let id = dec.read_declaration_id()?;
            let def = dec.read_enum()?;
            enums.insert(id, def);
        }
        let newtypes_len = dec.read_bounded_len(6)?;
        let mut newtypes = BTreeMap::new();
        for _ in 0..newtypes_len {
            let id = dec.read_declaration_id()?;
            let def = dec.read_newtype()?;
            newtypes.insert(id, def);
        }
        let alias_c_len = dec.read_bounded_len(4)?;
        let mut alias_contracts = BTreeMap::new();
        for _ in 0..alias_c_len {
            let id = dec.read_declaration_id()?;
            let c = dec.read_alias_contract()?;
            alias_contracts.insert(id, c);
        }
        let statics = read_owner_map(dec, 4, |dec| dec.read_static())?;
        let aliases = read_owner_set(dec)?;

        let alias_memo_len = dec.read_bounded_len(4)?;
        let mut completed_aliases = Vec::with_capacity(alias_memo_len);
        for _ in 0..alias_memo_len {
            let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
            let args = dec.read_vec(1, |dec| dec.read_term())?;
            let caps = dec.read_vec(1, |dec| dec.read_term())?;
            let completed = match dec.read_u8()? {
                0 => CompletedType::Identity(dec.read_term()?),
                1 => CompletedType::Description(dec.read_description_literal()?),
                tag => {
                    return Err(nir::codec::CodecError::InvalidTag(
                        "CompletedType",
                        u32::from(tag),
                    ));
                }
            };
            completed_aliases.push((owner, args, caps, completed));
        }

        let checked_alias_definitions = read_owner_set(dec)?;
        let abs_len = dec.read_bounded_len(2)?;
        let mut abstract_alias_types = BTreeSet::new();
        for _ in 0..abs_len {
            abstract_alias_types.insert(dec.read_declaration_id()?);
        }
        let alias_scopes = read_owner_map(dec, 2, |dec| {
            dec.read_option(|dec| Ok(OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?))))
        })?;
        let alias_type_views =
            read_owner_map(dec, 2, |dec| dec.read_vec(1, |dec| dec.read_term()))?;
        let constants = read_owner_map(dec, 2, |dec| dec.read_expr())?;
        let defaults = read_owner_map(dec, 2, |dec| {
            dec.read_vec(1, |dec| dec.read_option(|dec| dec.read_expr()))
        })?;
        let field_defaults = dec.read_vec(3, |dec| {
            let hid = read_hir_id(dec)?;
            let expr = dec.read_expr()?;
            Ok((hid, expr))
        })?;

        let checked_traits = dec.read_vec(8, |dec| dec.read_trait())?;
        let checked_implementations = dec.read_vec(8, |dec| dec.read_implementation())?;
        let named_len = dec.read_bounded_len(8)?;
        let mut named_implementations = BTreeMap::new();
        for _ in 0..named_len {
            let id = dec.read_declaration_id()?;
            let name = dec.read_string()?;
            let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
            let declaration = dec.read_declaration_id()?;
            let interface = dec.read_option(|dec| dec.read_declaration_id())?;
            let interface_arguments = dec.read_vec(1, |dec| dec.read_term())?;
            let subject = dec.read_term()?;
            let type_parameters = dec.read_vec(2, |dec| dec.read_declaration_id())?;
            let parameter_types = dec.read_vec(1, |dec| dec.read_term())?;
            let requirements = dec.read_vec(1, |dec| dec.read_type_predicate())?;
            let capabilities = dec.read_vec(2, |dec| dec.read_trait_requirement())?;
            let phase = match dec.read_u8()? {
                0 => hir::ImplementationPhase::Runtime,
                1 => hir::ImplementationPhase::Comptime,
                tag => {
                    return Err(nir::codec::CodecError::InvalidTag(
                        "ImplementationPhase",
                        u32::from(tag),
                    ));
                }
            };
            let methods = dec.read_vec(3, |dec| {
                let mname = dec.read_string()?;
                let body = dec.read_declaration_id()?;
                Ok((mname, body))
            })?;
            named_implementations.insert(
                id,
                NamedImplInfo {
                    name,
                    owner,
                    declaration,
                    interface,
                    interface_arguments,
                    subject,
                    type_parameters,
                    parameter_types,
                    requirements,
                    capabilities,
                    phase,
                    methods,
                },
            );
        }

        let assoc_init_len = dec.read_bounded_len(6)?;
        let mut associated_initializers = BTreeMap::new();
        for _ in 0..assoc_init_len {
            let imp_id = dec.read_declaration_id()?;
            let member_id = dec.read_declaration_id()?;
            let recipe = read_associated_recipe(dec)?;
            associated_initializers.insert((imp_id, member_id), recipe);
        }
        let rel_len = dec.read_bounded_len(4)?;
        let mut implementation_relationships = BTreeMap::new();
        for _ in 0..rel_len {
            let src = dec.read_declaration_id()?;
            let dst = dec.read_declaration_id()?;
            implementation_relationships.insert(src, dst);
        }
        let complementary_associated = dec.read_vec(6, |dec| {
            let imp_id = dec.read_declaration_id()?;
            let member_id = dec.read_declaration_id()?;
            let recipe = read_associated_recipe(dec)?;
            Ok(((imp_id, member_id), recipe))
        })?;
        let eq_len = dec.read_bounded_len(3)?;
        let mut associated_definition_equations = BTreeMap::new();
        for _ in 0..eq_len {
            let id = dec.read_declaration_id()?;
            let eqs = dec.read_vec(2, |dec| {
                let lhs = dec.read_term()?;
                let rhs = dec.read_term()?;
                Ok((lhs, rhs))
            })?;
            associated_definition_equations.insert(id, eqs);
        }
        let observed_associated_types = dec.read_vec(8, |dec| {
            let projection = dec.read_term()?;
            let implementation = dec.read_declaration_id()?;
            let member = dec.read_declaration_id()?;
            let arguments = dec.read_vec(1, |dec| dec.read_term())?;
            let result = dec.read_term()?;
            let source = dec.read_source_range()?;
            let conflict = dec.read_option(|dec| dec.read_source_range())?;
            Ok(SerializedObservedAssoc {
                projection,
                implementation,
                member,
                arguments,
                result,
                source,
                conflict,
            })
        })?;
        let member_phases = read_owner_map(dec, 2, |dec| dec.read_trait_phase())?;
        let inherited_pure_methods = read_owner_set(dec)?;

        let definition_attributes = dec.read_definition_attributes()?;
        let member_attributes = dec.read_member_attributes()?;
        let packed_structs = read_owner_map(dec, 2, |dec| dec.read_packed_mode())?;
        let packed_struct_sources = read_owner_map(dec, 3, |dec| dec.read_source_range())?;
        let volatile_storage = dec.read_volatile_storage()?;
        let layout_alignments = dec.read_layout_alignments()?;
        let intrinsic_enums = read_owner_set(dec)?;
        let direct_passing_effects = read_owner_map(dec, 2, |dec| dec.read_bool())?;
        let pattern_stable_cases = read_owner_set(dec)?;
        let quote_fn_template_flags = read_owner_map(dec, 4, |dec| {
            let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
            let bits = dec.read_u8()?;
            if (bits & !0x03) != 0 {
                return Err(nir::codec::CodecError::InvalidValue("QuoteFnTemplateFlags"));
            }
            let source = dec.read_source_range()?;
            Ok(attributes::QuoteFnTemplateFlags {
                owner,
                for_match_arms: (bits & 0x01) != 0,
                allow_non_exhaustive_instance: (bits & 0x02) != 0,
                source,
            })
        })?;
        let quote_fn_arms_by_template = read_owner_map(dec, 2, |dec| {
            dec.read_vec(1, |dec| {
                Ok(OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?)))
            })
        })?;
        let pattern_fn_arm_targets = read_owner_map(dec, 2, |dec| {
            Ok(OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?)))
        })?;
        let csp_len = dec.read_bounded_len(2)?;
        let mut computed_scalar_packets = BTreeSet::new();
        for _ in 0..csp_len {
            computed_scalar_packets.insert(dec.read_declaration_id()?);
        }
        let cpn_len = dec.read_bounded_len(2)?;
        let mut code_packet_nominals = BTreeSet::new();
        for _ in 0..cpn_len {
            code_packet_nominals.insert(dec.read_declaration_id()?);
        }
        let ire_len = dec.read_bounded_len(4)?;
        let mut internal_return_empty_replacements = BTreeMap::new();
        for _ in 0..ire_len {
            let a = dec.read_var_u32()?;
            let b = dec.read_var_u32()?;
            let id = dec.read_declaration_id()?;
            internal_return_empty_replacements.insert((a, b), id);
        }
        let reflection_spans = dec.read_reflection_spans()?;

        let open_functions = read_owner_map(dec, 8, |dec| {
            let parameters = dec.read_vec(2, |dec| {
                let sort = dec.read_sort()?;
                let ann = read_open_annotation(dec)?;
                Ok((sort, ann))
            })?;
            let result = read_open_annotation(dec)?;
            let dt_len = dec.read_bounded_len(2)?;
            let mut default_types = BTreeMap::new();
            for _ in 0..dt_len {
                let slot = dec.read_usize()?;
                let ty = dec.read_term()?;
                default_types.insert(slot, ty);
            }
            let dd_len = dec.read_bounded_len(2)?;
            let mut default_dependencies = BTreeMap::new();
            for _ in 0..dd_len {
                let slot = dec.read_usize()?;
                let deps_len = dec.read_bounded_len(1)?;
                let mut deps = BTreeSet::new();
                for _ in 0..deps_len {
                    deps.insert(dec.read_usize()?);
                }
                default_dependencies.insert(slot, deps);
            }
            let regions = read_checked_regions(dec)?;
            let flags = dec.read_u8()?;
            if (flags & !0x03) != 0 {
                return Err(nir::codec::CodecError::InvalidValue(
                    "SerializedOpenDefinition flags",
                ));
            }
            Ok(SerializedOpenDefinition {
                parameters,
                result,
                default_types,
                default_dependencies,
                regions,
                checked: (flags & 0x01) != 0,
                requires_open_instance: (flags & 0x02) != 0,
            })
        })?;
        let default_behavior_functions = read_owner_set(dec)?;
        let closed_const_regions = read_owner_map(dec, 3, read_checked_regions)?;
        let code_generators = read_owner_map(dec, 8, |dec| {
            cmtt::Generator::decode_with(dec, |dec| dec.read_expression_code_interface())
        })?;
        let pattern_generators = read_owner_map(dec, 8, cmtt::patterns::PatternGenerator::decode)?;
        let data_consumers = read_owner_map(dec, 8, |dec| {
            cmtt::Generator::decode_with(dec, |dec| dec.read_term())
        })?;

        let rd_len = dec.read_bounded_len(3)?;
        let mut runtime_domains = BTreeMap::new();
        for _ in 0..rd_len {
            let id = dec.read_runtime_id()?;
            let ty = dec.read_term()?;
            runtime_domains.insert(id, ty);
        }
        let global_runtime_origin_ids = dec.read_vec(4, |dec| {
            let origin = match dec.read_u8()? {
                0 => {
                    let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
                    let param = dec.read_declaration_id()?;
                    let prefix_args = dec.read_vec(1, |dec| dec.read_term())?;
                    GlobalRuntimeOrigin::DefaultParam {
                        owner,
                        param,
                        prefix_args,
                    }
                }
                1 => {
                    let declaration = dec.read_declaration_id()?;
                    let ty = dec.read_term()?;
                    GlobalRuntimeOrigin::ConstAddress { declaration, ty }
                }
                tag => {
                    return Err(nir::codec::CodecError::InvalidTag(
                        "GlobalRuntimeOrigin",
                        u32::from(tag),
                    ));
                }
            };
            let id = dec.read_runtime_id()?;
            Ok((origin, id))
        })?;
        let grd_len = dec.read_bounded_len(3)?;
        let mut global_runtime_deliveries = BTreeMap::new();
        for _ in 0..grd_len {
            let id = dec.read_runtime_id()?;
            let expr = dec.read_expr()?;
            global_runtime_deliveries.insert(id, expr);
        }
        let next_runtime_id = dec.read_var_u32()?;
        let next_temporary_binding = dec.read_var_u32()?;
        let def_identity_base = dec.read_var_u32()?;
        let def_identity_delta = dec.read_var_u32()?;
        let def_identity_escapes = dec.read_bool()?;
        let expansion_sources = dec.read_vec(4, |dec| dec.read_expansion_source())?;
        let generated_functions_next = dec.read_var_u32()?;
        let generated_functions_bodies = dec.read_vec(8, |dec| dec.read_function())?;
        let match_plans = dec.read_match_plans()?;
        let safety_contracts = dec.read_safety_contracts()?;
        let cb_len = dec.read_bounded_len(3)?;
        let mut contract_boundaries = BTreeMap::new();
        for _ in 0..cb_len {
            let id = dec.read_declaration_id()?;
            let boundary = dec.read_contract_boundary()?;
            contract_boundaries.insert(id, boundary);
        }
        let ordinary_behavior_functions = dec.read_vec(8, |dec| dec.read_function())?;
        let checked_runtime_functions = read_owner_map(dec, 8, |dec| dec.read_function())?;
        let spec_functions = read_owner_map(dec, 8, |dec| dec.read_function())?;
        let published_local_implementations = dec.read_vec(8, |dec| dec.read_implementation())?;
        let plmt_len = dec.read_bounded_len(3)?;
        let mut published_local_method_templates = BTreeMap::new();
        for _ in 0..plmt_len {
            let id = dec.read_declaration_id()?;
            let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
            published_local_method_templates.insert(id, owner);
        }
        let tbk_len = dec.read_bounded_len(1)?;
        let mut tracked_build_keys = BTreeSet::new();
        for _ in 0..tbk_len {
            tracked_build_keys.insert(dec.read_string()?);
        }
        let dd_len = dec.read_bounded_len(3)?;
        let mut derivation_defaults = BTreeMap::new();
        for _ in 0..dd_len {
            let request_owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
            let target_index = dec.read_var_u32()?;
            let strategy_owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
            derivation_defaults.insert((request_owner, target_index), strategy_owner);
        }
        let validated_deriver_attrs = read_owner_set(dec)?;
        let bip_len = dec.read_bounded_len(8)?;
        let mut builtin_implementation_packages = BTreeSet::new();
        for _ in 0..bip_len {
            builtin_implementation_packages.insert(dec.read_u64()?);
        }
        let target = dec.read_option(|dec| {
            let bits = dec.read_var_u32()?;
            nir::target::TargetData::new(bits)
                .map_err(|_| nir::codec::CodecError::InvalidValue("TargetData pointer_bits"))
        })?;
        let normal_form_metadata = dec.read_vec(4, read_nf_head)?;
        let nfr_len = dec.read_bounded_len(3)?;
        let mut normal_form_results = BTreeMap::new();
        for _ in 0..nfr_len {
            let id = dec.read_declaration_id()?;
            let ty = dec.read_term()?;
            normal_form_results.insert(id, ty);
        }
        let dp_len = dec.read_bounded_len(12)?;
        let mut declaration_paths = BTreeMap::new();
        for _ in 0..dp_len {
            let id = dec.read_declaration_id()?;
            let package = dec.read_u64()?;
            let modules = dec.read_vec(1, |dec| dec.read_string())?;
            let name = dec.read_string()?;
            declaration_paths.insert(
                id,
                n::CanonicalDeclarationPath {
                    package,
                    modules,
                    name,
                },
            );
        }

        Ok(Self {
            upstream_owner_end,
            upstream_packages,
            upstream_function_owners,
            refinements,
            type_parameters,
            trait_parameter_types,
            parameter_domain_owners,
            self_types,
            self_containers,
            trait_memberships,
            signatures,
            interface_signatures,
            signature_domains,
            normal_parameters,
            lexical_input_domains,
            lexical_input_plans,
            callable_type_inputs,
            requirements,
            result_guarantees,
            capabilities,
            program_contract_indices,
            structs,
            enums,
            newtypes,
            alias_contracts,
            statics,
            aliases,
            completed_aliases,
            checked_alias_definitions,
            abstract_alias_types,
            alias_scopes,
            alias_type_views,
            constants,
            defaults,
            field_defaults,
            checked_traits,
            checked_implementations,
            named_implementations,
            associated_initializers,
            implementation_relationships,
            complementary_associated,
            associated_definition_equations,
            observed_associated_types,
            member_phases,
            inherited_pure_methods,
            definition_attributes,
            member_attributes,
            packed_structs,
            packed_struct_sources,
            volatile_storage,
            layout_alignments,
            intrinsic_enums,
            direct_passing_effects,
            pattern_stable_cases,
            quote_fn_template_flags,
            quote_fn_arms_by_template,
            pattern_fn_arm_targets,
            computed_scalar_packets,
            code_packet_nominals,
            internal_return_empty_replacements,
            reflection_spans,
            open_functions,
            default_behavior_functions,
            closed_const_regions,
            code_generators,
            pattern_generators,
            data_consumers,
            runtime_domains,
            global_runtime_origin_ids,
            global_runtime_deliveries,
            next_runtime_id,
            next_temporary_binding,
            def_identity_base,
            def_identity_delta,
            def_identity_escapes,
            expansion_sources,
            generated_functions_next,
            generated_functions_bodies,
            match_plans,
            safety_contracts,
            contract_boundaries,
            ordinary_behavior_functions,
            checked_runtime_functions,
            spec_functions,
            published_local_implementations,
            published_local_method_templates,
            tracked_build_keys,
            derivation_defaults,
            validated_deriver_attrs,
            builtin_implementation_packages,
            target,
            normal_form_metadata,
            normal_form_results,
            declaration_paths,
            prebaked: PrebakedSlot::default(),
        })
    }
}

fn write_hir_id(enc: &mut nir::codec::Encoder, id: hir::HirId) {
    enc.write_var_u32(id.owner.def_id.raw());
    enc.write_var_u32(id.local_id.raw());
}

fn read_hir_id(dec: &mut nir::codec::Decoder<'_>) -> nir::codec::CodecResult<hir::HirId> {
    let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
    let local_id = hir::ItemLocalId::new(dec.read_var_u32()?);
    Ok(hir::HirId::new(owner, local_id))
}

fn write_owner_set(enc: &mut nir::codec::Encoder, set: &BTreeSet<OwnerId>) {
    enc.write_usize(set.len());
    for &owner in set {
        enc.write_var_u32(owner.def_id.raw());
    }
}

fn read_owner_set(dec: &mut nir::codec::Decoder<'_>) -> nir::codec::CodecResult<BTreeSet<OwnerId>> {
    let len = dec.read_bounded_len(1)?;
    let mut out = BTreeSet::new();
    for _ in 0..len {
        out.insert(OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?)));
    }
    Ok(out)
}

fn write_owner_map<V>(
    enc: &mut nir::codec::Encoder,
    map: &BTreeMap<OwnerId, V>,
    mut write_val: impl FnMut(&mut nir::codec::Encoder, &V) -> nir::codec::CodecResult,
) -> nir::codec::CodecResult {
    enc.write_usize(map.len());
    for (&owner, val) in map {
        enc.write_var_u32(owner.def_id.raw());
        write_val(enc, val)?;
    }
    Ok(())
}

fn read_owner_map<V>(
    dec: &mut nir::codec::Decoder<'_>,
    min_bytes: usize,
    mut read_val: impl FnMut(&mut nir::codec::Decoder<'_>) -> nir::codec::CodecResult<V>,
) -> nir::codec::CodecResult<BTreeMap<OwnerId, V>> {
    let len = dec.read_bounded_len(min_bytes)?;
    let mut out = BTreeMap::new();
    for _ in 0..len {
        let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
        let val = read_val(dec)?;
        out.insert(owner, val);
    }
    Ok(out)
}

fn write_associated_recipe(
    enc: &mut nir::codec::Encoder,
    recipe: &interfaces::AssociatedRecipe,
) -> nir::codec::CodecResult {
    enc.write_var_u32(recipe.owner.def_id.raw());
    enc.write_slice(&recipe.parameters, |enc, id| {
        enc.write_declaration_id(*id);
        Ok(())
    })?;
    enc.write_slice(&recipe.arguments, |enc, t| enc.write_term(t))?;
    enc.write_bool(recipe.independent_data);
    Ok(())
}

fn read_associated_recipe(
    dec: &mut nir::codec::Decoder<'_>,
) -> nir::codec::CodecResult<interfaces::AssociatedRecipe> {
    let owner = OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?));
    let parameters = dec.read_vec(2, |dec| dec.read_declaration_id())?;
    let arguments = dec.read_vec(1, |dec| dec.read_term())?;
    let independent_data = dec.read_bool()?;
    Ok(interfaces::AssociatedRecipe {
        owner,
        parameters,
        arguments,
        independent_data,
    })
}

fn write_open_annotation(
    enc: &mut nir::codec::Encoder,
    ann: &SerializedOpenAnnotation,
) -> nir::codec::CodecResult {
    match ann {
        SerializedOpenAnnotation::Known(ty) => {
            enc.write_u8(0);
            enc.write_term(ty)
        }
        SerializedOpenAnnotation::Description(d) => {
            enc.write_u8(1);
            enc.write_description_literal(d)
        }
        SerializedOpenAnnotation::InputType { slot } => {
            enc.write_u8(2);
            enc.write_usize(*slot);
            Ok(())
        }
        SerializedOpenAnnotation::Suspended { owner, slot } => {
            enc.write_u8(3);
            enc.write_var_u32(owner.def_id.raw());
            enc.write_usize(*slot);
            Ok(())
        }
    }
}

fn read_open_annotation(
    dec: &mut nir::codec::Decoder<'_>,
) -> nir::codec::CodecResult<SerializedOpenAnnotation> {
    match dec.read_u8()? {
        0 => Ok(SerializedOpenAnnotation::Known(dec.read_term()?)),
        1 => Ok(SerializedOpenAnnotation::Description(
            dec.read_description_literal()?,
        )),
        2 => Ok(SerializedOpenAnnotation::InputType {
            slot: dec.read_usize()?,
        }),
        3 => Ok(SerializedOpenAnnotation::Suspended {
            owner: OwnerId::new(hir::LocalDefId::new(dec.read_var_u32()?)),
            slot: dec.read_usize()?,
        }),
        tag => Err(nir::codec::CodecError::InvalidTag(
            "SerializedOpenAnnotation",
            u32::from(tag),
        )),
    }
}

fn write_checked_regions(enc: &mut nir::codec::Encoder, regions: &open_functions::CheckedRegions) {
    enc.write_usize(regions.tuple_loops.len());
    for &id in &regions.tuple_loops {
        enc.write_local_id(id);
    }
    enc.write_usize(regions.const_continuation_blocks.len());
    for &id in &regions.const_continuation_blocks {
        enc.write_local_id(id);
    }
}

fn read_checked_regions(
    dec: &mut nir::codec::Decoder<'_>,
) -> nir::codec::CodecResult<open_functions::CheckedRegions> {
    let tl_len = dec.read_bounded_len(2)?;
    let mut tuple_loops = BTreeSet::new();
    for _ in 0..tl_len {
        tuple_loops.insert(dec.read_local_id()?);
    }
    let cc_len = dec.read_bounded_len(2)?;
    let mut const_continuation_blocks = BTreeSet::new();
    for _ in 0..cc_len {
        const_continuation_blocks.insert(dec.read_local_id()?);
    }
    Ok(open_functions::CheckedRegions {
        tuple_loops,
        const_continuation_blocks,
    })
}

fn write_nf_head(
    enc: &mut nir::codec::Encoder,
    head: &nir::normal_forms::Head,
) -> nir::codec::CodecResult {
    enc.write_option(head.collector.as_ref(), |enc, c| {
        enc.write_usize(c.slot);
        enc.write_option(c.name.as_ref(), |enc, name| {
            enc.write_str(name);
            Ok(())
        })
    })?;
    enc.write_u8(match head.role {
        nir::normal_forms::Role::Opaque => 0,
        nir::normal_forms::Role::Tuple => 1,
        nir::normal_forms::Role::TypeList => 2,
        nir::normal_forms::Role::Array => 3,
        nir::normal_forms::Role::MaybeUninitStorage => 4,
        nir::normal_forms::Role::ManuallyDropStorage => 5,
    });
    enc.write_declaration_id(head.declaration);
    enc.write_slice(&head.parameters, |enc, p| {
        enc.write_declaration_id(p.declaration);
        enc.write_local_id(p.binding);
        enc.write_u8(match p.kind {
            nir::normal_forms::Kind::Type => 0,
            nir::normal_forms::Kind::Value => 1,
        });
        enc.write_term(&p.ty)
    })?;
    enc.write_slice(&head.requirements, |enc, req| enc.write_type_predicate(req))
}

fn read_nf_head(
    dec: &mut nir::codec::Decoder<'_>,
) -> nir::codec::CodecResult<nir::normal_forms::Head> {
    let collector = dec.read_option(|dec| {
        let slot = dec.read_usize()?;
        let name = dec.read_option(|dec| Ok(std::sync::Arc::<str>::from(dec.read_string()?)))?;
        Ok(nir::normal_forms::Collector { slot, name })
    })?;
    let role = match dec.read_u8()? {
        0 => nir::normal_forms::Role::Opaque,
        1 => nir::normal_forms::Role::Tuple,
        2 => nir::normal_forms::Role::TypeList,
        3 => nir::normal_forms::Role::Array,
        4 => nir::normal_forms::Role::MaybeUninitStorage,
        5 => nir::normal_forms::Role::ManuallyDropStorage,
        tag => {
            return Err(nir::codec::CodecError::InvalidTag(
                "normal_forms::Role",
                u32::from(tag),
            ));
        }
    };
    let declaration = dec.read_declaration_id()?;
    let parameters = dec.read_vec(5, |dec| {
        let declaration = dec.read_declaration_id()?;
        let binding = dec.read_local_id()?;
        let kind = match dec.read_u8()? {
            0 => nir::normal_forms::Kind::Type,
            1 => nir::normal_forms::Kind::Value,
            tag => {
                return Err(nir::codec::CodecError::InvalidTag(
                    "normal_forms::Kind",
                    u32::from(tag),
                ));
            }
        };
        let ty = dec.read_term()?;
        Ok(nir::normal_forms::Parameter {
            declaration,
            binding,
            kind,
            ty,
        })
    })?;
    let requirements = dec.read_vec(1, |dec| dec.read_type_predicate())?;
    Ok(nir::normal_forms::Head {
        collector,
        role,
        declaration,
        parameters,
        requirements,
    })
}
