//! Definition-side validation of a checked region in its compacted input frame.
use super::*;

impl Checker<'_, '_> {
    pub(in crate::program) fn check_open_fragment(
        &mut self,
        value: &n::Expr,
        span: Span,
        arithmetic: bool,
    ) -> Result<(), Error> {
        if !self.open_loop_transfers.is_empty() {
            let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
            let before = fuel;
            let checked = (|| {
                for (target, found) in &mut self.open_loop_transfers {
                    if !found.breaks {
                        found.breaks = control::loop_may_complete(value, *target, &mut fuel)?;
                    }
                    if !found.continues {
                        found.continues = control::loop_may_continue(value, *target, &mut fuel)?;
                    }
                }
                Ok::<_, String>(())
            })();
            self.required_steps -= (before - fuel) as u64;
            checked.map_err(|message| error(span, message))?;
        }
        let owner = self.signature_owner.unwrap();
        let (ItemKind::Fn(sig, _) | ItemKind::FnDeclaration(sig)) =
            &self.package.item(owner).unwrap().kind
        else {
            unreachable!()
        };
        let mut staged_locals = Vec::new();
        if self.in_staged_input {
            let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
            let before = fuel;
            let free = nir::free_bindings::collect(value, &mut fuel);
            self.required_steps -= (before - fuel) as u64;
            for binding in free.map_err(|message| error(span, message))? {
                // All inputs of a comptime function are available during its
                // invocation, including ordinary parameters used by defaults.
                // They already belong to the fragment's parameter telescope.
                if sig.modifiers.is_comptime
                    && sig
                        .params
                        .iter()
                        .any(|parameter| local(parameter.hir_id) == binding)
                {
                    continue;
                }
                if self.required_runtime_parameter(binding) {
                    return Err(error(
                        span,
                        "required comptime computation cannot read a runtime parameter",
                    ));
                }
                // The fragment installs these synthetic staged operands in
                // its telescope below. Runtime captures still need evidence
                // of their availability at this particular stage.
                if self.open_staged_locals.contains(&binding)
                    && self.ordinary_behavior_inputs.contains_key(&binding)
                {
                    continue;
                }
                if !self.input_facts.has_identity(&binding) {
                    if self.input_facts.is_staged(&binding) {
                        return Err(error(
                            span,
                            format!(
                                "entry value of staged parameter {binding} is not available after a runtime write or capture"
                            ),
                        ));
                    }
                    let is_closed_staged_const = self.immutable.contains(&binding)
                        && self
                            .generator_data
                            .get(&binding)
                            .is_some_and(Option::is_some);
                    if self.open_staged_locals.contains(&binding) || is_closed_staged_const {
                        let ty = self
                            .locals
                            .get(&binding)
                            .ok_or_else(|| error(span, "staged local has no established domain"))?;
                        staged_locals.push((binding, ty.clone()));
                    } else {
                        return Err(error(
                            span,
                            format!(
                                "required comptime computation cannot read an unstaged local {binding}"
                            ),
                        ));
                    }
                }
            }
        }
        let mut parameters = Vec::new();
        let mut bindings = Vec::new();
        let mut mapping = vec![None; sig.params.len()];
        let domains = self
            .declaration_input_domains(owner)
            .ok_or_else(|| error(span, "definition fragment has no declaration telescope"))?;
        for (slot, (parameter, (sort, domain))) in sig.params.iter().zip(domains).enumerate() {
            // A staged fragment of a runtime function cannot read runtime
            // inputs (checked above), nor store them as synthetic comptime
            // arguments merely because they occur in the enclosing signature.
            if self.in_staged_input && !sig.modifiers.is_comptime && sort == Sort::Runtime {
                continue;
            }
            let domain = domain.cloned().or_else(|| {
                self.definition_refinements
                    .subjects
                    .get(&local(parameter.hir_id))
                    .map(|binder| Term::Rigid {
                        declaration: binder.declaration,
                        sort: binder.sort,
                    })
            });
            if let Some(ty) = domain {
                mapping[slot] = Some((parameters.len(), sort));
                parameters.push(Parameter { sort, ty });
                bindings.push(local(parameter.hir_id));
            }
        }
        // Locally computed staged values supply domains for definition checks.
        // Their actual values belong to the invocation that executes the source.
        for (binding, ty) in staged_locals {
            bindings.push(binding);
            parameters.push(Parameter {
                sort: Sort::ComptimeValue,
                ty,
            });
        }
        // Abstract inline selectors belong only to this definition-side
        // fragment. They are never runtime arguments of the source function.
        for (binding, ty) in &self.ordinary_behavior_inputs {
            if !bindings.contains(binding) {
                bindings.push(*binding);
                parameters.push(Parameter {
                    sort: Sort::ComptimeValue,
                    ty: ty.clone(),
                });
            }
        }
        // The fragment excludes unknown runtime domains. Every remaining type
        // reference must cross the same compaction map, including contracts and
        // operands nested in trait method values or callable signatures.
        for parameter in &mut parameters {
            parameter.ty = parameter
                .ty
                .relocate_slots(&mapping)
                .map_err(|failure| error(span, failure.to_string()))?;
        }
        constants::charge_copy(value, &mut self.required_steps, span)?;
        let mut value = value.clone();
        if self.unsafe_depth > 0 {
            value = n::Expr {
                source: value.source,
                ty: value.ty.clone(),
                kind: K::UnsafeScope(Box::new(value)),
            };
        }
        if !self.in_staged_input {
            if let Some(effects) = &self.effect_environment {
                value = n::Expr {
                    source: value.source,
                    ty: Term::computation(effects.clone(), value.ty.clone()),
                    kind: K::EffectComputation {
                        effects: effects.clone(),
                        body: Box::new(value),
                    },
                };
            }
        }
        let references =
            nir::copy_budget::expression_substitution_parameters(&value, &mut self.required_steps)
                .map_err(|failure| error(span, failure.to_string()))?;
        if references
            .into_iter()
            .any(|(slot, sort)| mapping.get(slot).copied().flatten() != Some((slot, sort)))
        {
            value
                .relocate_slots(&mapping)
                .map_err(|failure| error(span, failure.to_string()))?;
        }
        let requirements = self
            .definition_requirements(owner)
            .iter()
            .chain(&self.definition_refinements.requirements)
            .map(|requirement| {
                required::map_requirement(
                    requirement,
                    &mut |ty| {
                        ty.relocate_slots(&mapping)
                            .map_err(|failure| error(span, failure.to_string()))
                    },
                    span,
                    0,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let capabilities = self
            .capabilities
            .get(&owner)
            .into_iter()
            .flatten()
            .map(|requirement| {
                Ok(n::TraitRequirement {
                    interface: requirement.interface,
                    subject: requirement
                        .subject
                        .relocate_slots(&mapping)
                        .map_err(|failure| error(span, failure.to_string()))?,
                    interface_arguments: requirement
                        .interface_arguments
                        .iter()
                        .map(|ty| {
                            ty.relocate_slots(&mapping)
                                .map_err(|failure| error(span, failure.to_string()))
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let (imports, mut referenced_methods) =
            self.fragment_declarations_and_methods(&value, span)?;
        let mut referenced_traits: BTreeSet<DeclarationId> = BTreeSet::new();
        {
            let mut walk_fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
            let before = walk_fuel;
            let walked = nir::visit::expression(&value, &mut walk_fuel, |node, _| {
                match &node.kind {
                    K::AssociatedValue { interface, .. } => {
                        referenced_traits.insert(interface.declaration);
                    }
                    K::TraitMethod {
                        interface, member, ..
                    } => {
                        referenced_traits.insert(*interface);
                        referenced_methods.insert(*member);
                    }
                    _ => {}
                }
                Ok(())
            });
            self.required_steps = self
                .required_steps
                .saturating_sub((before - walk_fuel) as u64);
            walked.map_err(|failure| error(span, failure.to_string()))?;
        }
        for capability in &capabilities {
            referenced_traits.insert(capability.interface);
        }
        let region = n::DefinitionRegion {
            owner: declaration(self.package, &self.package_identities, owner),
            phase: if self.in_staged_input || sig.modifiers.is_comptime {
                n::FunctionPhase::Comptime
            } else {
                n::FunctionPhase::Runtime
            },
            signature: Term::Function {
                parameters,
                result: Box::new(value.ty.clone()),
            },
            parameters: bindings,
            type_parameters: self
                .definition_refinements
                .subjects
                .values()
                .map(|binder| binder.declaration)
                .chain(self.definition_refinements.tuple_elements.iter().copied())
                .chain(
                    self.definition_refinements
                        .staged_values
                        .iter()
                        .map(|(id, _)| *id),
                )
                .collect(),
            requirements,
            capabilities,
            body: value,
        };
        let normal_forms = self.normal_form_metadata();
        let has_unchecked_trait = referenced_traits
            .iter()
            .any(|decl| self.checked_traits.by_id(*decl).is_none());
        let traits = if referenced_methods.is_empty() && !has_unchecked_trait {
            self.base_required_traits()
        } else {
            let mut traits =
                Vec::with_capacity(self.checked_traits.len() + referenced_traits.len());
            let mut included_traits = BTreeSet::new();
            for interface in self.checked_traits.iter() {
                included_traits.insert(interface.declaration);
                let mut methods = Vec::new();
                for method in &interface.methods {
                    if referenced_methods.contains(&method.declaration) {
                        methods.push(method.clone());
                    }
                }
                traits.push(n::Trait {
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
                    methods,
                });
            }
            let mut pending_traits: Vec<DeclarationId> = referenced_traits
                .into_iter()
                .filter(|decl| !included_traits.contains(decl))
                .collect();
            while let Some(decl) = pending_traits.pop() {
                if !included_traits.insert(decl) {
                    continue;
                }
                if let Some(contract) =
                    self.declaration_trait_contract(decl, &referenced_methods, span)?
                {
                    for parent in &contract.parents {
                        if !included_traits.contains(&parent.declaration) {
                            pending_traits.push(parent.declaration);
                        }
                    }
                    traits.push(contract);
                }
            }
            nir::SharedVec::from_vec(traits)
        };
        let mut keep_param_decls = BTreeSet::new();
        let mut extra_param_owners = BTreeSet::new();
        keep_param_decls.insert(region.owner);
        keep_param_decls.extend(imports.keys().copied());
        for nf in &normal_forms {
            keep_param_decls.insert(nf.declaration);
        }
        if !referenced_methods.is_empty() {
            for t in &traits {
                for m in &t.methods {
                    keep_param_decls.insert(m.declaration);
                    if let Some(default_id) = m.default {
                        keep_param_decls.insert(default_id);
                    }
                }
            }
        }
        for &tp in &region.type_parameters {
            if let Some(&owner) = self.parameter_domain_owners.get(&tp) {
                extra_param_owners.insert(owner);
            }
        }
        let mut function_parameters =
            self.function_parameter_metadata_for(&keep_param_decls, &extra_param_owners);
        if !self.definition_refinements.staged_values.is_empty() {
            let entry = if let Some(entry) = function_parameters
                .iter_mut()
                .find(|entry| entry.declaration == region.owner)
            {
                entry
            } else {
                function_parameters.push(nir::function_parameters::Declaration {
                    declaration: region.owner,
                    parameters: Vec::new(),
                    domains: Vec::new(),
                });
                function_parameters.last_mut().unwrap()
            };
            for (id, domain) in &self.definition_refinements.staged_values {
                if !entry.parameters.contains(id) {
                    entry.parameters.push(*id);
                    entry.domains.push(domain.clone());
                }
            }
        }
        let mut safety_contracts = self.safety_contracts.clone();
        for &id in std::iter::once(&region.owner).chain(imports.keys()) {
            if self
                .source_declarations
                .owner(id)
                .is_some_and(|owner| self.is_spec_function(owner))
            {
                safety_contracts.levels.insert(id, n::SafetyLevel::Spec);
            }
        }
        let package = n::Package {
            target: self.target,
            normal_forms,
            function_parameters: function_parameters.into(),
            structs: self.structs.values_snapshot(),
            newtypes: self.newtypes.values_snapshot(),
            alias_contracts: self.alias_contracts.values_snapshot(),
            enums: self.enums.values_snapshot(),
            traits,
            safety_contracts,
            ..Default::default()
        };
        if arithmetic {
            let jobs = self
                .incremental_jobs
                .unwrap_or_else(crate::verification::flow::default_verification_jobs);
            crate::verification::flow::validate_definition_region_with_declarations_with_jobs(
                &package, &imports, &region, jobs,
            )
            .map_err(|mut failure| {
                failure.source = failure
                    .source
                    .original(&self.expansion_sources)
                    .unwrap_or(failure.source);
                error(span, failure.to_string())
            })
        } else {
            nir::phases::inspect_definition_region_with_declarations(&package, &imports, &region)
                .map(|_| ())
                .map_err(|failure| error(span, failure.message))
        }
    }

    fn fragment_declarations_and_methods(
        &mut self,
        root: &n::Expr,
        span: Span,
    ) -> Result<
        (
            nir::callable_source::RegionDeclarations,
            BTreeSet<DeclarationId>,
        ),
        Error,
    > {
        let mut imports = nir::callable_source::RegionDeclarations::new();
        let mut referenced_methods = BTreeSet::new();
        let mut pending_callables = Vec::new();
        let mut pending_methods = Vec::new();
        let mut seen_callables = BTreeSet::new();

        let enqueue_deps = |this: &Self,
                            deps: BTreeSet<required::Dependency>,
                            referenced_methods: &mut BTreeSet<DeclarationId>,
                            pending_methods: &mut Vec<DeclarationId>,
                            pending_callables: &mut Vec<DeclarationId>| {
            for dep in deps {
                match dep {
                    required::Dependency::InterfaceMember(required::Member::Method(member)) => {
                        if referenced_methods.insert(member) {
                            pending_methods.push(member);
                        }
                    }
                    required::Dependency::Callable(id) => {
                        if this.checked_traits.method(id).is_some() {
                            if referenced_methods.insert(id) {
                                pending_methods.push(id);
                            }
                        } else {
                            pending_callables.push(id);
                        }
                    }
                    _ => {}
                }
            }
        };

        let root_deps = required::Discovery::Declarations
            .references(root, &mut self.required_steps)
            .map_err(|failure| error(span, failure.to_string()))?;
        enqueue_deps(
            self,
            root_deps,
            &mut referenced_methods,
            &mut pending_methods,
            &mut pending_callables,
        );

        while !pending_methods.is_empty() || !pending_callables.is_empty() {
            while let Some(member_id) = pending_methods.pop() {
                let Some((_, method)) = self.checked_traits.method(member_id) else {
                    continue;
                };
                let contract_exprs: Vec<n::Expr> = method
                    .program
                    .preconditions
                    .iter()
                    .chain(&method.program.postconditions)
                    .chain(
                        method
                            .program
                            .outcomes
                            .iter()
                            .flat_map(|outcomes| outcomes.expressions()),
                    )
                    .chain(
                        method
                            .program
                            .result_reachability
                            .iter()
                            .map(|target| &target.view),
                    )
                    .cloned()
                    .collect();
                for expr in &contract_exprs {
                    let deps = required::Discovery::Declarations
                        .references(expr, &mut self.required_steps)
                        .map_err(|failure| error(span, failure.to_string()))?;
                    enqueue_deps(
                        self,
                        deps,
                        &mut referenced_methods,
                        &mut pending_methods,
                        &mut pending_callables,
                    );
                }
            }
            while let Some(id) = pending_callables.pop() {
                if !seen_callables.insert(id) {
                    continue;
                }
                let declaration = if let Some(declaration) =
                    self.generated_functions.declaration(id)
                {
                    let before = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                    let mut fuel = before;
                    let copy = nir::copy_budget::clone_function_declaration(declaration, &mut fuel);
                    self.required_steps -= (before - fuel) as u64;
                    copy.map_err(|_| error(span, "region declaration snapshot budget exhausted"))?
                } else {
                    let Some(owner) = self.source_declarations.owner(id) else {
                        continue;
                    };
                    self.ensure_signature(owner, span)?;
                    let Some(ItemKind::Fn(sig, _)) =
                        self.package.item(owner).map(|item| &item.kind)
                    else {
                        continue;
                    };
                    if sig.modifiers.is_normal_form_head {
                        continue;
                    }
                    self.ensure_contract(owner, span)?;
                    let Some(signature) =
                        self.declared_signature(owner).map(|sig| sig.into_owned())
                    else {
                        continue;
                    };
                    self.check_source_interface(owner, signature, span)?
                };
                for contract in declaration
                    .preconditions
                    .iter()
                    .chain(&declaration.postconditions)
                    .chain(
                        declaration
                            .outcomes
                            .iter()
                            .flat_map(|outcomes| outcomes.expressions()),
                    )
                    .chain(
                        declaration
                            .result_reachability
                            .iter()
                            .map(|target| &target.view),
                    )
                    .chain(declaration.defaults.iter().map(|(_, expr)| expr))
                {
                    let deps = required::Discovery::Declarations
                        .references(contract, &mut self.required_steps)
                        .map_err(|failure| error(span, failure.to_string()))?;
                    enqueue_deps(
                        self,
                        deps,
                        &mut referenced_methods,
                        &mut pending_methods,
                        &mut pending_callables,
                    );
                }
                imports.insert(id, declaration);
            }
        }
        Ok((imports, referenced_methods))
    }
}
