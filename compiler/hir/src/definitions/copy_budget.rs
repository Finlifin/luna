//! Meter the owned data cloned for an isolated publication candidate.
use super::{Definition, DefinitionBatch, Error};
use crate::{DeferredDefinitionAttribute, Package};

fn charge(fuel: &mut usize, count: usize) -> Result<(), Error> {
    *fuel = fuel.checked_sub(count).ok_or(Error {
        kind: "budget exhausted",
        owner: None,
    })?;
    Ok(())
}

fn attributes(values: &[DeferredDefinitionAttribute<'_>], fuel: &mut usize) -> Result<(), Error> {
    charge(fuel, values.len())?;
    for value in values {
        let DeferredDefinitionAttribute {
            target: _,
            lexical_owner: _,
            expression,
            value: _,
            configuration_key,
            span: _,
        } = value;
        charge(fuel, expression.len())?;
        if let Some(key) = configuration_key {
            charge(fuel, key.len())?;
        }
    }
    Ok(())
}

impl DefinitionBatch<'_, '_> {
    pub(super) fn charge_candidate_copy(&self, fuel: &mut usize) -> Result<(), Error> {
        charge_package(self.package, fuel)?;
        // Bodies, arena nodes and Arc candidate slices only copy references.
        charge(fuel, self.definitions.len())?;
        for definition in self.definitions.iter().flatten() {
            let Definition {
                info,
                identity: _,
                lexical_parent: _,
            } = definition;
            charge(fuel, info.nodes.len())?;
        }
        charge(fuel, self.bodies.len())?;
        charge(fuel, self.body_slots.capacity())?;
        charge(fuel, self.resolution.len())?;
        charge(fuel, self.staged_parameters.len())?;
        attributes(&self.attributes, fuel)?;
        Ok(())
    }
}

pub(super) fn charge_package(package: &Package<'_>, fuel: &mut usize) -> Result<(), Error> {
    // Exhaustive destructuring makes new package tables require an explicit
    // copying decision here. HashMap clone retains allocated bucket storage;
    // Vec clone copies its logical elements, including sparse index slots.
    let Package {
        owners,
        bodies,
        root_mod: _,
        pending_semantics,
        definition_attributes,
        member_projections,
        source_origins,
        deferred_member_projections,
        member_access,
        trait_sources,
        definitions,
        owner_definitions,
        clause_definitions,
        next_definition_index: _,
        lexical_parents,
        derive_visible_strategies,
        staged_parameter_definitions,
        function_template_bodies,
        function_template_applications,
        function_template_origins,
        match_arm_imports,
        quote_fn_arms,
        pattern_fn_arms,
        lexical_call_locals,
        named_impls,
        named_derives,
        public_owners,
        private_owners,
        field_visibilities,
        newtype_pub_repr_owners,
        owner_modules,
        module_parents,
        package_root_modules,
        pattern_fn_arm_modules,
        statement_labels,
        owner_where_uses: _,
        upstream_owner_end: _,
    } = package;
    charge(fuel, pattern_fn_arms.len())?;
    for strategies in derive_visible_strategies.values() {
        charge(fuel, strategies.len().saturating_add(1))?;
    }
    charge(fuel, 1)?;
    charge(fuel, owners.len())?;
    for (_, owner) in owners.iter_enumerated() {
        if let Some(owner) = owner {
            charge(fuel, owner.nodes.len())?;
        }
    }
    charge(fuel, bodies.capacity())?;
    charge(fuel, pending_semantics.len())?;
    for (_, text) in pending_semantics {
        charge(fuel, text.len())?;
    }
    attributes(definition_attributes, fuel)?;
    for body in function_template_bodies.values() {
        charge(fuel, body.ports.len())?;
    }
    for application in function_template_applications.values() {
        charge(fuel, application.clauses.len())?;
    }
    for count in [
        member_projections.capacity(),
        source_origins.capacity(),
        deferred_member_projections.capacity(),
        member_access.capacity(),
        trait_sources.capacity(),
        definitions.capacity(),
        owner_definitions.capacity(),
        clause_definitions.capacity(),
        lexical_parents.capacity(),
        staged_parameter_definitions.capacity(),
        function_template_bodies.capacity(),
        function_template_applications.capacity(),
        function_template_origins.len(),
        match_arm_imports.len(),
        quote_fn_arms.len(),
        lexical_call_locals.len(),
        named_impls.capacity(),
        named_derives.capacity(),
        public_owners.capacity(),
        private_owners.capacity(),
        field_visibilities.len(),
        newtype_pub_repr_owners.capacity(),
        owner_modules.capacity(),
        module_parents.capacity(),
        package_root_modules.capacity(),
        pattern_fn_arm_modules.capacity(),
        statement_labels.len(),
    ] {
        charge(fuel, count)?;
    }
    Ok(())
}
