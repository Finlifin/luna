//! Evaluate metadata once and apply supported phase properties before interfaces.
use super::*;
use std::sync::Arc;

mod demands;

pub(super) use demands::{Demands, index_suppliers};

mod abi;
mod compilation;
mod derivation;
mod effects;
mod layout;
mod layouts;
mod macros;
mod merge;
mod metadata;
mod pattern;
mod phases;
mod purity;
mod quote_fn_template;
mod stability;
mod volatile;

pub use abi::{AbiEntry, calling_conventions};
pub use compilation::{IntrinsicEnumMarker, intrinsic_enum_markers};
pub use derivation::{DefaultStrategyMarker, default_strategy_markers};
pub use effects::{EffectDirectPassing, direct_passing_effects};
pub use layout::{AlignTarget, PackedStructLayout, aligned_layouts, packed_structs};
pub use macros::{MacroHandlerAttr, MacroKindTag, macro_handlers};
pub use merge::{MergeFailure, MergedTarget, SelectedValue, merge};
pub use metadata::{MetadataEntry, metadata_entries};
pub use pattern::{PatternCaseStability, stable_case_patterns};
pub use phases::{MemberPhase, member_phases};
pub use purity::{PurityEntry, PurityTier, purity_annotations};
pub use quote_fn_template::{QuoteFnTemplateFlags, quote_fn_template_flags};
pub use stability::{StableSinceEntry, is_valid_semver, stable_since_versions};
pub use volatile::{VolatileTarget, volatile_targets};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelineCallback {
    pub owner: OwnerId,
    pub enabled: bool,
    pub source: n::SourceRange,
}

impl std::fmt::Display for PipelineCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(pipeline-callback (owner {}) (enabled {}) (source {} {}))",
            self.owner, self.enabled, self.source.start, self.source.end
        )
    }
}

/// Validate `__flurry_pipeline` markers (`^attrs.compilation.pipeline`) on `comptime fn` items.
pub fn pipeline_callbacks(
    package: &hir::Package<'_>,
    merged: &[MergedTarget<'_>],
    budget: &mut comptime_runtime::Budget,
) -> Result<Vec<PipelineCallback>, MergeFailure> {
    let mut output = Vec::new();
    for target in merged {
        let location = target.source();
        budget.consume(1).map_err(|e| MergeFailure {
            source: location,
            message: e.to_string(),
        })?;
        let Some(selected) = target.get("__flurry_pipeline") else {
            continue;
        };
        let location = selected.origin.source;
        let failure = |message: &str| MergeFailure {
            source: location,
            message: message.into(),
        };
        if selected.entry.is_none() || selected.origin.configuration_key.is_some() {
            return Err(failure(
                "__flurry_pipeline cannot be attached via definition configuration; use ^attrs.compilation.pipeline",
            ));
        }
        let hir::AttributeTarget::Definition(owner) = target.target else {
            return Err(failure(
                "__flurry_pipeline requires a `comptime fn` pipeline callback definition",
            ));
        };
        let is_comptime_fn = package.item(owner).is_some_and(|item| {
            matches!(
                &item.kind,
                ItemKind::Fn(sig, _)
                    if sig.modifiers.is_comptime
                        && !sig.modifiers.is_quote
                        && !sig.modifiers.is_normal_form_head
            )
        });
        if !is_comptime_fn {
            return Err(failure(
                "__flurry_pipeline requires a `comptime fn` pipeline callback definition",
            ));
        }
        if selected.value.ty != p(P::Bool) {
            return Err(failure("__flurry_pipeline requires the Bool domain"));
        }
        let enabled = match selected.value.kind {
            K::Literal(n::Literal::Bool(enabled)) | K::ComptimeValue(Term::Bool(enabled)) => {
                enabled
            }
            _ => {
                return Err(failure("__flurry_pipeline requires a completed Bool value"));
            }
        };
        output.push(PipelineCallback {
            owner,
            enabled,
            source: location,
        });
    }
    Ok(output)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectStackStrategy {
    pub owner: OwnerId,
    pub mode: String,
    pub source: n::SourceRange,
}

impl std::fmt::Display for EffectStackStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(effect-stack-strategy (owner {}) (mode {:?}) (source {} {}))",
            self.owner, self.mode, self.source.start, self.source.end
        )
    }
}

/// Validate `__flurry_effect_strategy` (`^attrs.effects.stack_strategy(...)`) on functions and effects.
pub fn effect_stack_strategies(
    package: &hir::Package<'_>,
    merged: &[MergedTarget<'_>],
    budget: &mut comptime_runtime::Budget,
) -> Result<Vec<EffectStackStrategy>, MergeFailure> {
    let mut output = Vec::new();
    for target in merged {
        let location = target.source();
        budget.consume(1).map_err(|e| MergeFailure {
            source: location,
            message: e.to_string(),
        })?;
        let Some(selected) = target.get("__flurry_effect_strategy") else {
            continue;
        };
        let location = selected.origin.source;
        let failure = |message: &str| MergeFailure {
            source: location,
            message: message.into(),
        };
        if selected.entry.is_none() || selected.origin.configuration_key.is_some() {
            return Err(failure(
                "__flurry_effect_strategy cannot be attached via definition configuration; use ^attrs.effects.stack_strategy",
            ));
        }
        let hir::AttributeTarget::Definition(owner) = target.target else {
            return Err(failure(
                "__flurry_effect_strategy requires a function or effect declaration",
            ));
        };
        let valid_target = package.item(owner).is_some_and(|item| {
            matches!(
                &item.kind,
                ItemKind::Fn(..) | ItemKind::FnDeclaration(..) | ItemKind::Effect(..)
            )
        });
        if !valid_target {
            return Err(failure(
                "__flurry_effect_strategy requires a function or effect declaration",
            ));
        }
        if selected.value.ty != p(P::Symbol) {
            return Err(failure(
                "__flurry_effect_strategy requires the Symbol domain",
            ));
        }
        let mode = match &selected.value.kind {
            K::Literal(n::Literal::Symbol(name)) => name.as_str(),
            K::ComptimeValue(Term::Symbol(name)) => name.as_ref(),
            _ => {
                return Err(failure(
                    "__flurry_effect_strategy requires a completed Symbol value",
                ));
            }
        };
        if !matches!(mode, "bounded_pool" | "guarded_pool" | "inline_frame") {
            return Err(failure(
                "unsupported __flurry_effect_strategy; expected .bounded_pool, .guarded_pool, or .inline_frame",
            ));
        }
        output.push(EffectStackStrategy {
            owner,
            mode: mode.to_string(),
            source: location,
        });
    }
    Ok(output)
}

/// An independently materialized attribute in HIR application order. Configuration
/// entries retain their key; prefixes produce an Object. No merge has happened.
#[derive(Clone, Debug)]
pub struct EvaluatedAttribute {
    pub target: hir::AttributeTarget,
    pub lexical_owner: OwnerId,
    pub source: n::SourceRange,
    pub configuration_key: Option<String>,
    pub value: n::Expr,
}

impl std::fmt::Display for EvaluatedAttribute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(evaluated-attribute (target {}) (lexical-owner {}) (source {} {}) (configuration",
            self.target, self.lexical_owner, self.source.start, self.source.end
        )?;
        if let Some(key) = &self.configuration_key {
            write!(f, " {key:?}")?;
        }
        write!(f, ") (value {}))", self.value)
    }
}

fn merge_error(failure: MergeFailure) -> Error {
    Error {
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
    }
}

/// Inspect completed metadata using ordinary elaboration and comptime evaluation.
/// This returns no executable package: layout, ABI and other attribute consumers
/// must still discharge their contracts before normal compilation can proceed.
/// Generic/runtime-dependent metadata and reflection cycles remain unsupported;
/// they are diagnosed rather than replaced by empty objects. Failure returns no
/// partial attribute list and does not modify the input HIR.
pub fn inspect(
    package: &hir::Package<'_>,
    package_identities: &BTreeMap<u32, u64>,
    protocols: &Protocols,
    target: Option<nir::target::TargetData>,
) -> Result<Vec<EvaluatedAttribute>, Error> {
    let mut invocation_steps = default_elaboration_steps(package_identities.len());
    elaborate_with_attributes(
        package,
        package_identities,
        protocols,
        target,
        true,
        &mut invocation_steps,
    )
    .map(|(_, attributes)| attributes)
}

impl Checker<'_, '_> {
    pub(super) fn prepare_phase_attributes_in_range(
        &mut self,
        inspect_only: bool,
        range: world_cache::OwnerRange,
    ) -> Result<Vec<EvaluatedAttribute>, Error> {
        let attr_owner = |attribute: &hir::DeferredDefinitionAttribute<'_>| match attribute.target {
            hir::AttributeTarget::Definition(owner) => owner,
            hir::AttributeTarget::Member(id) => id.owner,
        };
        let has_matching_attrs = self
            .package
            .definition_attributes
            .iter()
            .any(|attr| range.contains(attr_owner(attr)));
        let has_comptime_only_trait = self.package.owners().any(|(owner, info)| {
            range.contains(owner)
                && matches!(&info.node.expect_item().kind, ItemKind::Trait(def) if def.comptime_only)
        });
        if !has_matching_attrs && !has_comptime_only_trait {
            if matches!(range, world_cache::OwnerRange::Suffix(_)) {
                // Prefix retained attribute demands in case the suffix had
                // deferred definition attributes; with none in the suffix,
                // release them now just like the non-retained path does.
                self.attribute_demands = demands::Demands::default();
            }
            return Ok(Vec::new());
        }
        let is_suffix = matches!(range, world_cache::OwnerRange::Suffix(_));
        let prefix_frozen = if is_suffix {
            match &self.definition_attributes {
                n::DefinitionAttributes::Frozen(existing) => Some(existing.clone()),
                _ => None,
            }
        } else {
            None
        };
        if is_suffix && self.attribute_demands.tracks_publications() {
            if let Some(existing) = &prefix_frozen {
                for (id, value) in existing.iter() {
                    self.attribute_demands
                        .merged
                        .entry(*id)
                        .or_insert_with(|| Some(value.clone()));
                }
            }
            let mut pending_targets = BTreeSet::new();
            for attribute in &self.package.definition_attributes {
                if let hir::AttributeTarget::Definition(owner) = attribute.target {
                    pending_targets.insert(declaration(
                        self.package,
                        &self.package_identities,
                        owner,
                    ));
                }
            }
            if !pending_targets.is_empty() {
                self.definition_attributes =
                    n::DefinitionAttributes::Pending(Arc::new(pending_targets));
            }
        }
        let retain_demands = matches!(range, world_cache::OwnerRange::Prefix(_));
        let (attributes, demanded) = self.evaluate_attributes_filtered(retain_demands, |attr| {
            range.contains(attr_owner(attr))
        })?;
        let mut budget = comptime_runtime::Budget {
            steps: usize::try_from(self.required_steps).unwrap_or(usize::MAX),
            ..Default::default()
        };
        let before = budget.steps;
        let result = (|| {
            let selected = merge(&attributes, 1024, &mut budget)?;
            let phases =
                phases::member_phases_in_range(self.package, &selected, range, &mut budget)?;
            let packed = packed_structs(self.package, &selected, &mut budget)?;
            let packed_owners: BTreeSet<OwnerId> = packed
                .iter()
                .filter(|entry| entry.mode.is_packed())
                .map(|entry| entry.owner)
                .collect();
            let aligned = aligned_layouts(self.package, &selected, &packed_owners, &mut budget)?;
            let volatile = volatile_targets(self.package, &selected, &packed_owners, &mut budget)?;
            let direct_passing = direct_passing_effects(self.package, &selected, &mut budget)?;
            let effect_strategies = effect_stack_strategies(self.package, &selected, &mut budget)?;
            let direct_passing_owners: BTreeSet<OwnerId> = direct_passing
                .iter()
                .filter(|entry| entry.enabled)
                .map(|entry| entry.owner)
                .collect();
            for strategy in &effect_strategies {
                if direct_passing_owners.contains(&strategy.owner)
                    && matches!(strategy.mode.as_str(), "bounded_pool" | "guarded_pool")
                {
                    return Err(MergeFailure {
                        source: strategy.source,
                        message: format!(
                            "direct_passing effect cannot request pooled stack strategy `.{}`; use `.inline_frame` or remove `direct_passing`",
                            strategy.mode
                        ),
                    });
                }
            }
            let _metadata = metadata_entries(self.package, &selected, &mut budget)?;
            let _defaults = default_strategy_markers(self.package, &selected, &mut budget)?;
            let _abi = calling_conventions(self.package, &selected, &mut budget)?;
            let _purity = purity_annotations(self.package, &selected, &mut budget)?;
            let _stability = stable_since_versions(self.package, &selected, &mut budget)?;
            let _macros = macro_handlers(self.package, &selected, &mut budget)?;
            let _pipelines = pipeline_callbacks(self.package, &selected, &mut budget)?;
            let quote_templates = quote_fn_template_flags(self.package, &selected, &mut budget)?;
            let stable_cases = stable_case_patterns(self.package, &selected, &mut budget)?;
            let intrinsic_enums = intrinsic_enum_markers(self.package, &selected, &mut budget)?;
            let _compilation_hints =
                compilation::compilation_hint_markers(self.package, &selected, &mut budget)?;
            for target in &selected {
                for (key, value) in target.iter() {
                    if inspect_only {
                        continue;
                    }
                    let is_official_flurry_key = matches!(
                        key,
                        "__flurry_comptime_phase"
                            | "__flurry_direct_passing"
                            | "__flurry_effect_strategy"
                            | "__flurry_metadata"
                            | "__flurry_derivation_default"
                            | "__flurry_packed_mode"
                            | "__flurry_align"
                            | "__flurry_volatile"
                            | "__flurry_abi"
                            | "__flurry_purity"
                            | "__flurry_stable_since"
                            | "__flurry_macro_kind"
                            | "__flurry_macro_variadic"
                            | "__flurry_macro_grammar"
                            | "__flurry_quote_fn_template_for_match_arms"
                            | "__flurry_quote_fn_template_allow_non_exhaustive_instance"
                            | "__flurry_pattern_stable"
                            | "__flurry_intrinsic_enum"
                            | "__flurry_pipeline"
                            | "__flurry_inline_always"
                            | "__flurry_inline_never"
                            | "__flurry_cold"
                    );
                    if is_official_flurry_key {
                        continue;
                    }
                    // The `__flurry_*` namespace is strictly reserved for official compiler
                    // attributes; unknown keys in this namespace, unsupported definition
                    // configuration modifiers (`.key value`), and retired bare official keys
                    // (`packed`) are rejected. Open non-`__flurry_*` prefix domain attributes
                    // (Tier 2 / user metadata) merge freely by key on definitions and members.
                    let reject_unknown = key.starts_with("__flurry_")
                        || value.origin.configuration_key.is_some()
                        || key == "packed";
                    if reject_unknown {
                        return Err(MergeFailure {
                            source: value.origin.source,
                            message: format!(
                                "elaboration is not implemented for definition attribute or modifier `{key}`"
                            ),
                        });
                    }
                }
            }
            let (frozen, member_frozen) = if inspect_only {
                (None, None)
            } else {
                (
                    Some(self.publish_definition_attributes(&selected, demanded, &mut budget)?),
                    Some(self.publish_member_attributes(&selected, &mut budget)?),
                )
            };
            Ok((
                phases,
                packed,
                aligned,
                volatile,
                direct_passing,
                quote_templates,
                stable_cases,
                intrinsic_enums,
                frozen,
                member_frozen,
            ))
        })();
        self.required_steps = self
            .required_steps
            .saturating_sub((before - budget.steps) as u64);
        /*
         * Raw inspection may expose Objects which are not legal merge inputs.
         * It returns no executable package; only a complete valid phase plan
         * influences its interface checks. Executable compilation never takes
         * this diagnostic-only path.
         */
        if inspect_only && result.is_err() {
            return Ok(attributes);
        }
        let (
            phases,
            packed,
            aligned,
            volatile,
            direct_passing,
            quote_templates,
            stable_cases,
            intrinsic_enums,
            frozen,
            member_frozen,
        ) = result.map_err(merge_error)?;
        if !is_suffix {
            self.member_phases.clear();
            self.packed_structs.clear();
            self.packed_struct_sources.clear();
            self.volatile_storage = Default::default();
            self.layout_alignments = Default::default();
            self.direct_passing_effects.clear();
            self.quote_fn_template_flags.clear();
            self.pattern_stable_cases.clear();
            self.intrinsic_enums.clear();
        }
        self.member_phases.extend(phases.into_iter().map(|entry| {
            (
                entry.owner,
                match entry.phase {
                    hir::ImplementationPhase::Runtime => n::TraitPhase::Runtime,
                    hir::ImplementationPhase::Comptime => n::TraitPhase::Comptime,
                },
            )
        }));
        for entry in packed {
            if entry.mode.is_packed() {
                self.packed_structs.insert(entry.owner, entry.mode);
                self.packed_struct_sources.insert(entry.owner, entry.source);
            }
        }
        for entry in volatile {
            match entry {
                VolatileTarget::Definition {
                    owner,
                    enabled: true,
                    ..
                } => {
                    let id = declaration(self.package, &self.package_identities, owner);
                    self.volatile_storage.declarations.insert(id);
                }
                VolatileTarget::Field {
                    owner,
                    field_index,
                    enabled: true,
                    ..
                } => {
                    let id = declaration(self.package, &self.package_identities, owner);
                    self.volatile_storage
                        .fields
                        .entry(id)
                        .or_default()
                        .insert(field_index);
                }
                _ => {}
            }
        }
        for entry in aligned {
            match entry {
                AlignTarget::Definition { owner, align, .. } => {
                    let id = declaration(self.package, &self.package_identities, owner);
                    self.layout_alignments.declarations.insert(id, align);
                }
                AlignTarget::Field {
                    owner,
                    field_index,
                    align,
                    ..
                } => {
                    let id = declaration(self.package, &self.package_identities, owner);
                    self.layout_alignments
                        .fields
                        .insert((id, field_index), align);
                }
            }
        }
        self.direct_passing_effects.extend(
            direct_passing
                .into_iter()
                .map(|entry| (entry.owner, entry.enabled)),
        );
        self.quote_fn_template_flags.extend(
            quote_templates
                .into_iter()
                .map(|entry| (entry.owner, entry)),
        );
        self.pattern_stable_cases.extend(
            stable_cases
                .into_iter()
                .filter(|entry| entry.stable)
                .map(|entry| entry.owner),
        );
        self.intrinsic_enums.extend(
            intrinsic_enums
                .into_iter()
                .filter(|entry| entry.enabled)
                .map(|entry| entry.owner),
        );
        if let Some(frozen) = frozen {
            if is_suffix {
                let mut merged = prefix_frozen
                    .map(|existing| (*existing).clone())
                    .unwrap_or_default();
                merged.extend(frozen);
                self.definition_attributes = if merged.is_empty() {
                    Default::default()
                } else {
                    n::DefinitionAttributes::Frozen(merged.into())
                };
            } else {
                self.definition_attributes = if frozen.is_empty() {
                    Default::default()
                } else {
                    n::DefinitionAttributes::Frozen(frozen.into())
                };
            }
        } else if let Some(existing) = prefix_frozen {
            self.definition_attributes = n::DefinitionAttributes::Frozen(existing);
        }
        if let Some(member_frozen) = member_frozen {
            if is_suffix {
                self.member_attributes
                    .struct_fields
                    .extend(member_frozen.struct_fields);
                self.member_attributes
                    .enum_variants
                    .extend(member_frozen.enum_variants);
            } else {
                *self.member_attributes = member_frozen;
            }
        }
        Ok(attributes)
    }

    fn publish_definition_attributes(
        &self,
        selected: &[MergedTarget<'_>],
        mut demanded: demands::FrozenSuppliers,
        budget: &mut comptime_runtime::Budget,
    ) -> Result<BTreeMap<DeclarationId, Arc<Term>>, MergeFailure> {
        let mut published = BTreeMap::new();
        for target in selected {
            let hir::AttributeTarget::Definition(owner) = target.target else {
                continue;
            };
            let id = declaration(self.package, &self.package_identities, owner);
            if !demanded.is_empty() {
                let work = (usize::BITS - demanded.len().leading_zeros()) as usize + 1;
                budget.consume(work).map_err(|e| MergeFailure {
                    source: source(
                        self.package
                            .item(owner)
                            .expect("checked attribute owner")
                            .span,
                    ),
                    message: e.to_string(),
                })?;
            }
            let object = if let Some(value) = demanded.remove(&id) {
                value
            } else {
                self.freeze_attribute_object(target, budget)?.map(Arc::new)
            };
            if let Some(value) = object {
                published.insert(id, value);
            }
        }
        Ok(published)
    }

    fn publish_member_attributes(
        &self,
        selected: &[MergedTarget<'_>],
        budget: &mut comptime_runtime::Budget,
    ) -> Result<n::MemberAttributes, MergeFailure> {
        let mut published = n::MemberAttributes::default();
        let empty_obj = Arc::new(nir::objects::value(Vec::new()));
        for target in selected {
            let hir::AttributeTarget::Member(hir_id) = target.target else {
                continue;
            };
            let owner = hir_id.owner;
            let Some(item) = self.package.item(owner) else {
                continue;
            };
            let Some(obj) = self.freeze_attribute_object(target, budget)? else {
                continue;
            };
            let id = declaration(self.package, &self.package_identities, owner);
            match &item.kind {
                ItemKind::Struct(def) => {
                    if let Some(field_index) = def.fields.iter().position(|f| f.hir_id == hir_id) {
                        let slot = published
                            .struct_fields
                            .entry(id)
                            .or_insert_with(|| vec![empty_obj.clone(); def.fields.len()]);
                        if let Some(cell) = slot.get_mut(field_index) {
                            *cell = Arc::new(obj);
                        }
                    }
                }
                ItemKind::Enum(def) => {
                    if let Ok((leaves, _)) = nominal::enum_leaves(def.variants) {
                        if let Some(variant_index) =
                            leaves.iter().position(|(v, _)| v.hir_id == hir_id)
                        {
                            let slot = published
                                .enum_variants
                                .entry(id)
                                .or_insert_with(|| vec![empty_obj.clone(); leaves.len()]);
                            if let Some(cell) = slot.get_mut(variant_index) {
                                *cell = Arc::new(obj);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(published)
    }

    fn freeze_attribute_object(
        &self,
        target: &MergedTarget<'_>,
        budget: &mut comptime_runtime::Budget,
    ) -> Result<Option<Term>, MergeFailure> {
        let mut entries = Vec::new();
        for (key, item) in target.iter() {
            budget
                .consume(key.len().saturating_add(4))
                .map_err(|e| MergeFailure {
                    source: item.origin.source,
                    message: e.to_string(),
                })?;
            nir::type_computations::charge_term(&item.value.ty, &mut budget.steps).map_err(
                |e| MergeFailure {
                    source: item.origin.source,
                    message: e.to_string(),
                },
            )?;
            let domain = item.value.ty.clone();
            let frozen = self
                .observe_normal_input_in(item.value, 0, budget, &BTreeMap::new())
                .map_err(|failure| MergeFailure {
                    source: item.origin.source,
                    message: format!(
                        "attribute `{key}` requires a freezeable comptime value: {failure}"
                    ),
                })?;
            entries.push(nir::objects::entry(Some(key), domain, frozen));
        }
        Ok((!entries.is_empty()).then(|| nir::objects::value(entries)))
    }

    pub(super) fn evaluate_attributes_filtered(
        &mut self,
        retain_demands: bool,
        mut filter: impl FnMut(&hir::DeferredDefinitionAttribute<'_>) -> bool,
    ) -> Result<(Vec<EvaluatedAttribute>, demands::FrozenSuppliers), Error> {
        self.attribute_demands.evaluating = true;
        let requested: Result<Vec<usize>, Error> = (|| {
            let mut requested = Vec::new();
            for (index, attribute) in self.package.definition_attributes.iter().enumerate() {
                if filter(attribute) {
                    self.evaluate_supplier(index)?;
                    requested.push(index);
                }
            }
            Ok(requested)
        })();
        self.attribute_demands.evaluating = false;
        if retain_demands {
            let requested = requested?;
            let attributes = requested
                .into_iter()
                .map(|index| {
                    self.attribute_demands.values[index]
                        .clone()
                        .expect("evaluated supplier")
                })
                .collect();
            let merged = self.attribute_demands.merged.clone();
            Ok((attributes, merged))
        } else {
            let mut demands = std::mem::take(&mut self.attribute_demands);
            let attributes = requested?
                .into_iter()
                .map(|index| demands.values[index].take().expect("evaluated supplier"))
                .collect();
            Ok((attributes, demands.merged))
        }
    }

    fn evaluate_supplier_body(
        &mut self,
        attribute: &hir::DeferredDefinitionAttribute<'_>,
    ) -> Result<EvaluatedAttribute, Error> {
        self.required_steps = self
            .required_steps
            .checked_sub(
                1u64.saturating_add(
                    attribute
                        .configuration_key
                        .as_ref()
                        .map_or(0, |key| key.len() as u64),
                ),
            )
            .ok_or_else(|| error(attribute.span, "attribute inspection budget exhausted"))?;
        let owner = match attribute.target {
            hir::AttributeTarget::Definition(owner) => owner,
            hir::AttributeTarget::Member(id) => id.owner,
        };
        if self.package.item(owner).is_none()
            || self.package.item(attribute.lexical_owner).is_none()
            || attribute.value.hir_id.owner != attribute.lexical_owner
        {
            return Err(error(
                attribute.span,
                "invalid attribute target or lexical owner",
            ));
        }
        if let hir::AttributeTarget::Member(id) = attribute.target {
            let valid = match self.package.node(id) {
                Some(hir::Node::Variant(_)) => true,
                Some(_) => id.local_id.raw() != 0,
                None => false,
            };
            if !valid {
                return Err(error(attribute.span, "missing attribute member target"));
            }
        }
        self.in_formal_declaration(attribute.lexical_owner, |this| {
            // Module scope supplies lexical names without a callable telescope.
            if matches!(
                this.package
                    .item(attribute.lexical_owner)
                    .map(|item| &item.kind),
                Some(ItemKind::Mod(_))
            ) {
                this.signature_owner = None;
            }
            this.context = this.definition_context(attribute.lexical_owner);
            let expected = attribute.configuration_key.is_none().then(|| p(P::Object));
            let (value, ty) = this.required_typed_expression(attribute.value, expected.as_ref())?;
            let value = this.materialize_local_constant(value, ty, attribute.span)?;
            Ok(EvaluatedAttribute {
                target: attribute.target,
                lexical_owner: attribute.lexical_owner,
                source: source(attribute.span),
                configuration_key: attribute.configuration_key.clone(),
                value,
            })
        })
    }
}
