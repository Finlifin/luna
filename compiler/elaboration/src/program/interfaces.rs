//! Source declaration contracts. Runtime method bodies use the ordinary checker;
//! required declarations never enter its callable-body table.
use super::*;
use crate::ptc::{Budget, Formula, Outcome};

mod associated;

pub(super) use associated::associated_source;

mod contracts;

pub(super) use contracts::CheckedTraits;

mod call_types;
mod declarations;
mod discovery;
mod early_inherent;
mod parents;
mod phase_associated;
mod phase_contributions;
mod program_contracts;
mod receiver_source;
mod signatures;
mod values;

/// A generic method call retains its selected interface until inference
/// completes the arguments belonging to the member itself.
pub(super) struct SelectedMethod {
    pub(super) interface: DeclarationId,
    pub(super) interface_arguments: Vec<Term>,
    pub(super) member: DeclarationId,
    pub(super) subject: Term,
}

impl SelectedMethod {
    pub(super) fn callee(
        self,
        checker: &Checker<'_, '_>,
        owner: OwnerId,
        arguments: &[Term],
        span: Span,
    ) -> Result<n::Expr, Error> {
        let inherited = 1 + self.interface_arguments.len();
        let signature = checker
            .declared_signature(owner)
            .ok_or_else(|| error(span, "missing trait method signature"))?;
        let signature = checker.instantiate_input_types(
            &signature,
            &checker.type_parameters[&owner],
            arguments,
            span,
        )?;
        Ok(n::Expr {
            source: source(span),
            ty: checker.callable_type(owner, signature),
            kind: K::TraitMethod {
                interface: self.interface,
                interface_arguments: self.interface_arguments,
                member: self.member,
                subject: self.subject,
                method_arguments: arguments[inherited..].to_vec(),
            },
        })
    }
}

/// The result domain is known when the implementation is admitted. Closed
/// data can be formed by this owner without linking code into its consumer.
#[derive(Clone, Debug)]
pub(super) struct AssociatedRecipe {
    pub(super) owner: OwnerId,
    pub(super) parameters: Vec<DeclarationId>,
    pub(super) arguments: Vec<Term>,
    pub(super) independent_data: bool,
}

// Associated reads in program contracts need the complete implementation world.
// Retain their exact declaration context without assuming the obligation itself.
pub(super) struct PendingProjection {
    requirement: n::TraitRequirement,
    assumptions: Vec<n::TraitRequirement>,
    context: crate::ptc::Context,
    span: Span,
}

impl Checker<'_, '_> {
    pub(super) fn is_contradictory_unselected_inline(&self) -> bool {
        self.in_unselected_inline
            && matches!(
                self.context.prove(
                    crate::ptc::Formula::Not(Box::new(crate::ptc::Formula::equal(
                        p(P::Bool),
                        p(P::Bool),
                    ))),
                    Budget::default(),
                ),
                crate::ptc::Outcome::Entailed(_)
            )
    }

    // Member selection can use the declared subject without proving a storage
    // shape. Unknown structural evidence is not evidence of a different type;
    // the implementation resolver must still prove its own applicability.
    pub(super) fn method_subject_view(&self, ty: &Term, span: Span) -> Result<Term, Error> {
        let query_ctx = if self.is_contradictory_unselected_inline() {
            &self.declared_theory
        } else {
            &self.context
        };
        if let Term::FieldType { subject, field } = ty
            && let Term::Symbol(name) = field.as_ref()
            && let Some(resolved) = query_ctx.resolve_struct_field_type(subject, name.as_ref())
        {
            return self.method_subject_view(&resolved, span);
        }
        if self.bound_tuple_elements(ty).is_some()
            || !matches!(
                ty,
                Term::Bound { .. }
                    | Term::AssociatedType { .. }
                    | Term::Rigid { .. }
                    | Term::NormalForm { .. }
                    | Term::FieldType { .. }
                    | Term::VariantFieldType { .. }
                    | Term::TupleAppend { .. }
                    | Term::Hole { .. }
            )
        {
            return Ok(ty.clone());
        }
        match query_ctx
            .structural_view_with_heads_metered(ty, Budget::default(), |head| {
                Some(head) == self.protocols.tuple
            })
            .0
        {
            Ok(view) => Ok(view.map(|(ty, _)| ty).unwrap_or_else(|| ty.clone())),
            Err(crate::ptc::UnknownReason::UnvalidatedModel) => Ok(ty.clone()),
            Err(reason) => Err(error(
                span,
                format!(
                    "method subject view remains unresolved for `{}`: {}",
                    self.fmt_term(ty),
                    Self::fmt_unknown_reason(&reason)
                ),
            )
            .with_code(codes::METHOD_RESOLUTION)),
        }
    }

    fn defer_contract_projection(
        &mut self,
        requirement: n::TraitRequirement,
        span: Span,
    ) -> Result<bool, Error> {
        if !self.checking_method_contract || self.interfaces_ready {
            return Ok(false);
        }
        self.required_steps = self
            .required_steps
            .checked_sub(1)
            .ok_or_else(|| error(span, "program contract projection budget exhausted"))?;
        self.pending_contract_projections.push(PendingProjection {
            requirement,
            assumptions: self.capability_assumptions(),
            context: self.context.clone(),
            span,
        });
        Ok(true)
    }

    fn method_contract(
        &mut self,
        owner: OwnerId,
        container: OwnerId,
        premise_traits: Option<&[n::Trait]>,
    ) -> Result<n::MethodContract, Error> {
        self.validate_comptime_receiver(owner)?;
        let item = self.package.item(owner).unwrap();
        let (signature, default) = match &item.kind {
            ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) => (
                sig,
                Some(declaration(self.package, &self.package_identities, owner)),
            ),
            ItemKind::FnDeclaration(sig) => (sig, None),
            _ => {
                return Err(error(
                    item.span,
                    "this declaration kind is not yet supported as an interface member",
                ));
            }
        };
        let saved_owner = self.signature_owner.replace(owner);
        let mut context = self.definition_context(owner);
        // The enclosing declaration is already admitted, but its checked trait
        // descriptor is not published while member contracts are constructed.
        // Make its type premises available now, without importing program facts
        // or turning them into requirements local to the method.
        for requirement in self.requirements.get(&container).into_iter().flatten() {
            context.assume(Formula::from_predicate(requirement));
        }
        if let Some(traits) = premise_traits {
            let identity = declaration(self.package, &self.package_identities, container);
            let interface = traits
                .iter()
                .find(|interface| interface.declaration == identity)
                .ok_or_else(|| error(item.span, "enclosing trait premises are unavailable"))?;
            let assumption = n::TraitRequirement {
                subject: Term::Rigid {
                    declaration: interface.self_parameter,
                    sort: Sort::Type,
                },
                interface: identity,
                interface_arguments: interface
                    .type_parameters
                    .iter()
                    .map(|parameter| Term::Rigid {
                        declaration: *parameter,
                        sort: self
                            .trait_input_domain(*parameter)
                            .as_ref()
                            .map_or(Sort::Type, Sort::of_comptime_domain),
                    })
                    .collect(),
            };
            // Forward only subject guarantees from already-declared parent
            // capabilities. Parameter-only requirements still need independent
            // formation evidence; they cannot bootstrap their own admission.
            for requirement in crate::capabilities::subject_requirements_with_layouts(
                traits,
                &[assumption],
                Budget::default(),
                self.implementation_index.parameter_domains(),
                Some(self.implementation_index.nominal_layouts()),
            ) {
                context.assume(Formula::from_predicate(&requirement));
            }
        }
        let saved_context = std::mem::replace(&mut self.context, context);
        let saved_locals = std::mem::take(&mut self.locals);
        let mut code_signature = None;
        let saved_contract_mode = std::mem::replace(&mut self.checking_method_contract, true);
        let program = (|| {
            if self.is_pattern_generator(owner) {
                let (signature, program) = self.pattern_method_contract(owner, item.span)?;
                code_signature = Some(nir::code_interfaces::MethodSignature::PatternGenerator(
                    signature,
                ));
                return Ok(program);
            }
            if self.is_code_generator(owner) {
                let (signature, program) = self.code_method_contract(owner, item.span)?;
                code_signature = Some(nir::code_interfaces::MethodSignature::Generator(signature));
                return Ok(program);
            }
            if self.is_data_consumer(owner) {
                let (signature, program) = self.data_method_contract(owner, item.span)?;
                code_signature = Some(nir::code_interfaces::MethodSignature::DataConsumer(
                    signature,
                ));
                return Ok(program);
            }
            // Ordinary trait and impl method program contracts (including
            // `outcomes`, `&r T`, and `requires`/`ensures` that may invoke
            // `AsCell` or `spec fn` views) require `checked_implementations`
            // and `implementation_index` to be populated. Impl methods build
            // their contracts in `function_bodies`; trait methods are completed
            // immediately after `interfaces_ready` in
            // `complete_trait_program_contracts_in_range`.
            Ok::<_, Error>(nir::contracts::ProgramContract::default())
        })();
        self.checking_method_contract = saved_contract_mode;
        self.signature_owner = saved_owner;
        self.context = saved_context;
        self.locals = saved_locals;
        let program = program?;
        let decl_id = declaration(self.package, &self.package_identities, owner);
        self.record_contract_boundary(owner, decl_id);
        Ok(n::MethodContract {
            source: source(item.span),
            phase: self.member_phases.get(&owner).copied().unwrap_or_default(),
            is_quote: signature.modifiers.is_quote,
            is_optional: false,
            pure: signature.modifiers.is_pure,
            is_unsafe: signature.modifiers.is_unsafe,
            is_spec: signature.modifiers.is_spec,
            type_arguments: vec![],
            type_parameters: signature
                .clause_params
                .iter()
                .filter_map(|parameter| {
                    parameter.definition.map(|id| DeclarationId {
                        package: semantic_package(&self.package_identities, id.pkg),
                        local: id.index,
                    })
                })
                .collect(),
            capabilities: self.capabilities[&owner].clone(),
            program,
            parameter_bindings: signature.params.iter().map(|p| local(p.hir_id)).collect(),
            declaration: decl_id,
            by_reference_receiver: signature
                .params
                .first()
                .is_some_and(|p| matches!(p.ty.kind, TyParamKind::Itself { is_ref: true })),
            by_value_receiver: signature
                .params
                .first()
                .is_some_and(|p| matches!(p.ty.kind, TyParamKind::Itself { is_ref: false })),
            name: item.ident.name.to_string(),
            signature: if let Some(signature) = code_signature {
                signature
            } else {
                self.callable_type(
                    owner,
                    self.declared_signature(owner)
                        .ok_or_else(|| {
                            error(item.span, "method contract requires a function signature")
                        })?
                        .into_owned(),
                )
                .into()
            },
            requirements: self.requirements[&owner].clone(),
            default,
        })
    }

    /// Elaborate `preconditions`, `postconditions`, `outcomes`, and
    /// `result_reachability` on trait method contracts once
    /// `checked_traits`, `checked_implementations`, and `implementation_index`
    /// are populated so trait contracts may use `AsCell` and `spec fn` views.
    pub(super) fn complete_trait_program_contracts_in_range(
        &mut self,
        range: world_cache::OwnerRange,
    ) -> Result<(), Error> {
        let mut work: Vec<(DeclarationId, OwnerId, OwnerId)> = Vec::new();
        for interface in self.checked_traits.iter() {
            let Some(container) = self.source_declarations.owner(interface.declaration) else {
                continue;
            };
            if !range.contains(container) {
                continue;
            }
            for method in &interface.methods {
                let Some(owner) = self.source_declarations.owner(method.declaration) else {
                    continue;
                };
                if self.is_pattern_generator(owner)
                    || self.is_code_generator(owner)
                    || self.is_data_consumer(owner)
                {
                    continue;
                }
                let has_contract = self
                    .program_requirements
                    .get(&owner)
                    .is_some_and(|v| !v.is_empty())
                    || self
                        .program_postconditions
                        .get(&owner)
                        .is_some_and(|v| !v.is_empty())
                    || self.program_outcomes.contains_key(&owner)
                    || self.package.item(owner).is_some_and(|item| {
                        let sig = match &item.kind {
                            ItemKind::Fn(s, _)
                            | ItemKind::Case(s, _)
                            | ItemKind::FnDeclaration(s) => Some(s),
                            _ => None,
                        };
                        sig.and_then(|s| s.return_ty).is_some_and(|ret| {
                            !memory_specs::extract_reachability_targets(ret).is_empty()
                        })
                    });
                if has_contract {
                    work.push((method.declaration, owner, container));
                }
            }
        }
        if work.is_empty() {
            return Ok(());
        }
        let mut completed: Vec<(DeclarationId, nir::contracts::ProgramContract)> =
            Vec::with_capacity(work.len());
        for (method_decl, owner, container) in work {
            let item = self
                .package
                .item(owner)
                .ok_or_else(|| error(Span::default(), "missing trait method item"))?;
            let signature = match &item.kind {
                ItemKind::Fn(s, _) | ItemKind::Case(s, _) | ItemKind::FnDeclaration(s) => s.clone(),
                _ => continue,
            };
            let saved_owner = self.signature_owner.replace(owner);
            let mut context = self.nominal_context();
            for requirement in self.requirements.get(&owner).into_iter().flatten() {
                context.assume(Formula::from_predicate(requirement));
            }
            for requirement in self.requirements.get(&container).into_iter().flatten() {
                context.assume(Formula::from_predicate(requirement));
            }
            let trait_decl = declaration(self.package, &self.package_identities, container);
            if let Some(interface) = self.checked_traits.by_id(trait_decl) {
                let assumption = n::TraitRequirement {
                    subject: Term::Rigid {
                        declaration: interface.self_parameter,
                        sort: Sort::Type,
                    },
                    interface: trait_decl,
                    interface_arguments: interface
                        .type_parameters
                        .iter()
                        .map(|parameter| Term::Rigid {
                            declaration: *parameter,
                            sort: self
                                .trait_input_domain(*parameter)
                                .as_ref()
                                .map_or(Sort::Type, Sort::of_comptime_domain),
                        })
                        .collect(),
                };
                for requirement in crate::capabilities::subject_requirements_with_layouts(
                    &self.checked_traits,
                    &[assumption],
                    Budget::default(),
                    self.implementation_index.parameter_domains(),
                    Some(self.implementation_index.nominal_layouts()),
                ) {
                    context.assume(Formula::from_predicate(&requirement));
                }
            }
            let saved_context = std::mem::replace(&mut self.context, context);
            let saved_locals = std::mem::take(&mut self.locals);
            let saved_contract_mode = std::mem::replace(&mut self.checking_method_contract, true);
            let program = (|| {
                let ty = self
                    .declared_signature(owner)
                    .ok_or_else(|| {
                        error(item.span, "method contract requires a function signature")
                    })?
                    .into_owned();
                let Term::Function { parameters, result } = ty else {
                    unreachable!()
                };
                for (parameter, ty) in signature.params.iter().zip(&parameters) {
                    self.locals.insert(local(parameter.hir_id), ty.ty.clone());
                }
                let preconditions = self.program_preconditions(owner)?;
                let result_binding = signature.return_binding.map(local);
                let (postconditions, entry_snapshots) =
                    self.program_postconditions(owner, result_binding, &result)?;
                let outcomes = self.program_outcomes(owner)?;
                let result_reachability =
                    self.elaborate_reachability_targets(signature.return_ty)?;
                Ok::<_, Error>(nir::contracts::ProgramContract {
                    preconditions,
                    postconditions,
                    outcomes,
                    result_reachability,
                    result_binding,
                    entry_snapshots,
                })
            })();
            self.checking_method_contract = saved_contract_mode;
            self.signature_owner = saved_owner;
            self.context = saved_context;
            self.locals = saved_locals;
            completed.push((method_decl, program?));
        }
        let traits = std::sync::Arc::make_mut(&mut self.checked_traits);
        for (method_decl, program) in completed {
            if let Some(method) = traits.method_mut(method_decl) {
                method.program = program;
            }
        }
        Ok(())
    }

    /// Construct a declaration-level `n::Trait` contract for an interface whose
    /// full body/implementation pass (`check_interfaces_in_range`) has not yet
    /// run. Used during signature checking when dependent signatures reference
    /// associated constants (`K::AssociatedValue`) or sibling trait methods
    /// (`K::TraitMethod`) declared in the same package.
    pub(in crate::program) fn declaration_trait_contract(
        &mut self,
        decl: DeclarationId,
        needed_methods: &BTreeSet<DeclarationId>,
        span: Span,
    ) -> Result<Option<n::Trait>, Error> {
        if let Some(existing) = self.checked_traits.by_id(decl) {
            let methods = if needed_methods.is_empty() {
                Vec::new()
            } else {
                existing
                    .methods
                    .iter()
                    .filter(|m| needed_methods.contains(&m.declaration))
                    .cloned()
                    .collect()
            };
            return Ok(Some(n::Trait {
                declaration: existing.declaration,
                name: existing.name.clone(),
                comptime_only: existing.comptime_only,
                self_parameter: existing.self_parameter,
                type_parameters: existing.type_parameters.clone(),
                parameter_types: existing.parameter_types.clone(),
                parents: existing.parents.clone(),
                requirements: existing.requirements.clone(),
                capabilities: existing.capabilities.clone(),
                associated: existing.associated.clone(),
                methods,
            }));
        }
        let Some(owner) = self.associated_owner(decl) else {
            return Ok(None);
        };
        let item = self.package.item(owner).unwrap();
        let ItemKind::Trait(def) = &item.kind else {
            return Ok(None);
        };
        let def_items = def.items.clone();
        let super_traits = def.super_traits;
        let comptime_only = def.comptime_only;
        let name = item.ident.name.to_string();

        let saved_owner = self.signature_owner;
        let def_ctx = self.definition_context(owner);
        let saved_context = std::mem::replace(&mut self.context, def_ctx);
        self.signature_owner = Some(owner);
        let parents = super_traits
            .map(|expr| self.parent_interfaces(expr))
            .transpose();
        self.signature_owner = saved_owner;
        self.context = saved_context;
        let parents: Vec<_> = parents?
            .unwrap_or_default()
            .into_iter()
            .map(Into::into)
            .collect();

        let mut associated = Vec::new();
        let mut methods = Vec::new();
        for member in def_items {
            let member_item = self.package.item(member).unwrap();
            match &member_item.kind {
                ItemKind::Associated(_) => {
                    if self.active_associated_signatures.len() < 32
                        && self.active_associated_signatures.insert(member)
                    {
                        let saved_owner = self.signature_owner.replace(owner);
                        let contract = self.associated_contract(member, false);
                        self.signature_owner = saved_owner;
                        self.active_associated_signatures.remove(&member);
                        let mut contract = contract?;
                        if comptime_only {
                            contract.phase = n::TraitPhase::Comptime;
                        }
                        associated.push(contract);
                    }
                }
                ItemKind::Fn(signature, _)
                | ItemKind::Case(signature, _)
                | ItemKind::FnDeclaration(signature) => {
                    let member_decl = declaration(self.package, &self.package_identities, member);
                    if !needed_methods.contains(&member_decl) {
                        continue;
                    }
                    let signature = signature.clone();
                    let member_span = member_item.span;
                    let member_name = member_item.ident.name.to_string();
                    self.ensure_signature(member, span)?;
                    let Some(declared_sig) =
                        self.declared_signature(member).map(|s| s.into_owned())
                    else {
                        continue;
                    };
                    let phase = self.member_phases.get(&member).copied().unwrap_or_else(|| {
                        if comptime_only || signature.modifiers.is_comptime {
                            n::TraitPhase::Comptime
                        } else {
                            n::TraitPhase::Runtime
                        }
                    });
                    methods.push(n::MethodContract {
                        source: source(member_span),
                        phase,
                        is_quote: signature.modifiers.is_quote,
                        is_optional: false,
                        pure: signature.modifiers.is_pure,
                        is_unsafe: signature.modifiers.is_unsafe,
                        is_spec: signature.modifiers.is_spec,
                        type_arguments: vec![],
                        type_parameters: signature
                            .clause_params
                            .iter()
                            .filter_map(|parameter| {
                                parameter.definition.map(|id| DeclarationId {
                                    package: semantic_package(&self.package_identities, id.pkg),
                                    local: id.index,
                                })
                            })
                            .collect(),
                        capabilities: self.capabilities.get(&member).cloned().unwrap_or_default(),
                        program: nir::contracts::ProgramContract::default(),
                        parameter_bindings: signature
                            .params
                            .iter()
                            .map(|p| local(p.hir_id))
                            .collect(),
                        declaration: member_decl,
                        by_reference_receiver: signature.params.first().is_some_and(|p| {
                            matches!(p.ty.kind, TyParamKind::Itself { is_ref: true })
                        }),
                        by_value_receiver: signature.params.first().is_some_and(|p| {
                            matches!(p.ty.kind, TyParamKind::Itself { is_ref: false })
                        }),
                        name: member_name,
                        signature: self.callable_type(member, declared_sig).into(),
                        requirements: self.requirements.get(&member).cloned().unwrap_or_default(),
                        default: None,
                    });
                }
                _ => {}
            }
        }

        Ok(Some(n::Trait {
            comptime_only,
            parameter_types: self
                .trait_parameter_types
                .get(&owner)
                .cloned()
                .unwrap_or_default(),
            associated,
            capabilities: self.capabilities.get(&owner).cloned().unwrap_or_default(),
            requirements: self.requirements.get(&owner).cloned().unwrap_or_default(),
            type_parameters: self
                .type_parameters
                .get(&owner)
                .cloned()
                .unwrap_or_default(),
            declaration: decl,
            parents,
            self_parameter: decl,
            name,
            methods,
        }))
    }

    /// Resolve a bare call to a sibling method declared in the enclosing trait
    /// (or an inherited supertrait) into a `K::TraitMethod` bound to the
    /// enclosing `Self` subject and trait clause arguments.
    pub(in crate::program) fn sibling_trait_method_value(
        &mut self,
        owner: OwnerId,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        let Some(subject) = self.self_types.get(&owner).cloned() else {
            return Ok(None);
        };
        let (ItemKind::Fn(sig, _) | ItemKind::FnDeclaration(sig)) =
            &self.package.item(owner).unwrap().kind
        else {
            return Ok(None);
        };
        if sig.modifiers.is_function_template
            || sig.modifiers.is_normal_form_head
            || !sig.clause_params.is_empty()
        {
            return Ok(None);
        }
        let Some(parent) = self.trait_memberships.get(&owner).and_then(|parents| {
            parents.iter().copied().find(|&candidate| {
                candidate != owner
                    && matches!(
                        self.package.item(candidate).map(|i| &i.kind),
                        Some(ItemKind::Trait(def)) if def.items.contains(&owner)
                    )
            })
        }) else {
            return Ok(None);
        };
        let parent_decl = declaration(self.package, &self.package_identities, parent);
        let arguments: Vec<_> = self.type_parameters[&parent]
            .iter()
            .map(|parameter| Term::Rigid {
                declaration: *parameter,
                sort: self
                    .trait_input_domain(*parameter)
                    .as_ref()
                    .map_or(Sort::Type, Sort::of_comptime_domain),
            })
            .collect();
        let interface_instance = n::InterfaceInstance {
            declaration: parent_decl,
            arguments: arguments.clone(),
        };
        let Some(current) = self
            .signature_owner
            .and_then(|current| self.self_types.get(&current))
            .cloned()
        else {
            return Ok(None);
        };
        let target_subject = if current == subject
            || self
                .symbolic_interface_evidence(&current, &interface_instance)
                .map_err(|failure| error(span, failure.to_string()))?
        {
            current
        } else {
            return Ok(None);
        };
        self.ensure_signature(owner, span)?;
        let declared = self
            .declared_signature(owner)
            .ok_or_else(|| error(span, "sibling trait method requires a function signature"))?
            .into_owned();
        let instantiated = if target_subject == subject {
            declared
        } else {
            let params: Vec<_> = std::iter::once(parent_decl)
                .chain(self.type_parameters[&parent].iter().copied())
                .collect();
            let inputs: Vec<_> = std::iter::once(target_subject.clone())
                .chain(arguments.iter().cloned())
                .collect();
            self.instantiate_input_types(&declared, &params, &inputs, span)?
        };
        let ty = self.callable_type(owner, instantiated);
        Ok(Some(n::Expr {
            ty,
            source: source(span),
            kind: K::TraitMethod {
                interface: parent_decl,
                interface_arguments: arguments,
                member: declaration(self.package, &self.package_identities, owner),
                subject: target_subject,
                method_arguments: vec![],
            },
        }))
    }

    pub(super) fn check_interfaces_in_range(
        &mut self,
        verified_upstream: &BTreeSet<u64>,
        range: world_cache::OwnerRange,
    ) -> Result<Vec<n::Implementation>, Error> {
        let is_suffix = matches!(range, world_cache::OwnerRange::Suffix(_));
        let mut traits: BTreeMap<DeclarationId, n::Trait> = if is_suffix {
            self.checked_traits
                .iter()
                .map(|tr| (tr.declaration, tr.clone()))
                .collect()
        } else {
            BTreeMap::new()
        };
        let mut required_members = BTreeSet::new();
        if is_suffix {
            for tr in traits.values() {
                for method in &tr.methods {
                    if let Some(owner) = self.source_declarations.owner(method.declaration) {
                        required_members.insert(owner);
                    }
                }
                for assoc in &tr.associated {
                    if let Some(owner) = self.source_declarations.owner(assoc.declaration) {
                        required_members.insert(owner);
                    }
                }
            }
        }
        let mut added_any_trait = !is_suffix;
        for (owner, info) in self.package.owners() {
            if !range.contains(owner) || self.comptime_fn_local_owners.contains(&owner) {
                continue;
            }
            let item = info.node.expect_item();
            let ItemKind::Trait(def) = &item.kind else {
                continue;
            };
            added_any_trait = true;
            self.signature_owner = Some(owner);
            let mut names = BTreeSet::new();
            let mut associated = Vec::new();
            for member in &def.items {
                let member_item = self.package.item(*member).unwrap();
                if matches!(
                    member_item.kind,
                    ItemKind::Use(_)
                        | ItemKind::ImplUse(_)
                        | ItemKind::Mod(_)
                        | ItemKind::TypeAlias(..)
                        | ItemKind::Newtype(..)
                        | ItemKind::Const(..)
                ) {
                    continue;
                }
                if !names.insert(member_item.ident.name.to_string()) {
                    return Err(error(item.span, "duplicate trait member"));
                }
                required_members.insert(*member);
                if matches!(member_item.kind, ItemKind::Associated(_)) {
                    associated.push(self.associated_contract(*member, false)?);
                }
            }
            traits.insert(
                declaration(self.package, &self.package_identities, owner),
                n::Trait {
                    comptime_only: def.comptime_only,
                    parameter_types: self
                        .trait_parameter_types
                        .get(&owner)
                        .cloned()
                        .unwrap_or_default(),
                    associated,
                    capabilities: self.capabilities[&owner].clone(),
                    requirements: self.requirements[&owner].clone(),
                    type_parameters: self.type_parameters[&owner].clone(),
                    declaration: declaration(self.package, &self.package_identities, owner),
                    parents: def
                        .super_traits
                        .map(|expr| self.parent_interfaces(expr))
                        .transpose()?
                        .unwrap_or_default()
                        .into_iter()
                        .map(Into::into)
                        .collect(),
                    self_parameter: declaration(self.package, &self.package_identities, owner),
                    name: item.ident.name.to_string(),
                    methods: Vec::new(),
                },
            );
        }
        if added_any_trait {
            self.validate_parent_graph(&traits)?;
            // Build the complete declaration premise graph before checking method
            // program contracts. These method-free headers are only an input to
            // bounded implication; never publish callable contracts with missing
            // preconditions, nor make ordering in the source determine guarantees.
            let premise_traits = traits.values().cloned().collect::<Vec<_>>();
            for (owner, info) in self.package.owners() {
                if !range.contains(owner) || self.comptime_fn_local_owners.contains(&owner) {
                    continue;
                }
                let ItemKind::Trait(def) = &info.node.expect_item().kind else {
                    continue;
                };
                let trait_decl = declaration(self.package, &self.package_identities, owner);
                let is_list_pattern_proto = Some(trait_decl) == self.protocols.list_pattern
                    || Some(trait_decl) == self.protocols.comptime_list_pattern
                    || Some(trait_decl) == self.protocols.list_pattern_endless;
                let mut methods = Vec::new();
                for member in &def.items {
                    if !matches!(
                        self.package.item(*member).unwrap().kind,
                        ItemKind::Associated(_)
                            | ItemKind::Use(_)
                            | ItemKind::ImplUse(_)
                            | ItemKind::Mod(_)
                            | ItemKind::TypeAlias(..)
                            | ItemKind::Newtype(..)
                            | ItemKind::Const(..)
                    ) {
                        let mut contract =
                            self.method_contract(*member, owner, Some(&premise_traits))?;
                        if is_list_pattern_proto
                            && matches!(
                                contract.name.as_str(),
                                "list_pattern_view_rest" | "list_pattern_view_rest_comptime"
                            )
                        {
                            contract.is_optional = true;
                        }
                        methods.push(contract);
                    }
                }
                traits.get_mut(&trait_decl).unwrap().methods = methods;
            }
        }
        for (owner, info) in self.package.owners() {
            if !range.contains(owner) || self.comptime_fn_local_owners.contains(&owner) {
                continue;
            }
            let item = info.node.expect_item();
            if matches!(item.kind, ItemKind::Associated(_)) && !required_members.contains(&owner)
                && !self.self_containers.get(&owner).is_some_and(|parent| matches!(self.package.item(*parent).map(|i| &i.kind), Some(ItemKind::Impl(def)) if def.trait_ref.is_some()))
            {
                return Err(error(item.span,"associated values require an enclosing trait or trait implementation"));
            }
            if matches!(&item.kind, ItemKind::FnDeclaration(sig) if !sig.modifiers.is_quote && !sig.modifiers.is_function_template)
                && !required_members.contains(&owner)
                && !self
                    .package
                    .owner_definition(owner)
                    .is_some_and(|def| self.package.has_pattern_fn_arms(def))
            {
                return Err(error(
                    item.span,
                    "bodyless function requires a trait contract",
                ));
            }
        }
        let upstream_impl_len = if is_suffix {
            self.checked_implementations.len()
        } else {
            0
        };
        let upstream_published_local_len = if is_suffix {
            self.published_local_implementations.len()
        } else {
            0
        };
        let mut implementations: Vec<n::Implementation> = if is_suffix {
            self.checked_implementations.to_vec()
        } else {
            Vec::new()
        };
        let mut method_capability_checks = Vec::new();
        let mut method_signature_checks = Vec::new();
        // Declaration guarantees are available when checking implementation
        // binders, but the implementation being checked is never an assumption.
        let traits = if added_any_trait {
            let checked =
                std::sync::Arc::new(CheckedTraits::new(traits, &mut self.required_steps)?);
            self.checked_traits = checked.clone();
            checked
        } else {
            self.checked_traits.clone()
        };
        let (mut index, mut inherent_index) = if is_suffix {
            (
                std::mem::take(&mut self.implementation_index),
                std::mem::take(&mut self.inherent_index),
            )
        } else {
            let mut idx = crate::implementation::Index::for_builtin_packages(
                self.target,
                self.protocols
                    .builtin_implementation_packages
                    .iter()
                    .copied(),
            );
            for (id, domain) in self.implementation_index.parameter_domains() {
                idx.register_parameter_domain(*id, domain.clone())
                    .map_err(|message| error(Span::default(), message))?;
            }
            let inh = crate::implementation::InherentIndex::for_builtin_packages(
                self.target,
                self.protocols
                    .builtin_implementation_packages
                    .iter()
                    .copied(),
            );
            (idx, inh)
        };
        // Collect and admit every head before elaborating any implementation
        // member. A head is candidate data, not evidence of a complete trait
        // implementation; keep this index private until all checks succeed.
        let mut headers = Vec::new();
        let mut relationships = if is_suffix {
            (*self.implementation_relationships).clone()
        } else {
            BTreeMap::new()
        };
        let mut non_verified_relationships = BTreeSet::new();
        let mut named_implementations: BTreeMap<DeclarationId, NamedImplInfo> = if is_suffix {
            (*self.named_implementations).clone()
        } else {
            BTreeMap::new()
        };
        let mut mounted_named_impls: BTreeMap<DeclarationId, String> = if is_suffix {
            self.mounted_named_impls.clone()
        } else {
            BTreeMap::new()
        };
        struct MountedImplSite {
            name: String,
            mount_mod: u32,
            mount_span: Span,
            enclosing_type: Option<OwnerId>,
        }
        let saved_associated_initializers = self.associated_initializers.clone();
        let outcome = (|| -> Result<
            (
                crate::implementation::Index,
                crate::implementation::InherentIndex,
                Vec<n::Implementation>,
                BTreeMap<DeclarationId, NamedImplInfo>,
                BTreeMap<DeclarationId, String>,
            ),
            Error,
        > {
        let mut mounted_impls: BTreeMap<OwnerId, MountedImplSite> = BTreeMap::new();
        for (mount_owner, info) in self.package.owners() {
            if !range.contains(mount_owner) || self.comptime_fn_local_owners.contains(&mount_owner)
            {
                continue;
            }
            let item = info.node.expect_item();
            let ItemKind::ImplUse(mount) = &item.kind else {
                continue;
            };
            let mount_pkg = semantic_package(&self.package_identities, mount.package);
            let mount_mod = self.package.owner_module(mount_owner);
            for &(target_def, target_span) in &mount.targets {
                let Some(target_owner) = self.package.definition_owner(target_def) else {
                    return Err(error(
                        target_span,
                        "`impl use` target could not be resolved to a named implementation",
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED));
                };
                let Some(target_item) = self.package.item(target_owner) else {
                    return Err(error(
                        target_span,
                        "`impl use` target could not be resolved to a named implementation",
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED));
                };
                let Some(impl_name) = self.package.impl_name(target_owner) else {
                    return Err(error(
                        target_span,
                        "`impl use` requires a named `impl:name` or `derive:name` target",
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED));
                };
                if !matches!(target_item.kind, ItemKind::Impl(_))
                    || self.comptime_fn_local_owners.contains(&target_owner)
                {
                    return Err(error(
                        target_span,
                        "`impl use` requires a named `impl:name` or `derive:name` target",
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED));
                }
                let target_decl = declaration(self.package, &self.package_identities, target_owner);
                if target_decl.package != mount_pkg {
                    return Err(error(
                        target_span,
                        "`impl use` can only mount named implementations from the same package",
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED));
                }
                let impl_name_str = impl_name.as_str().to_string();
                if self.package.is_public(target_owner) {
                    return Err(error(
                        target_span,
                        format!(
                            "cannot mount public named implementation `{impl_name_str}` with `impl use`: remove `pub` so it is exported only with its type or trait"
                        ),
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED));
                }
                if mounted_impls.contains_key(&target_owner)
                    || mounted_named_impls.contains_key(&target_decl)
                {
                    return Err(error(
                        target_span,
                        format!(
                            "named implementation `{impl_name_str}` is already mounted by another `impl use`"
                        ),
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED));
                }
                mounted_impls.insert(
                    target_owner,
                    MountedImplSite {
                        name: impl_name_str,
                        mount_mod,
                        mount_span: target_span,
                        enclosing_type: mount.enclosing_type,
                    },
                );
            }
        }
        for (owner, info) in self.package.owners() {
            if !range.contains(owner) || self.comptime_fn_local_owners.contains(&owner) {
                continue;
            }
            let item = info.node.expect_item();
            self.signature_owner = Some(owner);
            let (subject, instance, members) = match &item.kind {
                ItemKind::Impl(def) => {
                    let subject = self.type_expr(def.self_ty)?;
                    self.self_types
                        .entry(owner)
                        .or_insert_with(|| subject.clone());
                    for member in &def.items {
                        if !matches!(
                            self.package.item(*member).unwrap().kind,
                            ItemKind::Use(_) | ItemKind::ImplUse(_) | ItemKind::Mod(_)
                        ) {
                            self.self_types
                                .entry(*member)
                                .or_insert_with(|| subject.clone());
                        }
                    }
                    let instance = def
                        .trait_ref
                        .map(|expr| self.interface_expr_for(expr, &subject))
                        .transpose()?;
                    if let Some(expected) = def.generation_trait {
                        let expected = self.interface_expr_for(expected, &subject)?;
                        if instance.as_ref().is_none_or(|actual| {
                            actual.declaration != expected.declaration
                                || actual.arguments != expected.arguments
                        }) {
                            return Err(error(
                                def.generation_trait.unwrap().span,
                                "derivation strategy does not match the requested interface instance",
                            ));
                        }
                    }
                    (subject, instance, def.items.clone())
                }
                ItemKind::Struct(_) | ItemKind::Enum(_) => {
                    let nested = match &item.kind {
                        ItemKind::Struct(def) => &def.nested_items,
                        ItemKind::Enum(def) => &def.nested_items,
                        _ => unreachable!(),
                    };
                    let members: Vec<_> = nested
                        .iter()
                        .copied()
                        .filter(|member| {
                            matches!(
                                self.package.item(*member).map(|item| &item.kind),
                                Some(
                                    ItemKind::Fn(..)
                                        | ItemKind::Case(..)
                                        | ItemKind::FnDeclaration(_)
                                )
                            )
                        })
                        .collect();
                    if members.is_empty() {
                        continue;
                    }
                    (self.nominal_self_type(owner), None, members)
                }
                _ => continue,
            };
            let mut parameters = self.type_parameters[&owner].clone();
            parameters.extend(self.nominal_capture_ids(owner));
            let requirements = self.requirements[&owner].clone();
            let interface_arguments = instance
                .as_ref()
                .map(|i| i.arguments.clone())
                .unwrap_or_default();
            let interface = instance.as_ref().map(|i| i.declaration);
            let own = declaration(self.package, &self.package_identities, owner);
            let own_verified = verified_upstream.contains(&own.package);
            if let Some(interface) = interface {
                if !own_verified
                    && matches!(&item.kind, ItemKind::Impl(def) if def.generation_trait.is_some())
                    && (Some(interface) == self.protocols.clone
                        || Some(interface) == self.protocols.default_trait)
                {
                    let has_quote_param = matches!(
                        &item.kind,
                        ItemKind::Impl(def) if def.clause_params.iter().any(|cp| cp.kind.is_quote())
                    ) || parameters.iter().any(|id| {
                        self.trait_input_domain(*id)
                            .is_some_and(|domain| matches!(domain, Term::Lift(_)))
                    }) || {
                        let mut found = false;
                        for term in std::iter::once(&subject).chain(&interface_arguments) {
                            if term_has_open_runtime_quote(term, &mut self.required_steps)
                                .map_err(|msg| error(item.span, msg))?
                            {
                                found = true;
                                break;
                            }
                        }
                        found
                    };
                    if has_quote_param {
                        return Err(error(
                            item.span,
                            "derived Clone or Default implementation requires closed quote arguments and does not accept open runtime quote parameters",
                        ));
                    }
                }
                let contract = &traits[&interface];
                if !own_verified {
                    if contract.comptime_only
                        && !matches!(&item.kind, ItemKind::Impl(def)
                            if def.phase == hir::ImplementationPhase::Comptime)
                    {
                        return Err(error(
                            item.span,
                            "comptime-only trait requires comptime impl",
                        ));
                    }
                    let arguments: Vec<_> = std::iter::once(subject.clone())
                        .chain(interface_arguments.iter().cloned())
                        .collect();
                    let context = self.definition_context(owner);
                    for requirement in &contract.requirements {
                        if !requirement.mentions_rigid(contract.self_parameter) {
                            continue;
                        }
                        let requirement = requirement
                            .instantiate_parameters(
                                &contract
                                    .binders_with_self(&mut 100_000)
                                    .map_err(|e| error(item.span, e))?,
                                &arguments,
                            )
                            .map_err(|e| error(item.span, e.to_string()))?;
                        if !matches!(
                            context.prove(Formula::from_predicate(&requirement), Budget::default()),
                            Outcome::Entailed(_)
                        ) {
                            return Err(error(
                                item.span,
                                "implementation does not establish trait subject requirement",
                            ));
                        }
                    }
                    if !matches!(
                        subject,
                        Term::Nominal { .. }
                            | Term::ErrorResult { .. }
                            | Term::Optional(_)
                            | Term::Primitive(_)
                            | Term::Tuple(_)
                            | Term::Record(_)
                            | Term::Pointer(_)
                            | Term::Lift(_)
                            | Term::Function { .. }
                            | Term::ComptimeFunction(_)
                            | Term::NormalFormFunction(..)
                            | Term::UnsafeFunction(_)
                            | Term::PureFunction(_)
                            | Term::Rigid {
                                sort: Sort::Type,
                                ..
                            }
                    ) && !context.is_builtin_normal_type(&subject)
                    {
                        return Err(error(
                            item.span,
                            "implementation subject eligibility is not established",
                        ));
                    }
                }
                let head = crate::implementation::ImplementationHead {
                    parameter_types: self
                        .trait_parameter_types
                        .get(&owner)
                        .cloned()
                        .unwrap_or_default(),
                    declaration: own,
                    interface: Some(interface),
                    subject: subject.clone(),
                    type_parameters: parameters.clone(),
                    interface_arguments: interface_arguments.clone(),
                    requirements: requirements.clone(),
                };
                if matches!(subject, Term::NormalForm { .. }) {
                    let normal_forms = self.normal_form_metadata();
                    let normal_form_results = self.normal_form_results();
                    index.set_normal_form_metadata(normal_forms.clone());
                    index.set_normal_form_results(normal_form_results.clone());
                    inherent_index.set_normal_form_metadata(normal_forms);
                    inherent_index.set_normal_form_results(normal_form_results);
                }
                let phase = match &item.kind {
                    ItemKind::Impl(def) => def.phase,
                    _ => hir::ImplementationPhase::Runtime,
                };
                let mounted = mounted_impls.get(&owner);
                let named_impl_name = if mounted.is_some() {
                    None
                } else {
                    self.package.impl_name(owner).map(|s| s.as_str().to_string())
                };
                if let Some(impl_name) = named_impl_name {
                    // Named `impl:name` / `derive:name`: package-level orphan
                    // rule only (module restriction relaxed); excluded from
                    // global `ImplSlot` / `BlanketList` and global coherence.
                    index
                        .insert_named_phase(impl_name, head, phase, Budget::default())
                        .map_err(|e| {
                            error(
                                item.span,
                                format!(
                                    "named implementation admission failed: {}",
                                    self.fmt_impl_error(&e)
                                ),
                            )
                            .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                        })?;
                } else {
                    // Anonymous `impl Trait for T` / `derive Trait for T`, or
                    // package-private `impl:name` / `derive:name` canonically
                    // mounted via `impl use`: module-subtree orphan rule
                    // checked at the impl or mount site, preserving Wave 0
                    // built-in package exemption on builtin types.
                    let is_builtin_subject = index.is_builtin_subject_term(&subject);
                    let diag_span = mounted.map_or(item.span, |m| m.mount_span);
                    let relationship = index
                        .insert_phase(head, phase, Budget::default())
                        .map_err(|e| {
                            error(
                                diag_span,
                                format!(
                                    "implementation admission failed: {}",
                                    self.fmt_impl_error(&e)
                                ),
                            )
                            .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                        })?;
                    if !own_verified {
                        non_verified_relationships.insert(relationship);
                        let locality_mod = mounted.map_or_else(
                            || self.package.owner_module(owner),
                            |m| m.mount_mod,
                        );
                        self.check_anonymous_trait_impl_module_locality_in_module(
                            locality_mod,
                            own,
                            interface,
                            &subject,
                            &interface_arguments,
                            is_builtin_subject,
                            diag_span,
                        )?;
                        if let Some(enclosing_type) = mounted.and_then(|m| m.enclosing_type) {
                            self.check_mounted_trait_impl_enclosing_type(
                                enclosing_type,
                                own,
                                &subject,
                                &interface_arguments,
                                diag_span,
                            )?;
                        }
                    }
                    relationships.insert(own, relationship);
                }
            } else {
                if matches!(subject, Term::NormalForm { .. }) {
                    let normal_forms = self.normal_form_metadata();
                    let normal_form_results = self.normal_form_results();
                    index.set_normal_form_metadata(normal_forms.clone());
                    index.set_normal_form_results(normal_form_results.clone());
                    inherent_index.set_normal_form_metadata(normal_forms);
                    inherent_index.set_normal_form_results(normal_form_results);
                }
                if !own_verified {
                    inherent_index
                        .check_ownership(&subject, own.package)
                        .map_err(|e| {
                            error(
                                item.span,
                                format!(
                                    "inherent implementation admission failed: {}",
                                    self.fmt_impl_error(&e)
                                ),
                            )
                            .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                        })?;
                }
                let mounted = mounted_impls.get(&owner);
                let named_impl_name = if mounted.is_some() {
                    None
                } else {
                    self.package.impl_name(owner).map(|s| s.as_str().to_string())
                };
                if let Some(impl_name) = named_impl_name {
                    let head = crate::implementation::ImplementationHead {
                        parameter_types: self
                            .trait_parameter_types
                            .get(&owner)
                            .cloned()
                            .unwrap_or_default(),
                        declaration: own,
                        interface: None,
                        subject: subject.clone(),
                        type_parameters: parameters.clone(),
                        interface_arguments: vec![],
                        requirements: requirements.clone(),
                    };
                    index
                        .insert_named(impl_name, head, Budget::default())
                        .map_err(|e| {
                            error(
                                item.span,
                                format!(
                                    "named inherent implementation admission failed: {}",
                                    self.fmt_impl_error(&e)
                                ),
                            )
                            .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                        })?;
                } else if !own_verified && matches!(item.kind, ItemKind::Impl(_)) {
                    let is_builtin_subject = inherent_index.is_builtin_subject_term(&subject);
                    let diag_span = mounted.map_or(item.span, |m| m.mount_span);
                    let locality_mod = mounted.map_or_else(
                        || self.package.owner_module(owner),
                        |m| m.mount_mod,
                    );
                    self.check_anonymous_inherent_impl_module_locality_in_module(
                        locality_mod,
                        own,
                        &subject,
                        is_builtin_subject,
                        diag_span,
                    )?;
                    if let Some(enclosing_type) = mounted.and_then(|m| m.enclosing_type) {
                        self.check_mounted_inherent_impl_enclosing_type(
                            enclosing_type,
                            &subject,
                            diag_span,
                        )?;
                    }
                }
            }
            headers.push((
                owner,
                subject,
                interface,
                interface_arguments,
                parameters,
                requirements,
                members,
            ));
        }
        inherent_index.set_nominal_layouts(
            self.structs.values_snapshot(),
            self.enums.values_snapshot(),
            self.newtypes.values_snapshot(),
        );
        let normal_forms = self.normal_form_metadata();
        let normal_form_results = self.normal_form_results();
        index.set_normal_form_metadata(normal_forms.clone());
        index.set_normal_form_results(normal_form_results.clone());
        inherent_index.set_normal_form_metadata(normal_forms);
        inherent_index.set_normal_form_results(normal_form_results);
        let coherence_context = self.nominal_context();
        let mut coherence_budget = Budget::default();
        let max_pairs = headers
            .len()
            .saturating_mul(headers.len().saturating_sub(1))
            / 2;
        coherence_budget.steps = coherence_budget
            .steps
            .max(max_pairs.saturating_mul(2).saturating_add(100_000));
        let coherence = index.check_type_coherence_by_interface_skipping(
            &coherence_context,
            verified_upstream,
            coherence_budget,
        );
        if !index.verify_type_coherence_by_interface_skipping(
            &coherence,
            &coherence_context,
            verified_upstream,
            coherence_budget,
        ) {
            let pair = coherence
                .pairs
                .iter()
                .find(|(_, _, result)| !result.is_proved());
            let item = if let Some((_, right, _)) = pair {
                self.source_declarations
                    .item(*right)
                    .filter(|item| matches!(item.kind, ItemKind::Impl(_)))
            } else {
                self.package
                    .owners()
                    .map(|(_, info)| info.node.expect_item())
                    .find(|item| matches!(item.kind, ItemKind::Impl(_)))
            };
            let span = item.map(|item| item.span).unwrap_or_default();
            let mut err = error(
                span,
                format!(
                    "implementation overlap is not provably disjoint{}",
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
            .with_primary_label("conflicting implementation");
            if let Some((left, _, _)) = pair
                && let Some(left_item) = self.source_declarations.item(*left)
            {
                err.notes.push(DiagnosticNote {
                    source: source(left_item.span),
                    message: format!(
                        "conflicting implementation `{}` defined here",
                        self.fmt_decl(*left)
                    ),
                });
            }
            return Err(err);
        }
        for (owner, subject, interface, interface_arguments, parameters, requirements, members) in
            headers
        {
            self.signature_owner = Some(owner);
            let impl_decl = declaration(self.package, &self.package_identities, owner);
            let own_verified = verified_upstream.contains(&impl_decl.package);
            let item = self.package.item(owner).unwrap();
            let phase = match &item.kind {
                ItemKind::Impl(def) if def.phase == hir::ImplementationPhase::Comptime => {
                    n::TraitPhase::Comptime
                }
                _ => n::TraitPhase::Runtime,
            };
            let mut supplied = BTreeMap::new();
            let mut supplied_associated = BTreeMap::new();
            let mut supplied_names = BTreeSet::new();
            for member in &members {
                let member_item = self.package.item(*member).unwrap();
                if matches!(
                    member_item.kind,
                    ItemKind::Use(_)
                        | ItemKind::ImplUse(_)
                        | ItemKind::Mod(_)
                        | ItemKind::TypeAlias(..)
                        | ItemKind::Newtype(..)
                        | ItemKind::Const(..)
                ) {
                    continue;
                }
                if !supplied_names.insert(member_item.ident.name.to_string()) {
                    return Err(error(item.span, "duplicate implementation member"));
                }
                if matches!(member_item.kind, ItemKind::Associated(_)) {
                    let associated = self.associated_contract(*member, false)?;
                    if !self.associated_has_initializer(associated.declaration) {
                        return Err(error(
                            item.span,
                            "implementation associated value requires an initializer",
                        ));
                    }
                    supplied_associated.insert(associated.name.clone(), associated);
                    continue;
                }
                let method = self.method_contract(*member, owner, None)?;
                if method.default.is_none() {
                    return Err(error(item.span, "implementation method requires a body"));
                }
                let name = method.name.clone();
                if supplied.insert(name, method).is_some() {
                    return Err(error(item.span, "duplicate implementation member"));
                }
            }
            let mut methods = Vec::new();
            if let Some(interface) = interface {
                for name in supplied.keys() {
                    if !traits[&interface].methods.iter().any(|c| c.name == *name) {
                        return Err(error(
                            item.span,
                            format!("method `{name}` is not declared in trait"),
                        ));
                    }
                }
                for contract in &traits[&interface].methods {
                    if contract.phase != phase {
                        if supplied.contains_key(&contract.name) {
                            return Err(error(
                                item.span,
                                format!(
                                    "method `{}` belongs to the {} trait phase",
                                    contract.name, contract.phase
                                ),
                            ));
                        }
                        continue;
                    }
                    if let Some(actual) = supplied.get(&contract.name) {
                        if own_verified {
                            if !traits[&interface].associated.is_empty() {
                                let substitution_parameters: Vec<_> = traits[&interface]
                                    .binders_with_self(&mut 100_000)
                                    .map_err(|e| error(item.span, e))?
                                    .into_iter()
                                    .chain(contract.type_parameters.iter().enumerate().map(
                                        |(slot, id)| {
                                            let domain = contract
                                                .signature
                                                .clause_domains()
                                                .and_then(|domains| domains.get(slot))
                                                .cloned()
                                                .or_else(|| self.trait_input_domain(*id));
                                            nir::DeclarationParameter {
                                                declaration: *id,
                                                sort: domain
                                                    .as_ref()
                                                    .map_or(Sort::Type, Sort::of_comptime_domain),
                                            }
                                        },
                                    ))
                                    .collect();
                                let substitution_arguments: Vec<_> =
                                    std::iter::once(subject.clone())
                                        .chain(interface_arguments.iter().cloned())
                                        .chain(actual.type_parameters.iter().enumerate().map(
                                            |(slot, id)| {
                                                let domain = actual
                                                    .signature
                                                    .clause_domains()
                                                    .and_then(|domains| domains.get(slot))
                                                    .cloned()
                                                    .or_else(|| self.trait_input_domain(*id));
                                                Term::Rigid {
                                                    declaration: *id,
                                                    sort: domain.as_ref().map_or(
                                                        Sort::Type,
                                                        Sort::of_comptime_domain,
                                                    ),
                                                }
                                            },
                                        ))
                                        .collect();
                                let parameter_ids = substitution_parameters
                                    .iter()
                                    .map(|parameter| parameter.declaration)
                                    .collect::<Vec<_>>();
                                let substitution = self
                                    .input_substitution(&parameter_ids, &substitution_arguments, &[])
                                    .map_err(|e| error(item.span, e.to_string()))?;
                                let expected_signature = contract
                                    .signature
                                    .try_map_types(|ty: &Term| substitution.instantiate(ty))
                                    .map_err(|e| error(item.span, e.to_string()))?;
                                let signature_types = expected_signature
                                    .type_terms()
                                    .chain(actual.signature.type_terms())
                                    .map(|ty| self.copy_alias_type(ty, item.span))
                                    .collect::<Result<Vec<_>, _>>()?;
                                let equations = self.candidate_associated_equations(
                                    &Term::Tuple(signature_types),
                                    &traits[&interface],
                                    &subject,
                                    &interface_arguments,
                                    &supplied_associated,
                                    item.span,
                                )?;
                                if !equations.is_empty() {
                                    self.associated_definition_equations
                                        .insert(actual.declaration, equations);
                                }
                            }
                            if contract.pure
                                && !actual.pure
                                && !actual.is_unsafe
                                && let Some(actual_owner) =
                                    self.source_declarations.owner(actual.declaration)
                            {
                                self.inherited_pure_methods.insert(actual_owner);
                            }
                            methods.push((contract.name.clone(), actual.declaration));
                            continue;
                        }
                        if members.iter().any(|owner| {
                            self.member_phases
                                .get(owner)
                                .is_some_and(|declared| *declared != phase)
                                && declaration(self.package, &self.package_identities, *owner)
                                    == actual.declaration
                        }) {
                            return Err(error(
                                item.span,
                                "implementation member phase does not match its trait contract",
                            ));
                        }
                        if contract.is_quote && !actual.is_quote {
                            return Err(error(
                                item.span,
                                format!(
                                    "method `{}` requires a quote fn implementation; ordinary calls cannot satisfy deterministic expansion",
                                    contract.name
                                ),
                            ));
                        }
                        if contract.is_spec != actual.is_spec {
                            return Err(error(
                                item.span,
                                if contract.is_spec {
                                    format!(
                                        "method `{}` is declared `spec fn` in its trait and must be implemented with `spec fn`",
                                        contract.name
                                    )
                                } else {
                                    format!(
                                        "method `{}` cannot be implemented with `spec fn` because the trait method is not `spec fn`",
                                        contract.name
                                    )
                                },
                            ));
                        }
                        if actual.by_value_receiver != contract.by_value_receiver
                            || actual.by_reference_receiver != contract.by_reference_receiver
                        {
                            return Err(error(
                                item.span,
                                "method receiver does not match its trait contract",
                            ));
                        }
                        if contract.type_parameters.len() != actual.type_parameters.len() {
                            return Err(error(
                                item.span,
                                "method generic parameter count does not match its trait contract",
                            ));
                        }
                        if let (Some(expected), Some(supplied)) = (
                            contract.signature.clause_domains(),
                            actual.signature.clause_domains(),
                        ) {
                            if expected.len() != contract.type_parameters.len()
                                || supplied.len() != actual.type_parameters.len()
                                || expected
                                    .iter()
                                    .zip(supplied)
                                    .any(|(a, b)| (*a == p(P::Type)) != (*b == p(P::Type)))
                            {
                                return Err(error(
                                    item.span,
                                    "method clause domains do not match its trait signature",
                                ));
                            }
                        }
                        let substitution_parameters: Vec<_> =
                            traits[&interface]
                                .binders_with_self(&mut 100_000)
                                .map_err(|e| error(item.span, e))?
                                .into_iter()
                                .chain(contract.type_parameters.iter().enumerate().map(
                                    |(slot, id)| {
                                        let domain = contract
                                            .signature
                                            .clause_domains()
                                            .and_then(|domains| domains.get(slot))
                                            .cloned()
                                            .or_else(|| self.trait_input_domain(*id));
                                        nir::DeclarationParameter {
                                            declaration: *id,
                                            sort: domain
                                                .as_ref()
                                                .map_or(Sort::Type, Sort::of_comptime_domain),
                                        }
                                    },
                                ))
                                .collect();
                        let substitution_arguments: Vec<_> = std::iter::once(subject.clone())
                            .chain(interface_arguments.iter().cloned())
                            .chain(actual.type_parameters.iter().enumerate().map(|(slot, id)| {
                                let domain = actual
                                    .signature
                                    .clause_domains()
                                    .and_then(|domains| domains.get(slot))
                                    .cloned()
                                    .or_else(|| self.trait_input_domain(*id));
                                Term::Rigid {
                                    declaration: *id,
                                    sort: domain
                                        .as_ref()
                                        .map_or(Sort::Type, Sort::of_comptime_domain),
                                }
                            }))
                            .collect();
                        let actual_signature = &actual.signature;
                        let parameter_ids = substitution_parameters
                            .iter()
                            .map(|parameter| parameter.declaration)
                            .collect::<Vec<_>>();
                        let substitution = self
                            .input_substitution(&parameter_ids, &substitution_arguments, &[])
                            .map_err(|e| error(item.span, e.to_string()))?;
                        let expected_signature = contract
                            .signature
                            .try_map_types(|ty: &Term| substitution.instantiate(ty))
                            .map_err(|e| error(item.span, e.to_string()))?;
                        // Compatibility assumes the interface contract, never the
                        // implementation method's own (possibly stronger) premises.
                        let base = self.definition_context(owner);
                        let scope = match actual_signature.callable_signature() {
                            Ok(Term::Function { parameters, .. }) if !parameters.is_empty() => {
                                vec![parameters.iter().map(|parameter| parameter.sort).collect()]
                            }
                            _ => Vec::new(),
                        };
                        let mut context = base.theory_in_scope(scope);
                        for assumption in base.assumptions() {
                            context.assume(assumption.clone());
                        }
                        let substitution_frames = context.scope().to_vec();
                        let scoped_substitution = self
                            .input_substitution(
                                &parameter_ids,
                                &substitution_arguments,
                                &substitution_frames,
                            )
                            .map_err(|e| error(item.span, e.to_string()))?;
                        // This tuple only collects type dependencies for associated
                        // equations. Signature category/context checks stay separate.
                        let signature_types = expected_signature
                            .type_terms()
                            .chain(actual_signature.type_terms())
                            .map(|ty| self.copy_alias_type(ty, item.span))
                            .collect::<Result<Vec<_>, _>>()?;
                        let equations = self.candidate_associated_equations(
                            &Term::Tuple(signature_types),
                            &traits[&interface],
                            &subject,
                            &interface_arguments,
                            &supplied_associated,
                            item.span,
                        )?;
                        for (projection, value) in &equations {
                            context.assume(Formula::equal(projection.clone(), value.clone()));
                        }
                        for requirement in &contract.requirements {
                            let requirement = scoped_substitution
                                .instantiate_predicate(requirement)
                                .map_err(|e| error(item.span, e.to_string()))?;
                            context.assume(Formula::from_predicate(&requirement));
                        }
                        let mut assumptions = self.capabilities[&owner].clone();
                        for capability in &contract.capabilities {
                            let capability = scoped_substitution
                                .instantiate_requirement_bounded(capability, &mut 100_000)
                                .map_err(|e| error(item.span, e.to_string()))?;
                            context
                                .assume(Formula::Trait(crate::ptc::TraitQuery::from(&capability)));
                            assumptions.push(capability);
                        }
                        method_capability_checks.push((
                            actual.capabilities.clone(),
                            assumptions.clone(),
                            context.clone(),
                            item.span,
                            contract.name.clone(),
                        ));
                        let clause_domains = contract
                            .type_parameters
                            .iter()
                            .zip(&actual.type_parameters)
                            .map(|(expected, actual)| {
                                let expected = substitution
                                    .instantiate(
                                        &self
                                            .trait_input_domain(*expected)
                                            .unwrap_or_else(|| p(P::Type)),
                                    )
                                    .map_err(|e| error(item.span, e.to_string()))?;
                                let actual = self
                                    .trait_input_domain(*actual)
                                    .unwrap_or_else(|| p(P::Type));
                                Ok((expected, actual))
                            })
                            .collect::<Result<Vec<_>, Error>>()?;
                        if !signatures::equivalent(
                            &context,
                            clause_domains.iter().map(|(a, b)| (a, b)),
                            Budget::default(),
                        ) {
                            method_signature_checks.push((
                                clause_domains,
                                context.clone(),
                                assumptions.clone(),
                                item.span,
                                contract.name.clone(),
                                true,
                            ));
                        }
                        // Open matching function binders in the contract's input
                        // frame. Comparing only the closed function terms would
                        // hide A == B premises from their parameter/result types.
                        use nir::code_interfaces::MethodSignature;
                        let goal = match (&expected_signature, actual_signature) {
                            (
                                MethodSignature::Callable(expected_signature),
                                MethodSignature::Callable(actual_signature),
                            ) => {
                                let (expected_signature, actual_signature) =
                                    align_covariant_purity(expected_signature, actual_signature);
                                match (expected_signature, actual_signature) {
                                    (
                                        Term::Function {
                                            parameters: expected,
                                            result: left,
                                        },
                                        Term::Function {
                                            parameters: supplied_parameters,
                                            result: right,
                                        },
                                    ) if expected.len() == supplied_parameters.len()
                                        && expected
                                            .iter()
                                            .zip(supplied_parameters)
                                            .all(|(a, b)| a.sort == b.sort)
                                        && expected_signature.check_scope(&[]).is_ok()
                                        && actual_signature.check_scope(&[]).is_ok() =>
                                    {
                                        if signatures::equivalent(
                                            &context,
                                            expected
                                                .iter()
                                                .zip(supplied_parameters)
                                                .map(|(a, b)| (&a.ty, &b.ty))
                                                .chain(std::iter::once((
                                                    left.as_ref(),
                                                    right.as_ref(),
                                                ))),
                                            Budget::default(),
                                        ) {
                                            Formula::True
                                        } else {
                                            Formula::False
                                        }
                                    }
                                    _ => Formula::equal(
                                        expected_signature.clone(),
                                        actual_signature.clone(),
                                    ),
                                }
                            }
                            (
                                MethodSignature::Generator(expected),
                                MethodSignature::Generator(actual),
                            ) => {
                                if signatures::equivalent_code(
                                    &context,
                                    expected,
                                    actual,
                                    Budget::default(),
                                ) {
                                    Formula::True
                                } else {
                                    Formula::False
                                }
                            }
                            (
                                MethodSignature::PatternGenerator(expected),
                                MethodSignature::PatternGenerator(actual),
                            ) => {
                                if signatures::equivalent_pattern(
                                    &context,
                                    expected,
                                    actual,
                                    Budget::default(),
                                ) {
                                    Formula::True
                                } else {
                                    Formula::False
                                }
                            }
                            (
                                MethodSignature::DataConsumer(expected),
                                MethodSignature::DataConsumer(actual),
                            ) => {
                                if signatures::equivalent_data(
                                    &context,
                                    expected,
                                    actual,
                                    Budget::default(),
                                ) {
                                    Formula::True
                                } else {
                                    Formula::False
                                }
                            }
                            _ => Formula::False,
                        };
                        if !matches!(context.prove(goal, Budget::default()), Outcome::Entailed(_)) {
                            if let (
                                MethodSignature::Callable(expected),
                                MethodSignature::Callable(actual),
                            ) = (&expected_signature, actual_signature)
                            {
                                // Another admitted head may provide a parent-interface
                                // associated Type. Keep the obligation private until
                                // all member declarations have been checked.
                                method_signature_checks.push((
                                    vec![(expected.clone(), actual.clone())],
                                    context.clone(),
                                    assumptions.clone(),
                                    item.span,
                                    contract.name.clone(),
                                    false,
                                ));
                            } else {
                                return Err(error(
                                    item.span,
                                    format!(
                                        "method `{}` does not match its trait signature",
                                        contract.name,
                                    ),
                                ));
                            }
                        }
                        for requirement in &actual.requirements {
                            if !matches!(
                                context
                                    .prove(Formula::from_predicate(requirement), Budget::default()),
                                Outcome::Entailed(_)
                            ) {
                                return Err(error(
                                    item.span,
                                    format!(
                                        "method `{}` strengthens trait preconditions",
                                        contract.name
                                    ),
                                ));
                            }
                        }
                        if actual.signature.clause_domains().is_some() {
                            self.check_code_method_preconditions(
                                contract,
                                actual,
                                &substitution_parameters,
                                &substitution_arguments,
                                item.span,
                            )?;
                        }
                        if contract.pure && !actual.pure && !actual.is_unsafe {
                            if let Some(actual_owner) =
                                self.source_declarations.owner(actual.declaration)
                            {
                                self.inherited_pure_methods.insert(actual_owner);
                            }
                        }
                        // Retain only definition equations for this method's
                        // body, never the compatibility proof's assumptions.
                        self.associated_definition_equations
                            .insert(actual.declaration, equations);
                        methods.push((contract.name.clone(), actual.declaration));
                    } else if let Some(default) = contract.default {
                        methods.push((contract.name.clone(), default));
                    } else if contract.is_optional {
                        // Types without `...rest` slicing may omit optional
                        // protocol rest methods; pattern matching and direct
                        // calls still diagnose missing overrides.
                    } else {
                        return Err(error(
                            item.span,
                            format!("missing required trait method `{}`", contract.name),
                        ));
                    }
                }
            } else {
                methods.extend(supplied.values().map(|m| (m.name.clone(), m.declaration)));
            }
            let is_effective_named =
                self.package.impl_name(owner).is_some() && !mounted_impls.contains_key(&owner);
            if interface.is_none() && !is_effective_named {
                let diag_span = mounted_impls
                    .get(&owner)
                    .map_or(item.span, |m| m.mount_span);
                inherent_index
                    .insert(
                        crate::implementation::InherentHead {
                            parameter_types: parameters
                                .iter()
                                .map(|id| {
                                    self.trait_input_domain(*id).unwrap_or_else(|| p(P::Type))
                                })
                                .collect(),
                            declaration: declaration(self.package, &self.package_identities, owner),
                            subject: subject.clone(),
                            type_parameters: parameters.clone(),
                            requirements: requirements.clone(),
                            members: methods.iter().map(|(name, _)| name.clone()).collect(),
                        },
                        Budget::default(),
                    )
                    .map_err(|e| {
                        error(
                            diag_span,
                            format!(
                                "inherent implementation admission failed: {}",
                                self.fmt_impl_error(&e)
                            ),
                        )
                        .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                    })?;
            }
            let associated = Vec::new();
            if let Some(interface) = interface {
                let trait_definition = &traits[&interface];
                let arguments: Vec<_> = std::iter::once(subject.clone())
                    .chain(interface_arguments.iter().cloned())
                    .collect();
                let declared_associated = supplied_associated.clone();
                for contract in &trait_definition.associated {
                    if phase == n::TraitPhase::Runtime && contract.phase == n::TraitPhase::Comptime
                    {
                        if supplied_associated.contains_key(&contract.name) {
                            return Err(error(
                                item.span,
                                format!(
                                    "associated value `{}` belongs to the comptime trait phase",
                                    contract.name
                                ),
                            ));
                        }
                        continue;
                    }
                    if let Some(actual) = supplied_associated.get(&contract.name) {
                        let actual_owner = self.associated_owner(actual.declaration).unwrap();
                        if self
                            .member_phases
                            .get(&actual_owner)
                            .is_some_and(|declared| *declared != contract.phase)
                        {
                            return Err(error(
                                item.span,
                                "implementation associated phase does not match its trait contract",
                            ));
                        }
                    }
                    if supplied.contains_key(&contract.name) {
                        return Err(error(
                            item.span,
                            "associated value cannot be supplied by a method",
                        ));
                    }
                    let expected = nominal_fields::metered(&mut self.required_steps, |fuel| {
                        Ok(trait_definition
                            .input_substitution(&arguments, &[], fuel)?
                            .instantiate_bounded(&contract.ty, fuel)?)
                    })
                    .map_err(|e| error(item.span, e.to_string()))?;
                    let independent_data = parameters.is_empty()
                        && required::independent_member_data(
                            &expected,
                            &mut self.required_steps,
                            item.span,
                        )?;
                    let (initializer, parameters, substitution) = if let Some(actual) =
                        supplied_associated.remove(&contract.name)
                    {
                        if !own_verified {
                            let mut context = self.definition_context(owner);
                            let equations = self.candidate_associated_equations(
                                &Term::Tuple(vec![expected.clone(), actual.ty.clone()]),
                                trait_definition,
                                &subject,
                                &interface_arguments,
                                &declared_associated,
                                item.span,
                            )?;
                            for (projection, value) in equations {
                                context.assume(Formula::equal(projection, value));
                            }
                            if !matches!(
                                context.prove(
                                    Formula::equal(expected.clone(), actual.ty),
                                    Budget::default()
                                ),
                                Outcome::Entailed(_)
                            ) {
                                return Err(error(
                                    item.span,
                                    format!(
                                        "associated value `{}` does not match its declared type",
                                        contract.name
                                    ),
                                ));
                            }
                        }
                        (actual.declaration, vec![], vec![])
                    } else {
                        let own = declaration(self.package, &self.package_identities, owner);
                        if phase == n::TraitPhase::Comptime
                            && contract.phase == n::TraitPhase::Runtime
                            && relationships.iter().any(|(other, canonical)| {
                                *other != own && Some(canonical) == relationships.get(&own)
                            })
                        {
                            continue;
                        }
                        if !self.associated_has_initializer(contract.declaration) {
                            let own = declaration(self.package, &self.package_identities, owner);
                            let paired_runtime = relationships.iter().any(|(other, canonical)| {
                                *other != own && Some(canonical) == relationships.get(&own)
                            });
                            if phase == n::TraitPhase::Comptime
                                && contract.phase == n::TraitPhase::Runtime
                                && (paired_runtime
                                    || !comptime_phase_uses_associated(
                                        trait_definition,
                                        contract.declaration,
                                    ))
                            {
                                continue;
                            }
                            return Err(error(
                                item.span,
                                format!("missing required associated value `{}`", contract.name),
                            ));
                        }
                        (
                            contract.declaration,
                            trait_definition.parameters_with_self(),
                            arguments.clone(),
                        )
                    };
                    let initializer_owner = self.associated_owner(initializer).unwrap();
                    self.associated_initializers.insert(
                        (
                            declaration(self.package, &self.package_identities, owner),
                            contract.declaration,
                        ),
                        AssociatedRecipe {
                            owner: initializer_owner,
                            parameters,
                            arguments: substitution,
                            independent_data,
                        },
                    );
                }
            }
            if !supplied_associated.is_empty() {
                return Err(error(
                    item.span,
                    "unknown associated value in implementation",
                ));
            }
            let impl_decl = declaration(self.package, &self.package_identities, owner);
            let parameter_types: Vec<Term> = parameters
                .iter()
                .map(|id| self.trait_input_domain(*id).unwrap_or_else(|| p(P::Type)))
                .collect();
            let capabilities = self.capabilities[&owner].clone();
            if let Some(mount) = mounted_impls.get(&owner) {
                mounted_named_impls.insert(impl_decl, mount.name.clone());
            } else if let Some(impl_name) = self.package.impl_name(owner) {
                let hir_phase = match &item.kind {
                    ItemKind::Impl(def) => def.phase,
                    _ => hir::ImplementationPhase::Runtime,
                };
                named_implementations.insert(
                    impl_decl,
                    NamedImplInfo {
                        name: impl_name.as_str().to_string(),
                        owner,
                        declaration: impl_decl,
                        interface,
                        interface_arguments: interface_arguments.clone(),
                        subject: subject.clone(),
                        type_parameters: parameters.clone(),
                        parameter_types: parameter_types.clone(),
                        requirements: requirements.clone(),
                        capabilities: capabilities.clone(),
                        phase: hir_phase,
                        methods: methods.clone(),
                    },
                );
            }
            implementations.push(n::Implementation {
                phases: n::ImplementationPhases {
                    runtime: phase == n::TraitPhase::Runtime,
                    comptime: phase == n::TraitPhase::Comptime,
                },
                associated_initializers: vec![],
                parameter_types,
                associated,
                interface_arguments: interface_arguments.clone(),
                capabilities,
                type_parameters: parameters,
                requirements,
                declaration: impl_decl,
                subject,
                interface,
                methods,
            });
        }
        self.prepare_complementary_associated(&implementations, &relationships)?;
        let implementations = phase_contributions::merge(
            implementations,
            &relationships,
            &traits,
            &mut self.required_steps,
        )
        .map_err(|(identity, message)| {
            let span = self
                .source_declarations
                .item(identity)
                .map(|item| item.span)
                .unwrap_or_default();
            error(span, message)
        })?;
        let coherence_context = self.nominal_context();
        inherent_index
            .check_coherence_skipping(&coherence_context, verified_upstream, Budget::default())
            .map_err(|message| error(Span::default(), message))?;
        if is_suffix {
            for (id, domain) in index.parameter_domains() {
                inherent_index
                    .register_parameter_domain(*id, domain.clone())
                    .map_err(|message| error(Span::default(), message))?;
            }
        } else {
            for (id, domain) in self.implementation_index.parameter_domains() {
                index
                    .register_parameter_domain(*id, domain.clone())
                    .map_err(|message| error(Span::default(), message))?;
            }
            for (id, domain) in self.implementation_index.parameter_domains() {
                inherent_index
                    .register_parameter_domain(*id, domain.clone())
                    .map_err(|message| error(Span::default(), message))?;
            }
        }
        index.set_nominal_layouts(
            self.structs.values_snapshot(),
            self.enums.values_snapshot(),
            self.newtypes.values_snapshot(),
        );
        for (requirements, assumptions, context, span, name) in method_capability_checks {
            let world = crate::capabilities::World {
                index: &index,
                implementations: &implementations,
                traits: &traits,
                assumptions: &assumptions,
                context: &context,
            };
            for requirement in requirements {
                let decision = world
                    .decide_trait(
                        &crate::ptc::TraitQuery::from(&requirement),
                        Budget::default(),
                    )
                    .map_err(|message| error(span, message))?;
                if decision.truth() != crate::capabilities::TraitTruth::Established {
                    return Err(error(
                        span,
                        format!("method `{name}` strengthens trait capability requirements"),
                    ));
                }
            }
        }

        for (idx, implementation) in implementations.iter().enumerate() {
            if (is_suffix && idx < upstream_impl_len
                && !non_verified_relationships.contains(&implementation.declaration))
                || (verified_upstream.contains(&implementation.declaration.package)
                    && !non_verified_relationships.contains(&implementation.declaration))
            {
                continue;
            }
            if let Some(interface) = implementation.interface {
                let contract = &traits[&interface];
                let owner = self
                    .source_declarations
                    .owner(implementation.declaration)
                    .unwrap();
                let span = self.package.item(owner).unwrap().span;
                let arguments: Vec<_> = std::iter::once(implementation.subject.clone())
                    .chain(implementation.interface_arguments.iter().cloned())
                    .collect();
                let requirements = contract
                    .parents
                    .iter()
                    .map(|parent| {
                        (
                            n::TraitRequirement {
                                subject: Term::Rigid {
                                    declaration: contract.self_parameter,
                                    sort: Sort::Type,
                                },
                                interface: parent.declaration,
                                interface_arguments: parent.arguments.clone(),
                            },
                            "parent interface",
                        )
                    })
                    .chain(
                        contract
                            .capabilities
                            .iter()
                            .filter(|requirement| {
                                requirement.mentions_rigid(contract.self_parameter)
                            })
                            .cloned()
                            .map(|requirement| (requirement, "trait contract capability")),
                    );
                let context = self.definition_context(owner);
                let world = crate::capabilities::World {
                    index: &index,
                    implementations: &implementations,
                    traits: &traits,
                    assumptions: &implementation.capabilities,
                    context: &context,
                };
                if Some(interface) == self.protocols.copy
                    && let Some(drop_id) = self.protocols.drop
                {
                    let drop_req = n::TraitRequirement {
                        subject: implementation.subject.clone(),
                        interface: drop_id,
                        interface_arguments: Vec::new(),
                    };
                    let has_given_drop = world
                        .given(&drop_req, Budget::default())
                        .map_err(|e| error(span, e.to_string()))?
                        .is_some();
                    let has_resolved_drop = if has_given_drop {
                        true
                    } else {
                        matches!(
                            world
                                .resolve_instance(
                                    &drop_req.interface_instance(),
                                    &drop_req.subject,
                                    Budget::default(),
                                )
                                .map_err(|e| {
                                    error(span, format!("Copy/Drop compatibility query failed: {e}"))
                                })?
                                .types
                                .selection,
                            crate::implementation::Selection::Selected(_)
                        )
                    };
                    if has_resolved_drop {
                        return Err(error(
                            span,
                            "cannot implement `Copy` for a type that implements `Drop`",
                        ));
                    }
                }
                let mut instantiated_requirements = Vec::new();
                for (requirement, kind) in requirements {
                    let mut fuel = 100_000;
                    let requirement = contract
                        .input_substitution(&arguments, &[], &mut fuel)
                        .and_then(|substitution| {
                            substitution.instantiate_requirement_bounded(&requirement, &mut fuel)
                        })
                        .map_err(|e| error(span, e.to_string()))?;
                    instantiated_requirements.push((requirement, kind));
                }
                if Some(interface) == self.protocols.copy
                    && self
                        .package
                        .item(owner)
                        .is_some_and(|item| matches!(&item.kind, ItemKind::Impl(def) if def.generation_trait.is_some()))
                    && let Term::Nominal {
                        declaration,
                        arguments: subject_args,
                    } = &implementation.subject
                {
                    let declaration = *declaration;
                    let subject_args = subject_args.clone();
                    let subject = implementation.subject.clone();
                    self.ensure_nominal_type(&subject, span)?;
                    let mut fuel = 100_000;
                    if let Some(struct_def) = self.structs.get(&declaration) {
                        let fields = nir::normal_forms::instantiate_value_fields_checked(
                            &struct_def.type_parameters,
                            &struct_def.parameter_types,
                            &subject_args,
                            struct_def.fields.iter().map(|(_, ty)| ty),
                            &mut fuel,
                        )
                        .map_err(|e| error(span, e.to_string()))?;
                        for field_ty in fields {
                            instantiated_requirements.push((
                                n::TraitRequirement {
                                    subject: field_ty,
                                    interface,
                                    interface_arguments: Vec::new(),
                                },
                                "derived Copy field",
                            ));
                        }
                    } else if let Some(enum_def) = self.enums.get(&declaration) {
                        for variant in &enum_def.variants {
                            let fields = nir::normal_forms::instantiate_value_fields_checked(
                                &enum_def.type_parameters,
                                &enum_def.parameter_types,
                                &subject_args,
                                variant.fields.iter(),
                                &mut fuel,
                            )
                            .map_err(|e| error(span, e.to_string()))?;
                            for field_ty in fields {
                                instantiated_requirements.push((
                                    n::TraitRequirement {
                                        subject: field_ty,
                                        interface,
                                        interface_arguments: Vec::new(),
                                    },
                                    "derived Copy field",
                                ));
                            }
                        }
                    }
                }
                for (requirement, kind) in instantiated_requirements {
                    if world
                        .given(&requirement, Budget::default())
                        .map_err(|e| error(span, e.to_string()))?
                        .is_some()
                    {
                        continue;
                    }
                    let resolution = world
                        .resolve_instance(
                            &requirement.interface_instance(),
                            &requirement.subject,
                            Budget::default(),
                        )
                        .map_err(|e| {
                            error(span, format!("{kind} implementation query failed: {e}"))
                        })?
                        .types;
                    if contract.comptime_only && kind == "parent interface" {
                        if let crate::implementation::Selection::Selected(selected) =
                            resolution.selection
                        {
                            if !implementations.iter().any(|parent| {
                                parent.declaration == selected && parent.phases.comptime
                            }) {
                                return Err(error(span, "parent interface lacks comptime phase"));
                            }
                        }
                    }
                    if !matches!(
                        resolution.selection,
                        crate::implementation::Selection::Selected(_)
                    ) {
                        return Err(error(
                            span,
                            format!(
                                "required {kind} implementation is not established: {}{}",
                                resolution.selection,
                                resolution
                                    .assessments
                                    .iter()
                                    .filter_map(|(id, assessment)| {
                                        match assessment {
                                            crate::implementation::TypeAssessment::Pending(
                                                reason,
                                            )
                                            | crate::implementation::TypeAssessment::Invalid(
                                                reason,
                                            ) => Some(format!("; {id}: {reason}")),
                                            _ => None,
                                        }
                                    })
                                    .collect::<String>()
                            ),
                        ));
                    }
                }
            }
        }
        for pending in std::mem::take(&mut self.pending_contract_projections) {
            let world = crate::capabilities::World {
                index: &index,
                implementations: &implementations,
                traits: &traits,
                assumptions: &pending.assumptions,
                context: &pending.context,
            };
            let decision = world
                .decide_trait(
                    &crate::ptc::TraitQuery::from(&pending.requirement),
                    Budget::default(),
                )
                .map_err(|message| error(pending.span, message))?;
            if decision.truth() != crate::capabilities::TraitTruth::Established {
                return Err(error(
                    pending.span,
                    "program contract associated projection requires an established interface implementation",
                ));
            }
        }
        if !method_signature_checks.is_empty() {
            // This private world contains Type templates only. Do not evaluate
            // scalar associated initializers or install implementations before
            // every deferred signature obligation succeeds.
            let mut type_world = implementations.clone();
            for implementation in &mut type_world {
                let Some(interface) = implementation.interface else {
                    continue;
                };
                for member in &traits[&interface].associated {
                    if member.ty != p(P::Type) {
                        continue;
                    }
                    if implementation
                        .associated
                        .iter()
                        .any(|(id, _)| *id == member.declaration)
                        || implementation
                            .associated_initializers
                            .iter()
                            .any(|(id, _)| *id == member.declaration)
                    {
                        continue;
                    }
                    let Some(AssociatedRecipe {
                        owner,
                        parameters,
                        arguments,
                        ..
                    }) = self
                        .associated_initializers
                        .get(&(implementation.declaration, member.declaration))
                        .cloned()
                    else {
                        continue;
                    };
                    #[derive(PartialEq, Eq)]
                    struct MscCacheSnapshot {
                        generated: (u32, usize, usize),
                        constants: usize,
                        assoc_sigs: usize,
                        structs: usize,
                        enums: usize,
                        newtypes: usize,
                        aliases: usize,
                        completed_aliases: usize,
                        self_types: usize,
                        signatures: usize,
                        req_fns: usize,
                        rt_fns: usize,
                        defaults: usize,
                        open_fns: usize,
                        expansions: usize,
                    }
                    let snapshot_caches = |this: &Self| MscCacheSnapshot {
                        generated: this.generated_functions.snapshot_counts(),
                        constants: this.constants.len(),
                        assoc_sigs: this.associated_signature_values.len(),
                        structs: this.structs.len(),
                        enums: this.enums.len(),
                        newtypes: this.newtypes.len(),
                        aliases: this.alias_contracts.len(),
                        completed_aliases: this.completed_aliases.len(),
                        self_types: this.self_types.len(),
                        signatures: this.signatures.len(),
                        req_fns: this.checked_required_functions.len(),
                        rt_fns: this.checked_runtime_functions.len(),
                        defaults: this.defaults.len(),
                        open_fns: this.open_functions.len(),
                        expansions: this.expansion_sources.len(),
                    };
                    let saved_temp_binding = self.next_temporary_binding;
                    let saved_caches = snapshot_caches(self);
                    let span = self.package.item(owner).unwrap().span;
                    if !parameters.is_empty() {
                        let template = self.associated_default_template(owner, &p(P::Type))?;
                        let mut steps = self.required_steps;
                        let inputs = nominal_fields::metered(&mut steps, |fuel| {
                            self.bounded_input_substitution(&parameters, &arguments, &[], fuel)
                        });
                        self.required_steps = steps;
                        let inputs = inputs.map_err(|failure| error(span, failure.to_string()))?;
                        let before = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                        let mut fuel = before;
                        let specialized = template.instantiate(&inputs, &mut fuel);
                        self.required_steps -= (before - fuel) as u64;
                        let specialized = specialized.map_err(|failure| error(span, failure))?;
                        if !implementation.type_parameters.is_empty()
                            && associated::associated_program_is_open(
                                specialized.expression(),
                                &implementation.type_parameters,
                                &mut self.required_steps,
                                span,
                            )?
                        {
                            implementation
                                .associated_initializers
                                .push((member.declaration, specialized));
                            if snapshot_caches(self) == saved_caches {
                                self.next_temporary_binding = saved_temp_binding;
                            }
                            continue;
                        }
                        if matches!(specialized.expression().kind, K::TypeValue(_)) {
                            let value = specialized
                                .into_expression(&mut self.required_steps)
                                .map_err(|failure| error(span, failure))?;
                            implementation.associated.push((member.declaration, value));
                            if snapshot_caches(self) == saved_caches {
                                self.next_temporary_binding = saved_temp_binding;
                            }
                            continue;
                        }
                    }
                    let value = self
                        .associated_contract(owner, true)?
                        .default
                        .ok_or_else(|| error(span, "associated Type initializer is missing"))?;
                    let binders = self.input_binders(&parameters);
                    let mut fuel = self.required_steps.min(100_000) as usize;
                    let before = fuel;
                    let charged = nir::copy_budget::charge_substitution(
                        &value, &binders, &arguments, &mut fuel,
                    );
                    self.required_steps -= (before - fuel) as u64;
                    charged.map_err(|reason| {
                        error(
                            span,
                            format!("associated signature copy budget exhausted: {reason:?}"),
                        )
                    })?;
                    let value = value
                        .instantiate_parameters(&binders, &arguments)
                        .map_err(|reason| error(span, reason.to_string()))?;
                    implementation.associated.push((member.declaration, value));
                    if snapshot_caches(self) == saved_caches {
                        self.next_temporary_binding = saved_temp_binding;
                    }
                }
            }
            for (pairs, context, assumptions, span, name, clause_domains) in method_signature_checks
            {
                let world = crate::capabilities::World {
                    index: &index,
                    implementations: &type_world,
                    traits: &traits,
                    assumptions: &assumptions,
                    context: &context,
                };
                for (expected, actual) in pairs {
                    let expected = world
                        .associated_type_view(&expected, Budget::default())
                        .map_err(|reason| {
                            error(
                                span,
                                format!("method `{name}` signature projection: {reason}"),
                            )
                        })?
                        .value;
                    let actual = world
                        .associated_type_view(&actual, Budget::default())
                        .map_err(|reason| {
                            error(
                                span,
                                format!("method `{name}` signature projection: {reason}"),
                            )
                        })?
                        .value;
                    let (expected_for_check, actual_for_check) = if clause_domains {
                        (&expected, &actual)
                    } else {
                        align_covariant_purity(&expected, &actual)
                    };
                    if !signatures::equivalent(
                        &context,
                        [(expected_for_check, actual_for_check)],
                        Budget::default(),
                    ) {
                        return Err(error(
                            span,
                            if clause_domains {
                                "method clause domains do not match its trait signature".into()
                            } else {
                                format!("method `{name}` does not match its trait signature")
                            },
                        ));
                    }
                }
            }
        }
        Ok((
            index,
            inherent_index,
            implementations,
            named_implementations,
            mounted_named_impls,
        ))
        })();
        match outcome {
            Ok((
                index,
                inherent_index,
                implementations,
                named_implementations,
                mounted_named_impls,
            )) => {
                self.implementation_index = index;
                self.inherent_index = inherent_index;
                *self.named_implementations = named_implementations;
                self.mounted_named_impls = mounted_named_impls;
                let previously_published =
                    self.published_local_implementations[upstream_published_local_len..].to_vec();
                if !previously_published.is_empty() {
                    *self.checked_implementations = implementations;
                    *self.implementation_positions = self
                        .checked_implementations
                        .iter()
                        .enumerate()
                        .map(|(slot, implementation)| (implementation.declaration, slot))
                        .collect();
                    for implementation in &previously_published {
                        self.register_single_local_implementation(
                            implementation,
                            rustc_span::DUMMY_SP,
                        )?;
                    }
                    Ok(self.checked_implementations.clone())
                } else {
                    Ok(implementations)
                }
            }
            Err(err) => {
                self.associated_initializers = saved_associated_initializers;
                Err(err)
            }
        }
    }
}

fn term_has_open_runtime_quote(term: &Term, fuel: &mut u64) -> Result<bool, String> {
    let mut stack = vec![term];
    while let Some(current) = stack.pop() {
        *fuel = fuel
            .checked_sub(1)
            .ok_or_else(|| "type traversal budget exhausted".to_string())?;
        match current {
            Term::Rigid {
                sort: Sort::Runtime,
                ..
            }
            | Term::Bound {
                sort: Sort::Runtime,
                ..
            } => return Ok(true),
            Term::Nominal { arguments, .. }
            | Term::NormalForm { arguments, .. }
            | Term::Tuple(arguments)
            | Term::TupleValue(arguments)
            | Term::ClosureContextValue(arguments) => stack.extend(arguments),
            Term::ErrorResult { errors, result } => {
                stack.extend(errors);
                stack.push(result);
            }
            Term::Optional(inner)
            | Term::Pointer(inner)
            | Term::Lift(inner)
            | Term::ComptimeFunction(inner)
            | Term::NormalFormFunction(inner, _)
            | Term::UnsafeFunction(inner)
            | Term::PureFunction(inner) => stack.push(inner),
            Term::AssociatedType {
                subject, arguments, ..
            } => {
                stack.push(subject);
                stack.extend(arguments);
            }
            Term::Record(fields) | Term::RecordValue(fields) => {
                stack.extend(fields.iter().map(|(_, ty)| ty));
            }
            Term::Function { parameters, result } => {
                stack.extend(parameters.iter().map(|parameter| &parameter.ty));
                stack.push(result);
            }
            Term::RuntimeField { base, .. } => stack.push(base),
            Term::OptionalValue { ty, value } => {
                stack.push(ty);
                if let Some(value) = value {
                    stack.push(value);
                }
            }
            Term::ErrorValue { ty, label, value } => {
                stack.push(ty);
                if let Some(label) = label {
                    stack.push(label);
                }
                stack.push(value);
            }
            Term::ListConcat { ty, parts }
            | Term::NominalValue {
                ty, fields: parts, ..
            }
            | Term::ClosureValue {
                ty,
                captures: parts,
                ..
            } => {
                stack.push(ty);
                stack.extend(parts);
            }
            _ => {}
        }
    }
    Ok(false)
}

/// Covariant method-level purity alignment:
/// - a `pure fn` implementation method satisfies a non-pure `fn` trait contract;
/// - an unmarked `fn` (or `comptime fn`) implementation method inherits `pure`
///   from a `pure fn` (or `pure comptime fn`) trait contract;
/// - an `unsafe fn` implementation cannot satisfy a `pure fn` trait contract,
///   and a non-`unsafe` implementation cannot satisfy an `unsafe fn` contract.
fn align_covariant_purity<'a>(expected: &'a Term, actual: &'a Term) -> (&'a Term, &'a Term) {
    match (expected, actual) {
        (Term::PureFunction(e), Term::PureFunction(a)) => (e.as_ref(), a.as_ref()),
        (Term::PureFunction(e), a) if !matches!(a, Term::UnsafeFunction(_)) => (e.as_ref(), a),
        (e, Term::PureFunction(a)) if !matches!(e, Term::UnsafeFunction(_)) => (e, a.as_ref()),
        _ => (expected, actual),
    }
}

impl Checker<'_, '_> {
    // Method routing recognizes Type inputs without changing their ordinary
    // expression representation, which carries value/provenance bindings.
    pub(super) fn is_static_method_subject(&self, value: &Expr<'_>) -> bool {
        self.is_type_head(value)
            || matches!(
                &value.kind,
                H::ResolvedFnParam(_, id) if self.input_facts.type_identity(&local(*id)).is_some()
            )
            || matches!(
                &value.kind,
                H::ResolvedLocal(_, id)
                    if self.input_facts.type_identity(&local(*id)).is_some()
                        || self
                            .generator_data
                            .get(&local(*id))
                            .and_then(Option::as_ref)
                            .is_some_and(|expr| expr.ty == p(P::Type))
            )
    }

    pub(in crate::program) fn is_computed_method_subject(value: &Expr<'_>) -> bool {
        matches!(
            value.kind,
            H::NFApplication(..)
                | H::Projection(..)
                | H::Block(_)
                | H::If(..)
                | H::When(_)
                | H::Match(..)
                | H::Application(..)
                | H::ExtendedApplication(..)
        )
    }

    /// Enforce module-subtree locality for anonymous inherent implementations
    /// (and named inherent implementations canonically mounted via `impl use`):
    /// `impl T` (or its `impl use` mount site) must live in `T`'s declaring
    /// module or a non-package-root submodule (preserving the Wave 0 exemption
    /// for built-in packages on compiler builtin types).
    fn check_anonymous_inherent_impl_module_locality_in_module(
        &self,
        impl_mod: u32,
        impl_decl: DeclarationId,
        subject: &Term,
        is_builtin_subject: bool,
        span: Span,
    ) -> Result<(), Error> {
        if impl_mod == 0 {
            return Ok(());
        }
        if self
            .protocols
            .builtin_implementation_packages
            .contains(&impl_decl.package)
            && is_builtin_subject
        {
            return Ok(());
        }
        let type_decl = match subject {
            Term::Nominal { declaration, .. } => Some(*declaration),
            Term::NormalForm {
                head,
                sort: Sort::Type,
                ..
            } => Some(*head),
            _ => None,
        };
        if let Some(type_decl) = type_decl
            && type_decl.package == impl_decl.package
            && let Some(type_owner) = self.source_declarations.owner(type_decl)
        {
            let type_mod = self.package.owner_module(type_owner);
            if type_mod != 0
                && !self
                    .package
                    .is_in_non_root_module_subtree(impl_mod, type_mod)
            {
                return Err(error(
                    span,
                    "orphan inherent implementation: anonymous or `impl use`-mounted inherent `impl` must be defined or mounted in the type's declaring module or a non-package-root submodule (package root modules do not diffuse downward; use `impl:name` for package-wide named implementations)",
                )
                .with_code(codes::TRAIT_BOUND_UNSATISFIED));
            }
        }
        Ok(())
    }

    fn check_mounted_inherent_impl_enclosing_type(
        &self,
        enclosing_type: OwnerId,
        subject: &Term,
        span: Span,
    ) -> Result<(), Error> {
        let enclosing_decl = declaration(self.package, &self.package_identities, enclosing_type);
        let type_decl = match subject {
            Term::Nominal { declaration, .. } => Some(*declaration),
            Term::NormalForm {
                head,
                sort: Sort::Type,
                ..
            } => Some(*head),
            _ => None,
        };
        if type_decl != Some(enclosing_decl) {
            let target_name = self
                .package
                .item(enclosing_type)
                .map(|item| item.ident.name.as_str())
                .unwrap_or("type");
            return Err(error(
                span,
                format!(
                    "`impl use` inside `{target_name}` can only mount inherent implementations for `{target_name}`"
                ),
            )
            .with_code(codes::TRAIT_BOUND_UNSATISFIED));
        }
        Ok(())
    }

    /// Enforce module-subtree locality for anonymous trait implementations,
    /// anonymous expanded derives, and named implementations canonically
    /// mounted via `impl use`:
    /// - Blanket impls (`impl Trait for T where ...`) are locked to `Trait`'s
    ///   declaring module or its non-package-root submodules.
    /// - Concrete impls (`impl Trait for Type`) must live or be mounted in
    ///   `Type`'s or `Trait`'s declaring module or a non-package-root submodule.
    /// - Package roots (`lib.fl` / `main.fl`) never diffuse downward.
    /// - Preserves the Wave 0 built-in package exemption on compiler builtin types.
    #[allow(clippy::too_many_arguments)]
    fn check_anonymous_trait_impl_module_locality_in_module(
        &self,
        impl_mod: u32,
        impl_decl: DeclarationId,
        trait_id: DeclarationId,
        subject: &Term,
        interface_arguments: &[Term],
        is_builtin_subject: bool,
        span: Span,
    ) -> Result<(), Error> {
        if impl_mod == 0 {
            return Ok(());
        }
        if self
            .protocols
            .builtin_implementation_packages
            .contains(&impl_decl.package)
            && is_builtin_subject
        {
            return Ok(());
        }
        let in_decl_subtree = |target_decl: DeclarationId| -> bool {
            if target_decl.package != impl_decl.package {
                return false;
            }
            let Some(target_owner) = self.source_declarations.owner(target_decl) else {
                return false;
            };
            let target_mod = self.package.owner_module(target_owner);
            target_mod == 0
                || self
                    .package
                    .is_in_non_root_module_subtree(impl_mod, target_mod)
        };
        let local_subject =
            crate::implementation::local_subject_identity(subject, impl_decl.package);
        let is_blanket = matches!(
            subject,
            Term::Rigid { .. } | Term::Bound { .. } | Term::Hole { .. }
        ) || (nir::type_head(subject).is_blanket() && local_subject.is_none());

        if is_blanket {
            if in_decl_subtree(trait_id) {
                return Ok(());
            }
            return Err(error(
                span,
                "orphan blanket implementation: anonymous or `impl use`-mounted blanket `impl` must be defined or mounted in the trait's declaring module or a non-package-root submodule (package root modules do not diffuse downward; use `impl:name` for package-wide named implementations)",
            )
            .with_code(codes::TRAIT_BOUND_UNSATISFIED));
        }

        if in_decl_subtree(trait_id) {
            return Ok(());
        }
        if let Some(local_subject) = local_subject
            && in_decl_subtree(local_subject)
        {
            return Ok(());
        }
        for arg in interface_arguments {
            if let Some(local_arg) =
                crate::implementation::local_subject_identity(arg, impl_decl.package)
                && in_decl_subtree(local_arg)
            {
                return Ok(());
            }
        }
        Err(error(
            span,
            "orphan implementation: anonymous or `impl use`-mounted `impl Trait for Type` must be defined or mounted in `Type`'s or `Trait`'s declaring module or a non-package-root submodule (package root modules do not diffuse downward; use `impl:name` for package-wide named implementations)",
        )
        .with_code(codes::TRAIT_BOUND_UNSATISFIED))
    }

    fn check_mounted_trait_impl_enclosing_type(
        &self,
        enclosing_type: OwnerId,
        impl_decl: DeclarationId,
        subject: &Term,
        interface_arguments: &[Term],
        span: Span,
    ) -> Result<(), Error> {
        let enclosing_decl = declaration(self.package, &self.package_identities, enclosing_type);
        let matches_subject =
            crate::implementation::local_subject_identity(subject, impl_decl.package)
                == Some(enclosing_decl);
        let matches_arg = interface_arguments.iter().any(|arg| {
            crate::implementation::local_subject_identity(arg, impl_decl.package)
                == Some(enclosing_decl)
        });
        if !matches_subject && !matches_arg {
            let target_name = self
                .package
                .item(enclosing_type)
                .map(|item| item.ident.name.as_str())
                .unwrap_or("type");
            return Err(error(
                span,
                format!(
                    "`impl use` inside `{target_name}` can only mount trait implementations for `{target_name}`"
                ),
            )
            .with_code(codes::TRAIT_BOUND_UNSATISFIED));
        }
        Ok(())
    }

    /// Verify that a standalone `expr.as(named_impl)` view applies to `subject`.
    pub(super) fn verify_named_impl_view(
        &mut self,
        subject: &Term,
        named_decl: DeclarationId,
        span: Span,
    ) -> Result<Vec<Term>, Error> {
        if let Some(name) = self.mounted_named_impls.get(&named_decl) {
            return Err(error(
                span,
                format!(
                    "named implementation `{name}` was mounted via `impl use` and cannot be selected explicitly with `.as(...)`; use it through its trait or type directly"
                ),
            )
            .with_code(codes::METHOD_RESOLUTION));
        }
        let info = self
            .named_implementations
            .get(&named_decl)
            .cloned()
            .ok_or_else(|| {
                error(span, "unknown named implementation view").with_code(codes::METHOD_RESOLUTION)
            })?;
        self.implementation_index.set_nominal_layouts(
            self.structs.values_snapshot(),
            self.enums.values_snapshot(),
            self.newtypes.values_snapshot(),
        );
        let assessment = self
            .implementation_index
            .match_named_subject(named_decl, subject, &self.context, Budget::default())
            .map_err(|e| {
                error(
                    span,
                    format!(
                        "named implementation `{}` matching failed: {}",
                        info.name,
                        self.fmt_impl_error(&e)
                    ),
                )
                .with_code(codes::METHOD_RESOLUTION)
            })?;
        let Some(crate::implementation::TypeAssessment::Applicable(evidence)) = assessment else {
            let subj = self.fmt_term(subject);
            return Err(error(
                span,
                format!(
                    "named implementation `{}` does not apply to `{subj}`",
                    info.name
                ),
            )
            .with_code(codes::METHOD_RESOLUTION));
        };
        if !info.capabilities.is_empty() {
            let assumptions = self.capability_assumptions();
            let world = crate::capabilities::World {
                index: &self.implementation_index,
                implementations: &self.checked_implementations,
                traits: &self.checked_traits,
                assumptions: &assumptions,
                context: &self.context,
            };
            let binders = nir::declaration_parameters(&info.type_parameters, &info.parameter_types)
                .map_err(|e| error(span, e.to_string()))?;
            for req in &info.capabilities {
                let instantiated = n::TraitRequirement {
                    subject: req
                        .subject
                        .instantiate_parameters(&binders, &evidence.type_arguments)
                        .map_err(|e| error(span, e.to_string()))?,
                    interface: req.interface,
                    interface_arguments: req
                        .interface_arguments
                        .iter()
                        .map(|arg| {
                            arg.instantiate_parameters(&binders, &evidence.type_arguments)
                                .map_err(|e| error(span, e.to_string()))
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                };
                let decision = world
                    .decide_trait(
                        &crate::ptc::TraitQuery::from(&instantiated),
                        Budget::default(),
                    )
                    .map_err(|msg| error(span, msg))?;
                if decision.truth() != crate::capabilities::TraitTruth::Established {
                    return Err(error(
                        span,
                        format!(
                            "named implementation `{}` has unsatisfied capability requirement",
                            info.name
                        ),
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED));
                }
            }
        }
        Ok(evidence.type_arguments)
    }

    /// Resolve a method directly from an explicitly selected named implementation
    /// (`expr.as(named_impl).method(...)` or `Type.as(named_impl).method(...)`).
    ///
    /// Returns `Ok(None)` only when `allow_miss` is true and the subject does not
    /// match at the current deref level (allowing pointer auto-deref to retry).
    pub(super) fn selected_named_impl_method(
        &mut self,
        named_decl: DeclarationId,
        subject: Term,
        name: &str,
        allow_miss: bool,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        if let Some(mounted_name) = self.mounted_named_impls.get(&named_decl) {
            return Err(error(
                span,
                format!(
                    "named implementation `{mounted_name}` was mounted via `impl use` and cannot be selected explicitly with `.as(...)`; use it through its trait or type directly"
                ),
            )
            .with_code(codes::METHOD_RESOLUTION));
        }
        let info = self
            .named_implementations
            .get(&named_decl)
            .cloned()
            .ok_or_else(|| {
                error(span, "unknown named implementation view").with_code(codes::METHOD_RESOLUTION)
            })?;
        let type_args = match self.verify_named_impl_view(&subject, named_decl, span) {
            Ok(args) => args,
            Err(_) if allow_miss => return Ok(None),
            Err(err) => return Err(err),
        };
        let body = info
            .methods
            .iter()
            .find(|(method_name, _)| method_name == name)
            .map(|(_, body)| *body)
            .ok_or_else(|| {
                error(
                    span,
                    format!(
                        "method `{name}` is not defined on named implementation `{}`",
                        info.name
                    ),
                )
                .with_code(codes::METHOD_RESOLUTION)
            })?;
        if info.phase == hir::ImplementationPhase::Comptime && !self.comptime_member_context() {
            return Err(error(
                span,
                format!(
                    "comptime named implementation `{}` requires comptime context",
                    info.name
                ),
            ));
        }
        if self.source_declarations.owner(body).is_none()
            && let Some(published) = self.generated_functions.declaration(body).cloned()
        {
            let ty = if published.type_parameters.is_empty() {
                published.signature
            } else {
                self.instantiate_input_types(
                    &published.signature,
                    &published.type_parameters,
                    &type_args,
                    span,
                )?
            };
            let kind = if type_args.is_empty() && published.requirements.is_empty() {
                K::Function(body)
            } else {
                K::FunctionInstance {
                    declaration: body,
                    arguments: type_args,
                }
            };
            return Ok(Some(n::Expr {
                ty,
                source: source(span),
                kind,
            }));
        }
        let body_owner = self.source_declarations.owner(body).ok_or_else(|| {
            error(
                span,
                format!(
                    "missing body declaration for method `{name}` in named implementation `{}`",
                    info.name
                ),
            )
        })?;
        let arguments = if self.type_parameters[&body_owner].is_empty() {
            Vec::new()
        } else if self.self_containers.contains_key(&body_owner) {
            type_args
        } else if info.interface.is_some() {
            let binders = nir::declaration_parameters(&info.type_parameters, &info.parameter_types)
                .map_err(|e| error(span, e.to_string()))?;
            let inst_iface_args: Vec<Term> = info
                .interface_arguments
                .iter()
                .map(|arg| {
                    arg.instantiate_parameters(&binders, &type_args)
                        .map_err(|e| error(span, e.to_string()))
                })
                .collect::<Result<Vec<_>, _>>()?;
            std::iter::once(subject).chain(inst_iface_args).collect()
        } else {
            type_args
        };
        self.inherent_method_value(body_owner, arguments, false, span)
    }

    pub(super) fn static_method(
        &mut self,
        value: &Expr<'_>,
        name: &str,
        span: Span,
        projection: hir::HirId,
    ) -> Result<Option<n::Expr>, Error> {
        Ok(self
            .static_method_with_args(value, name, None, span, projection)?
            .map(|(method, _)| method))
    }

    pub(super) fn static_method_with_args(
        &mut self,
        value: &Expr<'_>,
        name: &str,
        clause_args: Option<&[Arg<'_>]>,
        span: Span,
        projection: hir::HirId,
    ) -> Result<Option<(n::Expr, bool)>, Error> {
        if let H::ResolvedDef { def_id, .. } = value.kind {
            if self.package.definition_owner(def_id).is_some_and(|owner| {
                matches!(
                    self.package.item(owner).map(|item| &item.kind),
                    Some(ItemKind::Trait(_))
                )
            }) {
                return Err(error(
                    span,
                    "trait method requires a selected implementation",
                ));
            }
        }
        let (base, interface_expr) = match value.kind {
            H::Cast(base, interface) => (base, Some(interface)),
            _ => (value, None),
        };
        let subject = if self.is_type_receiver(base)? {
            self.type_expr(base)?
        } else if let H::Projection(view, field) = &base.kind {
            match self.associated_projection(view, field.name.as_str(), base.span, base.hir_id)? {
                Some(n::Expr {
                    kind: K::TypeValue(ty),
                    ..
                }) => ty,
                _ => return Ok(None),
            }
        } else {
            return Ok(None);
        };
        if let Some(target) = interface_expr
            && let Some((_, named_decl)) = self.named_impl_view_target(target)
        {
            let subject = self.method_subject_view(&subject, span)?;
            let selected =
                self.selected_named_impl_method(named_decl, subject, name, false, span)?;
            self.check_selected_method_access(selected.as_ref(), projection, span)?;
            return Ok(selected.map(|method| (method, false)));
        }
        let explicit_interface = interface_expr
            .map(|expr| self.interface_expr_for(expr, &subject))
            .transpose()?;
        let (interface, mut consumed_clause_args) = match explicit_interface {
            Some(interface) => (Some(interface), false),
            None => {
                match self.context_member_interface_with_args(&subject, name, clause_args, span)? {
                    Some(resolved) => (Some(resolved.interface), resolved.consumed_clause_args),
                    None => (None, false),
                }
            }
        };
        let subject = match interface
            .as_ref()
            .map(|interface| self.symbolic_interface_evidence(&subject, interface))
            .transpose()
        {
            Ok(Some(true)) => subject,
            Ok(Some(false) | None) | Err(nir::NominalAdmissionError::Unresolved(_)) => {
                self.method_subject_view(&subject, span)?
            }
            Err(e) => return Err(error(span, e.to_string())),
        };
        let implicit = interface.is_none();
        if implicit
            && matches!(
                subject,
                Term::Rigid { .. }
                    | Term::Bound { .. }
                    | Term::AssociatedType { .. }
                    | Term::AssociatedTypeCall(_)
            )
        {
            // An open or abstract type subject cannot resolve a static inherent
            // method without concrete instantiation (inherent impls require a
            // concrete head). Check discovered blanket traits first; if none
            // matches and `Type` itself defines a method of this name (such as
            // `type_id`, `type_name`, or reflection queries), return `None` so
            // the caller falls through to invoking that method on the `Type`
            // value receiver.
            if let Some(resolved) = self.discovered_member_interface_with_args(
                &subject,
                name,
                projection,
                clause_args,
                span,
            )? {
                consumed_clause_args = resolved.consumed_clause_args;
                let selected =
                    self.selected_method(subject, Some(resolved.interface), name, span)?;
                self.check_selected_method_access(selected.as_ref(), projection, span)?;
                return Ok(selected.map(|method| (method, consumed_clause_args)));
            }
            if self.has_inherent_method(p(P::Type), name, span)?
                || self
                    .discovered_member_interface_with_args(
                        &p(P::Type),
                        name,
                        projection,
                        clause_args,
                        span,
                    )?
                    .is_some()
            {
                return Ok(None);
            }
        }
        let mut selected = self.selected_method(subject.clone(), interface, name, span)?;
        if selected.is_none() && implicit {
            if let Some(resolved) = self.discovered_member_interface_with_args(
                &subject,
                name,
                projection,
                clause_args,
                span,
            )? {
                consumed_clause_args = resolved.consumed_clause_args;
                selected = self.selected_method(subject, Some(resolved.interface), name, span)?;
            }
        }
        self.check_selected_method_access(selected.as_ref(), projection, span)?;
        Ok(selected.map(|method| (method, consumed_clause_args)))
    }

    fn check_selected_method_access(
        &self,
        method: Option<&n::Expr>,
        projection: hir::HirId,
        span: Span,
    ) -> Result<(), Error> {
        let target = method.and_then(|method| match method.kind {
            K::Function(declaration) | K::FunctionInstance { declaration, .. } => Some(declaration),
            _ => None,
        });
        self.check_method_declaration_access(target, projection, span)
    }

    pub(super) fn check_method_declaration_access(
        &self,
        target: Option<DeclarationId>,
        projection: hir::HirId,
        span: Span,
    ) -> Result<(), Error> {
        if let (Some(candidates), Some(target)) = (
            self.package
                .member_access
                .get(&projection)
                .or_else(|| self.package.deferred_member_projections.get(&projection)),
            target,
        ) {
            if let Some(owner) = self.source_declarations.owner(target) {
                if let Some(parent) = self.self_containers.get(&owner).copied().filter(|parent| {
                    self.package.item(*parent).is_some_and(|item| {
                        matches!(item.kind, ItemKind::Struct(_) | ItemKind::Enum(_))
                    })
                }) {
                    let container = self.package.owner_definition(parent);
                    let member = self.package.owner_definition(owner);
                    if !candidates
                        .iter()
                        .any(|(candidate_container, candidate_member)| {
                            Some(*candidate_container) == container
                                && Some(*candidate_member) == member
                        })
                    {
                        return Err(error(
                            span,
                            "method is not accessible through this type projection",
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn select_inherent_method_implementation(
        &mut self,
        subject: &Term,
        name: &str,
        span: Span,
    ) -> Result<Option<(DeclarationId, Vec<Term>)>, Error> {
        self.inherent_index.set_nominal_layouts(
            self.structs.values_snapshot(),
            self.enums.values_snapshot(),
            self.newtypes.values_snapshot(),
        );
        let (resolution, used_declared_theory) = self
            .resolve_inherent_capability_with_context(name, subject, Budget::default())
            .map_err(|e| {
                error(span, format!("inherent method query failed: {e}"))
                    .with_code(codes::METHOD_RESOLUTION)
            })?;
        Ok(match resolution.types.selection {
            crate::implementation::Selection::Selected(id) => {
                let Some(crate::implementation::TypeAssessment::Applicable(evidence)) =
                    resolution.types.assessments.get(&id)
                else {
                    return Err(error(
                        span,
                        "selected inherent implementation has no type evidence",
                    ));
                };
                let assumptions = self.capability_assumptions();
                let replay_context = if used_declared_theory {
                    &self.declared_theory
                } else {
                    &self.context
                };
                crate::capabilities::World {
                    index: &self.implementation_index,
                    implementations: &self.checked_implementations,
                    traits: &self.checked_traits,
                    assumptions: &assumptions,
                    context: replay_context,
                }
                .verify_inherent_evidence(
                    &self.inherent_index,
                    name,
                    subject,
                    &resolution,
                    Budget::default(),
                )
                .map_err(|e| error(span, format!("inherent method evidence replay failed: {e}")))?;
                Some((id, evidence.type_arguments.clone()))
            }
            crate::implementation::Selection::NoApplicableCandidate => None,
            other => {
                let subj = self.fmt_term(subject);
                return Err(error(
                    span,
                    format!(
                        "inherent method `{name}` on `{subj}` is unresolved: {}",
                        self.fmt_selection(&other)
                    ),
                )
                .with_code(codes::METHOD_RESOLUTION)
                .with_primary_label(format!("could not resolve method `{name}` on `{subj}`")));
            }
        })
    }

    pub(super) fn has_inherent_method(
        &mut self,
        subject: Term,
        name: &str,
        span: Span,
    ) -> Result<bool, Error> {
        self.selected_method_with_mode(subject, None, name, true, span)
            .map(|selected| selected.is_some())
    }

    pub(super) fn selected_method(
        &mut self,
        subject: Term,
        interface: Option<n::InterfaceInstance>,
        name: &str,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        self.selected_method_with_mode(subject, interface, name, false, span)
    }

    fn selected_method_with_mode(
        &mut self,
        subject: Term,
        interface: Option<n::InterfaceInstance>,
        name: &str,
        allow_contextual: bool,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        if !self.interfaces_ready {
            if let Some(interface) = interface.as_ref() {
                if self.in_required_comptime
                    || self.in_staged_input
                    || self.checked_traits.by_id(interface.declaration).is_none()
                {
                    return self.early_trait_method(
                        subject,
                        interface.clone(),
                        name,
                        allow_contextual,
                        span,
                    );
                }
            } else if self.in_required_comptime || self.in_staged_input {
                return self.early_inherent_method(subject, name, allow_contextual, span);
            }
        }
        let incomplete_given = if let Some(interface) = interface.as_ref() {
            // Establish membership before querying implementations. An absent
            // member is not a capability obligation, especially while ordinary
            // Type inputs still contain signature-bound references.
            let Some(origin) = self.inherited_member_source(&subject, interface, name, span)?
            else {
                return Err(error(span, format!("unknown trait member {name}")));
            };
            if &origin != interface {
                // The requested child view must itself be justified. A
                // parent implementation alone cannot grant that view.
                let incomplete_child = match self.symbolic_interface_evidence(&subject, interface) {
                    Ok(true) => None,
                    Ok(false) => Some(None),
                    Err(e @ nir::NominalAdmissionError::Unresolved(_)) => Some(Some(e)),
                    Err(e) => return Err(error(span, e.to_string())),
                };
                if let Some(incomplete) = incomplete_child {
                    let resolution = self
                        .resolve_trait_capability(interface, &subject, Budget::default())
                        .map_err(|e| {
                            error(span, format!("interface view query failed: {e}"))
                                .with_code(codes::METHOD_RESOLUTION)
                        })?;
                    if !matches!(
                        resolution.selection,
                        crate::implementation::Selection::Selected(_)
                    ) {
                        if let Some(given_error) = incomplete {
                            return Err(error(span, given_error.to_string()));
                        }
                        return Err(error(span, "requested interface view is not established"));
                    }
                }
                return self.selected_method(subject, Some(origin), name, span);
            }
            // Associated values share the member namespace with methods, but
            // obtain their callable behavior from their value type. Leave them
            // to ordinary projection/call elaboration, without demanding a
            // method body or recovering declaration-side call metadata.
            if self.checked_traits.by_id(interface.declaration).is_some_and(
                |contract| contract.associated.iter().any(|member| member.name == name),
            ) {
                return Ok(None);
            }
            match self.symbolic_interface_evidence(&subject, interface) {
                Ok(true) => {
                    let contract = self
                        .checked_traits
                        .by_id(interface.declaration)
                        .unwrap()
                        .methods
                        .iter()
                        .find(|m| m.name == name)
                        .ok_or_else(|| error(span, "unknown trait method"))?;
                    self.check_method_contract(contract, interface, &subject, span)?;
                    let (parameters, arguments) = self.interface_substitution(interface, &subject);
                    return Ok(Some(n::Expr {
                        ty: self.instantiate_input_types(
                            contract
                                .signature
                                .ordinary()
                                .map_err(|e| error(span, e.to_string()))?,
                            &parameters,
                            &arguments,
                            span,
                        )?,
                        source: source(span),
                        kind: K::TraitMethod {
                            method_arguments: vec![],
                            interface_arguments: interface.arguments.clone(),
                            interface: interface.declaration,
                            member: contract.declaration,
                            subject,
                        },
                    }));
                }
                Ok(false) => None,
                Err(e @ nir::NominalAdmissionError::Unresolved(_)) => Some(e),
                Err(e) => return Err(error(span, e.to_string())),
            }
        } else {
            None
        };
        let mut implementation_arguments = Vec::new();
        let selected = if let Some(interface) = interface.as_ref() {
            let resolution = self
                .resolve_trait_capability(interface, &subject, Budget::default())
                .map_err(|e| {
                    error(span, format!("method implementation query failed: {e}"))
                        .with_code(codes::METHOD_RESOLUTION)
                })?;
            match resolution.selection {
                crate::implementation::Selection::Selected(id) => {
                    let Some(crate::implementation::TypeAssessment::Applicable(evidence)) =
                        resolution.assessments.get(&id)
                    else {
                        return Err(error(span, "selected implementation has no type evidence"));
                    };
                    implementation_arguments = evidence.type_arguments.clone();
                    Some(id)
                }
                other => {
                    if let Some(given_error) = incomplete_given {
                        return Err(error(span, given_error.to_string()));
                    }
                    let subj = self.fmt_term(&subject);
                    let iface_name = self.fmt_interface(interface);
                    return Err(error(
                        span,
                        format!(
                            "method `{name}` for `{subj}` as `{iface_name}` is not uniquely established: {}",
                            self.fmt_selection(&other)
                        ),
                    )
                    .with_code(codes::METHOD_RESOLUTION)
                    .with_primary_label(format!(
                        "no unique `{iface_name}` implementation for `{subj}`"
                    )));
                }
            }
        } else {
            match self.select_inherent_method_implementation(&subject, name, span)? {
                Some((selected, arguments)) => {
                    implementation_arguments = arguments;
                    Some(selected)
                }
                None => None,
            }
        };
        let Some(selected) = selected else {
            return Ok(None);
        };
        let implementation =
            &self.checked_implementations[self.implementation_positions[&selected]];
        if let Some(interface) = interface.as_ref() {
            if let Some(contract) = self
                .checked_traits
                .by_id(interface.declaration)
                .and_then(|t| t.methods.iter().find(|method| method.name == name))
            {
                if !implementation.phases.contains(contract.phase) {
                    return Err(error(
                        span,
                        format!(
                            "selected implementation lacks {} trait phase",
                            contract.phase
                        ),
                    ));
                }
            }
        }
        let body = implementation
            .methods
            .iter()
            .find(|(method, _)| method == name)
            .map(|(_, body)| *body);
        if let Some(interface) = interface.as_ref() {
            let is_finite_list_proto = Some(interface.declaration) == self.protocols.list_pattern
                || Some(interface.declaration) == self.protocols.comptime_list_pattern;
            let is_endless_list_proto =
                Some(interface.declaration) == self.protocols.list_pattern_endless;
            if (is_finite_list_proto || is_endless_list_proto)
                && matches!(
                    name,
                    "list_pattern_view_rest" | "list_pattern_view_rest_comptime"
                )
            {
                let is_missing_or_default = match body {
                    None => true,
                    Some(body) => self
                        .checked_traits
                        .by_id(interface.declaration)
                        .and_then(|t| t.methods.iter().find(|method| method.name == name))
                        .is_some_and(|contract| contract.default == Some(body)),
                };
                if is_missing_or_default {
                    return Err(error(
                        span,
                        if is_endless_list_proto {
                            "type implements ListPatternViewEndless without overriding list_pattern_view_rest required for '...rest' binding"
                        } else {
                            "type implements ListPatternView without overriding list_pattern_view_rest required for '...rest' binding"
                        },
                    ));
                }
            }
        }
        let body = body.ok_or_else(|| error(span, "unknown trait method"))?;
        if interface.is_none() && !implementation.phases.runtime {
            let body_owner = self.source_declarations.owner(body);
            let spliceable_comptime_method = self.protocols.splice.is_some()
                && self.runtime_value_context()
                && (body_owner.is_some_and(|owner| {
                    matches!(
                        self.package.item(owner).map(|item| &item.kind),
                        Some(ItemKind::Fn(sig, _) | ItemKind::Case(sig, _))
                            if sig.modifiers.is_comptime && !sig.modifiers.is_normal_form_head
                    )
                }) || self
                    .generated_functions
                    .declaration(body)
                    .is_some_and(|f| f.phase == n::FunctionPhase::Comptime));
            if !self.comptime_member_context() && !spliceable_comptime_method {
                return Err(error(
                    span,
                    "comptime inherent implementation requires comptime context",
                ));
            }
        }
        if let Some(interface) = interface.as_ref() {
            let contract = self
                .checked_traits
                .by_id(interface.declaration)
                .unwrap()
                .methods
                .iter()
                .find(|m| m.name == name)
                .unwrap();
            self.check_method_contract(contract, interface, &subject, span)?;
        }
        if let Some(interface) = interface.as_ref() {
            let contract = self
                .checked_traits
                .by_id(interface.declaration)
                .unwrap()
                .methods
                .iter()
                .find(|m| m.name == name)
                .unwrap();
            let (parameters, arguments) = self.interface_substitution(interface, &subject);
            return Ok(Some(n::Expr {
                ty: self.instantiate_input_types(
                    contract
                        .signature
                        .ordinary()
                        .map_err(|e| error(span, e.to_string()))?,
                    &parameters,
                    &arguments,
                    span,
                )?,
                source: source(span),
                kind: K::TraitMethod {
                    method_arguments: vec![],
                    interface: interface.declaration,
                    interface_arguments: interface.arguments.clone(),
                    member: contract.declaration,
                    subject,
                },
            }));
        }
        if self.source_declarations.owner(body).is_none()
            && let Some(published) = self.generated_functions.declaration(body).cloned()
        {
            let ty = if published.type_parameters.is_empty() {
                published.signature
            } else {
                self.instantiate_input_types(
                    &published.signature,
                    &published.type_parameters,
                    &implementation_arguments,
                    span,
                )?
            };
            let kind = if implementation_arguments.is_empty() && published.requirements.is_empty() {
                K::Function(body)
            } else {
                K::FunctionInstance {
                    declaration: body,
                    arguments: implementation_arguments,
                }
            };
            return Ok(Some(n::Expr {
                ty,
                source: source(span),
                kind,
            }));
        }
        let owner = self.source_declarations.owner(body).unwrap();
        let arguments = if self.type_parameters[&owner].is_empty() {
            Vec::new()
        } else if self.self_containers.contains_key(&owner) {
            implementation_arguments
        } else {
            std::iter::once(subject)
                .chain(interface.as_ref().unwrap().arguments.iter().cloned())
                .collect()
        };
        self.inherent_method_value(owner, arguments, allow_contextual, span)
    }

    pub(super) fn concrete_trait_method_body(
        &mut self,
        interface: &n::InterfaceInstance,
        subject: &Term,
        name: &str,
        span: Span,
    ) -> Result<Option<(OwnerId, Vec<Term>)>, Error> {
        if matches!(
            self.symbolic_interface_evidence(subject, interface),
            Ok(true)
        ) {
            return Ok(None);
        }
        let resolution = self
            .resolve_trait_capability(interface, subject, Budget::default())
            .map_err(|e| {
                error(span, format!("method implementation query failed: {e}"))
                    .with_code(codes::METHOD_RESOLUTION)
            })?;
        let crate::implementation::Selection::Selected(id) = resolution.selection else {
            return Ok(None);
        };
        let Some(crate::implementation::TypeAssessment::Applicable(evidence)) =
            resolution.assessments.get(&id)
        else {
            return Ok(None);
        };
        let implementation = &self.checked_implementations[self.implementation_positions[&id]];
        let Some((_, body)) = implementation
            .methods
            .iter()
            .find(|(method, _)| method == name)
        else {
            return Ok(None);
        };
        Ok(self
            .source_declarations
            .owner(*body)
            .map(|owner| (owner, evidence.type_arguments.clone())))
    }

    fn inherent_method_value(
        &mut self,
        owner: OwnerId,
        arguments: Vec<Term>,
        allow_contextual: bool,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        let body = declaration(self.package, &self.package_identities, owner);
        if self.is_code_generator(owner)
            || self.is_pattern_generator(owner)
            || self.is_data_consumer(owner)
        {
            if allow_contextual {
                let parameters = &self.type_parameters[&owner];
                if arguments.len() > parameters.len() {
                    return Err(error(
                        span,
                        "method implementation type argument count mismatch",
                    ));
                }
                if arguments.len() == parameters.len() {
                    self.check_requirements(owner, &arguments, span)?;
                }
                return Ok(Some(n::Expr {
                    ty: p(P::Void),
                    source: source(span),
                    kind: K::Function(body),
                }));
            }
            return Err(error(
                span,
                "code generator method invocation requires code-method dispatch, which is not yet implemented",
            ));
        }
        let parameters = &self.type_parameters[&owner];
        if arguments.len() > parameters.len() {
            return Err(error(
                span,
                "method implementation type argument count mismatch",
            ));
        }
        let incomplete = arguments.len() < parameters.len();
        if !incomplete {
            self.check_requirements(owner, &arguments, span)?;
        }
        // Resolution fixes implementation arguments. Method-local parameters
        // remain rigid until invocation inference completes them; this value
        // must not escape as a published generic function instance.
        let ty = self.instantiate_input_types(
            &self.signatures[&owner],
            &parameters[..arguments.len()],
            &arguments,
            span,
        )?;
        Ok(Some(n::Expr {
            ty: self.callable_type(owner, ty),
            source: source(span),
            kind: if !incomplete && arguments.is_empty() && self.requirements[&owner].is_empty() {
                K::Function(body)
            } else {
                K::FunctionInstance {
                    declaration: body,
                    arguments,
                }
            },
        }))
    }
}

impl Checker<'_, '_> {
    pub(super) fn require_non_trait_body_reference(
        &self,
        owner: OwnerId,
        span: Span,
    ) -> Result<(), Error> {
        if matches!(self.package.item(owner).map(|item| &item.kind),
            Some(ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig)) if sig.modifiers.is_function_template)
        {
            return Err(error(
                span,
                "function templates are instantiated with `fn ... use`, not called as functions",
            ));
        }
        if matches!(
            self.package.item(owner).map(|item| &item.kind),
            Some(ItemKind::Effect(..))
        ) {
            return Err(error(
                span,
                "effect operation requires effect request elaboration; it is not an ordinary function",
            ));
        }
        if self
            .checked_traits
            .method(declaration(self.package, &self.package_identities, owner))
            .is_some()
        {
            return Err(error(
                span,
                "trait method requires a selected implementation",
            ));
        }
        Ok(())
    }

    pub(super) fn check_ordinary_capabilities(
        &mut self,
        owner: OwnerId,
        type_arguments: &[Term],
        inputs: &[Option<Term>],
        span: Span,
    ) -> Result<(), Error> {
        let _t = crate::timings::detail("body.check_capabilities");
        let Some(requirements) = self.capabilities.get(&owner) else {
            return Ok(());
        };
        let mut dependent = Vec::new();
        for (index, requirement) in requirements.iter().enumerate() {
            for ty in std::iter::once(&requirement.subject).chain(&requirement.interface_arguments)
            {
                if !input_observation::substitution_term(ty, &mut self.required_steps, span)?
                    .is_empty()
                {
                    dependent.push(index);
                    break;
                }
            }
        }
        if dependent.is_empty() {
            return Ok(());
        }
        self.with_call_type_fuel(|checker, fuel| {
            checker.prove_ordinary_capabilities(
                owner,
                type_arguments,
                inputs,
                &dependent,
                span,
                fuel,
            )
        })
    }

    fn prove_ordinary_capabilities(
        &self,
        owner: OwnerId,
        type_arguments: &[Term],
        inputs: &[Option<Term>],
        dependent: &[usize],
        span: Span,
        fuel: &mut usize,
    ) -> Result<(), Error> {
        let signature = self
            .declared_signature(owner)
            .ok_or_else(|| error(span, "ordinary capability requires function signature"))?;
        let Term::Function {
            parameters: ordinary,
            ..
        } = signature.callable_signature()
        else {
            return Ok(());
        };
        let mut frames = self.call_input_frames();
        let parameters = self
            .declaration_binders(owner)
            .iter()
            .map(|parameter| parameter.declaration)
            .collect::<Vec<_>>();
        let specialized = self.instantiate_input_types_in_scope(
            &signature,
            &parameters,
            type_arguments,
            &frames,
            span,
        )?;
        let binding = self.prepare_call_binding(&specialized, inputs, span, fuel)?;
        frames.push(ordinary.iter().map(|p| p.sort).collect());
        let arguments = type_arguments
            .iter()
            .map(|ty| ty.abstract_parameters(&[]))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| error(span, e.to_string()))?;
        let substitution = self
            .input_substitution(&parameters, &arguments, &frames)
            .map_err(|e| error(span, e.to_string()))?;
        for &index in dependent {
            let requirement = substitution
                .instantiate_requirement_bounded(&self.capabilities[&owner][index], fuel)
                .map_err(|e| error(span, e.to_string()))?;
            let requirement = n::TraitRequirement {
                interface: requirement.interface,
                subject: self.callable_input_view(
                    &binding
                        .substitute_bounded(&requirement.subject, fuel)
                        .map_err(|e| error(span, e.to_string()))?,
                    span,
                )?,
                interface_arguments: requirement
                    .interface_arguments
                    .iter()
                    .map(|ty| {
                        let ty = binding
                            .substitute_bounded(ty, fuel)
                            .map_err(|e| error(span, e.to_string()))?;
                        self.callable_input_view(&ty, span)
                    })
                    .collect::<Result<_, _>>()?,
            };
            /*
             * The proposition solver retains scoped equality evidence while
             * obtaining implementation truth. This proves an obligation; it
             * does not select a method body. Do not gate the query on a separate
             * given lookup: an unresolved comparison with one caller premise
             * cannot suppress independent implementation evidence.
             */
            let assumptions = self.capability_assumptions();
            let predicate = n::TypePredicate::Trait(requirement);
            let outcome = crate::capabilities::World {
                index: &self.implementation_index,
                implementations: &self.checked_implementations,
                traits: &self.checked_traits,
                assumptions: &assumptions,
                context: &self.context,
            }
            .check_predicate(&predicate, Budget::default())
            .map_err(|e| error(span, format!("ordinary input trait query failed: {e}")))?;
            if !matches!(outcome, crate::ptc::Outcome::Entailed(_)) {
                return Err(error(
                    span,
                    format!(
                        "ordinary input trait bound `{}` is not established: {}",
                        self.fmt_predicate(&predicate),
                        self.fmt_outcome(&outcome)
                    ),
                )
                .with_code(codes::TRAIT_BOUND_UNSATISFIED));
            }
        }
        Ok(())
    }
}

impl Checker<'_, '_> {
    pub(super) fn nominal_self_type(&self, owner: OwnerId) -> Term {
        Term::Nominal {
            declaration: declaration(self.package, &self.package_identities, owner),
            arguments: self
                .declaration_binders(owner)
                .into_iter()
                .chain(self.input_binders(&self.nominal_capture_ids(owner)))
                .map(|parameter| Term::Rigid {
                    declaration: parameter.declaration,
                    sort: parameter.sort,
                })
                .collect(),
        }
    }

    pub(super) fn prepare_self_types_in_range(
        &mut self,
        range: world_cache::OwnerRange,
    ) -> Result<(), Error> {
        for (owner, info) in self.package.owners() {
            if !range.contains(owner) {
                continue;
            }
            let item = info.node.expect_item();
            if let ItemKind::Trait(def) = &item.kind {
                self.trait_memberships.entry(owner).or_default().push(owner);
                for &member in &def.items {
                    if member != owner {
                        self.trait_memberships
                            .entry(member)
                            .or_default()
                            .push(owner);
                    }
                }
            }
            if self.comptime_fn_local_owners.contains(&owner) {
                continue;
            }
            match &item.kind {
                ItemKind::Trait(def) => {
                    let ty = Term::Rigid {
                        declaration: declaration(self.package, &self.package_identities, owner),
                        sort: Sort::Type,
                    };
                    self.self_types.insert(owner, ty.clone());
                    for member in &def.items {
                        if matches!(
                            self.package.item(*member).unwrap().kind,
                            ItemKind::Use(_) | ItemKind::ImplUse(_) | ItemKind::Mod(_)
                        ) {
                            continue;
                        }
                        if matches!(
                            self.package.item(*member).unwrap().kind,
                            ItemKind::TypeAlias(..) | ItemKind::Newtype(..) | ItemKind::Const(..)
                        ) {
                            self.self_containers.insert(*member, owner);
                        }
                        self.self_types.insert(*member, ty.clone());
                    }
                }
                ItemKind::Deriver(_) => {
                    let ty = Term::Rigid {
                        declaration: declaration(self.package, &self.package_identities, owner),
                        sort: Sort::Type,
                    };
                    self.self_types.insert(owner, ty);
                }
                ItemKind::Struct(_) | ItemKind::Enum(_) => {
                    let members = match &item.kind {
                        ItemKind::Struct(def) => &def.nested_items,
                        ItemKind::Enum(def) => &def.nested_items,
                        _ => unreachable!(),
                    };
                    let ty = self.nominal_self_type(owner);
                    self.self_types.insert(owner, ty.clone());
                    for member in members {
                        if matches!(
                            self.package.item(*member).map(|item| &item.kind),
                            Some(
                                ItemKind::Fn(..)
                                    | ItemKind::Case(..)
                                    | ItemKind::FnDeclaration(_)
                                    | ItemKind::TypeAlias(..)
                                    | ItemKind::Newtype(..)
                                    | ItemKind::Struct(_)
                                    | ItemKind::Enum(_)
                                    | ItemKind::Const(..)
                            )
                        ) {
                            self.self_containers.insert(*member, owner);
                            self.self_types.insert(*member, ty.clone());
                        }
                    }
                }
                ItemKind::Impl(def) => {
                    // Delay head interpretation until a member actually uses
                    // Self; unrelated signatures need not already be collected.
                    for member in &def.items {
                        if matches!(
                            self.package.item(*member).unwrap().kind,
                            ItemKind::Use(_) | ItemKind::ImplUse(_) | ItemKind::Mod(_)
                        ) {
                            continue;
                        }
                        self.self_containers.insert(*member, owner);
                    }
                }
                _ => {}
            }
        }
        self.signature_owner = None;
        Ok(())
    }
}

impl Checker<'_, '_> {
    pub(super) fn self_type(&mut self, owner: OwnerId, span: Span) -> Result<Term, Error> {
        let nominal = self.self_containers.get(&owner).copied().unwrap_or(owner);
        if matches!(
            self.package.item(nominal).map(|item| &item.kind),
            Some(ItemKind::Struct(_) | ItemKind::Enum(_))
        ) {
            return Ok(self.nominal_self_type(nominal));
        }
        if let Some(ty) = self.self_types.get(&owner) {
            return Ok(ty.clone());
        }
        // Prefix attributes use the impl scope itself. Do not register an
        // owner-to-itself capture edge: capture traversal follows these edges.
        let container = self
            .self_containers
            .get(&owner)
            .copied()
            .or_else(|| {
                matches!(
                    self.package.item(owner).map(|item| &item.kind),
                    Some(ItemKind::Impl(_))
                )
                .then_some(owner)
            })
            .ok_or_else(|| {
                error(
                    span,
                    "Self requires an enclosing nominal type, trait or implementation",
                )
            })?;
        let ItemKind::Impl(def) = &self.package.item(container).unwrap().kind else {
            unreachable!()
        };
        let ty = self.type_expr(def.self_ty)?;
        self.self_types.insert(owner, ty.clone());
        Ok(ty)
    }
}

impl Checker<'_, '_> {
    fn interface_absent_at_pointer(
        &self,
        subject: &Term,
        interface: &n::InterfaceInstance,
        span: Span,
    ) -> Result<bool, Error> {
        if !matches!(subject, Term::Pointer(_)) {
            return Ok(false);
        }
        match self.symbolic_interface_evidence(subject, interface) {
            Ok(true) => Ok(false),
            Ok(false) => Ok(matches!(
                self.resolve_trait_capability(interface, subject, Budget::default())
                    .map_err(|message| error(span, message))?
                    .selection,
                crate::implementation::Selection::NoApplicableCandidate
            )),
            Err(nir::NominalAdmissionError::Unresolved(_)) => {
                let assumptions = self.capability_assumptions();
                let world = crate::capabilities::World {
                    index: &self.implementation_index,
                    implementations: &self.checked_implementations,
                    traits: &self.checked_traits,
                    assumptions: &assumptions,
                    context: &self.context,
                };
                let closed = match world.closed_inputs_metered(
                    std::iter::once(subject).chain(&interface.arguments),
                    &mut Budget::default(),
                ) {
                    Ok(closed) => closed,
                    Err(nir::NominalAdmissionError::Unresolved(_)) => false,
                    Err(failure) => {
                        return Err(error(span, failure.to_string()));
                    }
                };
                Ok(closed
                    && matches!(
                        self.resolve_trait_capability(interface, subject, Budget::default())
                            .map_err(|message| error(span, message))?
                            .selection,
                        crate::implementation::Selection::NoApplicableCandidate
                    ))
            }
            Err(e) => Err(error(span, e.to_string())),
        }
    }

    pub(super) fn receiver_call(
        &mut self,
        expr: &Expr<'_>,
        callee: &Expr<'_>,
        args: &[Arg<'_>],
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<Option<n::Expr>, Error> {
        if let Some(call) = self.try_dyn_receiver_call(expr, callee, args, expected)? {
            return Ok(Some(call));
        }
        if let H::NFApplication(head, clause_args) = callee.kind {
            let Some((method, prefix, consumed)) =
                self.resolve_receiver_with_args(expr, head, Some(clause_args))?
            else {
                return Ok(None);
            };
            if consumed {
                return self
                    .finish_call(expr, method, args, prefix, expected, partial)
                    .map(Some);
            }
            let mut prefix = Some(prefix);
            if let Some(call) = self.partial_named_method_call(
                expr,
                callee,
                &method,
                clause_args,
                args,
                &mut prefix,
                expected,
                partial,
            )? {
                return Ok(Some(call));
            }
            let method = self.explicit_method_instance(callee, method, clause_args, None, true)?;
            return self
                .finish_call(
                    expr,
                    method,
                    args,
                    prefix.unwrap_or_default(),
                    expected,
                    partial,
                )
                .map(Some);
        }
        let Some((method, prefix)) = self.resolve_receiver(expr, callee)? else {
            return Ok(None);
        };
        self.finish_call(expr, method, args, prefix, expected, partial)
            .map(Some)
    }

    /// Resolve and elaborate a receiver independently of argument preparation.
    /// Callers reuse this value rather than elaborating/evaluating it again
    /// after a spread obtains its element contexts from the method signature.
    pub(super) fn resolve_receiver(
        &mut self,
        expr: &Expr<'_>,
        callee: &Expr<'_>,
    ) -> Result<Option<(n::Expr, Vec<n::Expr>)>, Error> {
        Ok(self
            .resolve_receiver_with_args(expr, callee, None)?
            .map(|(method, prefix, _)| (method, prefix)))
    }

    pub(super) fn resolve_receiver_with_args(
        &mut self,
        expr: &Expr<'_>,
        callee: &Expr<'_>,
        clause_args: Option<&[Arg<'_>]>,
    ) -> Result<Option<(n::Expr, Vec<n::Expr>, bool)>, Error> {
        if let H::NFApplication(head, arguments) = callee.kind {
            if let Some((method, prefix, consumed)) =
                self.resolve_receiver_with_args(expr, head, Some(arguments))?
            {
                let method = if consumed {
                    method
                } else {
                    self.explicit_method_instance(callee, method, arguments, None, true)?
                };
                return Ok(Some((method, prefix, false)));
            }
            return Ok(None);
        }
        let H::Projection(view, name) = callee.kind else {
            return Ok(None);
        };
        // A projected associated Type is a static subject, even though the
        // syntax-only type-head predicate cannot classify its member type.
        // Resolve it before treating the Type value as a runtime receiver.
        let projected_subject = match &view.kind {
            H::Cast(base, _) => Self::is_computed_method_subject(base),
            _ => Self::is_computed_method_subject(view),
        };
        // A computed Type receiver can select a method from its known domain
        // without evaluating its identity. Retain the expression for ordinary
        // call preparation, including invocation-time inputs and side effects.
        let mut domain_method =
            if let Some(domain) = self.computed_type_receiver_domain(view, callee.hir_id)? {
                let (interface, consumed) = match self.context_member_interface_with_args(
                    &domain,
                    name.name.as_str(),
                    clause_args,
                    expr.span,
                )? {
                    Some(resolved) => (Some(resolved.interface), resolved.consumed_clause_args),
                    None => (None, false),
                };
                self.selected_method(domain, interface, name.name.as_str(), expr.span)?
                    .map(|method| (method, consumed))
            } else {
                None
            };
        // A named Type first exposes methods of the represented subject.
        // When none matches, the Type value itself may have an inherent
        // receiver method (for example checked structural reflection).
        let cast_type_subject =
            matches!(view.kind, H::Cast(base, _) if self.is_type_receiver(base)?);
        let trait_subject = matches!(view.kind, H::ResolvedDef { def_id, .. }
        if self.package.definition_owner(def_id).is_some_and(|owner| {
            matches!(
                self.package.item(owner).map(|item| &item.kind),
                Some(ItemKind::Trait(_))
            )
        }));
        if domain_method.is_none()
            && (projected_subject
                || self.is_static_method_subject(view)
                || cast_type_subject
                || trait_subject)
        {
            if let Some((method, consumed)) = self.static_method_with_args(
                view,
                name.name.as_str(),
                clause_args,
                callee.span,
                callee.hir_id,
            )? {
                return Ok(Some((method, vec![], consumed)));
            }
        }
        if cast_type_subject
            || matches!(view.kind, H::Cast(base, _) if self.is_static_method_subject(base))
        {
            return Ok(None);
        }
        let (base, interface, named_impl_target) = match view.kind {
            // Explicit `.as(my_named_impl)` view selects a named `impl:name` / `derive:name`.
            H::Cast(base, target)
                if !self.is_static_method_subject(base)
                    && !cast_type_subject
                    && self.named_impl_view_target(target).is_some() =>
            {
                let (_, named_decl) = self.named_impl_view_target(target).unwrap();
                (base, None, Some(named_decl))
            }
            // A conversion to a Type produces the receiver; only a trait
            // target selects a method interface on the original receiver.
            H::Cast(_, target) if !self.is_trait_view_target(target) => (view, None, None),
            H::Cast(base, interface)
                if !self.is_static_method_subject(base) && !cast_type_subject =>
            {
                (base, Some(interface), None)
            }
            _ if self
                .package
                .trait_sources
                .get(&callee.hir_id)
                .is_some_and(|plan| !plan.names.is_empty() || !plan.pending_exports.is_empty())
                || self.default_interface().is_some()
                || (self.in_required_comptime
                    && !self.interfaces_ready
                    && self.early_inherent_name_available(name.name.as_str()))
                || self
                    .signature_owner
                    .and_then(|owner| self.capabilities.get(&owner))
                    .is_some_and(|requirements| !requirements.is_empty())
                || !self.receiver_type_views(view).is_empty()
                || self.checked_implementations.iter().any(|i| {
                    i.interface.is_none()
                        && !self.named_implementations.contains_key(&i.declaration)
                        && i.methods
                            .iter()
                            .any(|(method, _)| method == name.name.as_str())
                }) =>
            {
                (view, None, None)
            }
            _ => return Ok(None),
        };
        // Keep a dereferenced receiver as a provisional place. Selection may
        // cancel this read when the chosen method needs its original address.
        let operand = if let Some(pointer) = self.dereferenced_place(base)? {
            let Term::Pointer(ty) = &pointer.ty else {
                unreachable!()
            };
            splicing::Operand::Value(n::Expr {
                ty: (**ty).clone(),
                source: source(base.span),
                kind: K::ReadPointer(Box::new(pointer)),
            })
        } else {
            self.field_operand(base)?
        };
        // A source aggregate is observed before its field is delivered. Method
        // probing must not convert a nested receiver just to discover that the
        // callee is a stored field. Explicit interfaces keep their priority.
        if let splicing::Operand::Source(receiver) = &operand
            && interface.is_none()
            && named_impl_target.is_none()
            && domain_method.is_none()
        {
            let subject = self.method_subject_view(&receiver.ty, base.span)?;
            if self
                .context_member_interface_with_args(
                    &subject,
                    name.name.as_str(),
                    clause_args,
                    expr.span,
                )?
                .is_none()
                && self.receiver_has_field(&subject, name.name.as_str(), base.span)?
            {
                return Ok(None);
            }
        }
        let mut receiver = self.deliver_operand(base, operand, None)?;
        let interface_source = interface;
        let interface = interface
            .map(|expr| self.interface_expr_for(expr, &receiver.ty))
            .transpose()?;
        // Layer 1: Type-annotation `.as(View)` chain evaluated in reverse order
        // (`D, C, B` for `A.as(B).as(C).as(D)`), with no automatic `*`, `Deref`,
        // `.ref`, or `Reference` fallback.
        if interface.is_none() && named_impl_target.is_none() {
            let view_candidates = self.receiver_type_views(base);
            for view_ty in view_candidates {
                let (candidate_interface, mut view_consumed) = match self
                    .context_member_interface_with_args(
                        &view_ty,
                        name.name.as_str(),
                        clause_args,
                        expr.span,
                    )? {
                    Some(resolved) => (Some(resolved.interface), resolved.consumed_clause_args),
                    None => (None, false),
                };
                let mut selected = self.selected_method(
                    view_ty.clone(),
                    candidate_interface.clone(),
                    name.name.as_str(),
                    expr.span,
                )?;
                if selected.is_none() && candidate_interface.is_none() {
                    if let Some(discovered) = self.discovered_member_interface_with_args(
                        &view_ty,
                        name.name.as_str(),
                        callee.hir_id,
                        clause_args,
                        expr.span,
                    )? {
                        view_consumed = discovered.consumed_clause_args;
                        selected = self.selected_method(
                            view_ty.clone(),
                            Some(discovered.interface),
                            name.name.as_str(),
                            expr.span,
                        )?;
                    }
                }
                if let Some(method) = selected {
                    self.check_selected_method_access(Some(&method), callee.hir_id, expr.span)?;
                    let Term::Function { parameters, .. } = method.ty.callable_signature() else {
                        unreachable!()
                    };
                    let target = parameters[0]
                        .ty
                        .substitute_partial(&[])
                        .map_err(|e| error(base.span, e.to_string()))?;
                    let converted = n::Expr {
                        ty: view_ty.clone(),
                        source: source(base.span),
                        kind: K::NewtypeConvert(Box::new(receiver)),
                    };
                    let adapted = if matches!(&target, Term::Pointer(inner) if **inner == view_ty) {
                        let binding = self.spread_binding(base.span)?;
                        self.locals.insert(binding, view_ty.clone());
                        self.immutable.insert(binding);
                        n::Expr {
                            ty: target.clone(),
                            source: source(base.span),
                            kind: K::Block {
                                statements: vec![n::Expr {
                                    ty: p(P::Void),
                                    source: source(base.span),
                                    kind: K::Let {
                                        binding,
                                        value: Box::new(converted),
                                    },
                                }],
                                result: Some(Box::new(n::Expr {
                                    ty: target.clone(),
                                    source: source(base.span),
                                    kind: K::AddressOf(Box::new(n::Expr {
                                        ty: view_ty.clone(),
                                        source: source(base.span),
                                        kind: K::Local(binding),
                                    })),
                                })),
                            },
                        }
                    } else {
                        converted
                    };
                    self.require(&adapted.ty, &target, base.span)?;
                    return Ok(Some((method, vec![adapted], view_consumed)));
                }
            }
        }
        let mut subject = match interface
            .as_ref()
            .map(|interface| self.symbolic_interface_evidence(&receiver.ty, interface))
            .transpose()
        {
            Ok(Some(true)) => receiver.ty.clone(),
            Ok(Some(false) | None) | Err(nir::NominalAdmissionError::Unresolved(_)) => {
                self.method_subject_view(&receiver.ty, base.span)?
            }
            Err(e) => return Err(error(expr.span, e.to_string())),
        };
        let mut depth = 0usize;
        let mut deref_steps: Vec<receiver_adaptation::Layer2Step> = Vec::new();
        let mut visited_subjects = vec![self.normalize_adaptation_key(&subject)];
        let mut terminal_reference: Option<receiver_adaptation::ReferenceStep> = None;
        let (method, consumed_clause_args) = loop {
            if let Some(method) = domain_method.take() {
                break method;
            }
            if let Some(named_decl) = named_impl_target {
                let can_deref = matches!(subject, Term::Pointer(_));
                if let Some(method) = self.selected_named_impl_method(
                    named_decl,
                    subject.clone(),
                    name.name.as_str(),
                    can_deref,
                    expr.span,
                )? {
                    break (method, false);
                }
                if let Term::Pointer(inner) = subject {
                    let next = self.method_subject_view(&inner, base.span)?;
                    self.check_deref_cycle(&mut visited_subjects, &next, depth, expr.span)?;
                    depth += 1;
                    deref_steps.push(receiver_adaptation::Layer2Step::BuiltinPtr(next.clone()));
                    subject = next;
                    continue;
                }
                return Ok(None);
            }
            let (candidate_interface, context_consumed) = match &interface {
                Some(interface) if subject == receiver.ty => (Some(interface.clone()), false),
                Some(_) => (
                    Some(self.interface_expr_for(interface_source.unwrap(), &subject)?),
                    false,
                ),
                None => match self.context_member_interface_with_args(
                    &subject,
                    name.name.as_str(),
                    clause_args,
                    expr.span,
                )? {
                    Some(resolved) => (Some(resolved.interface), resolved.consumed_clause_args),
                    None => (None, false),
                },
            };
            // Structural callable fields keep their source priority.
            if candidate_interface.is_none()
                && self.receiver_has_field(&subject, name.name.as_str(), base.span)?
            {
                return Ok(None);
            }
            let absent_at_pointer = match &candidate_interface {
                Some(interface) => {
                    self.interface_absent_at_pointer(&subject, interface, expr.span)?
                }
                None => false,
            };
            let discover = candidate_interface.is_none();
            if !absent_at_pointer {
                if let Some(method) = self.selected_method(
                    subject.clone(),
                    candidate_interface,
                    name.name.as_str(),
                    expr.span,
                )? {
                    break (method, context_consumed);
                }
            }
            if discover {
                if let Some(resolved) = self.discovered_member_interface_with_args(
                    &subject,
                    name.name.as_str(),
                    callee.hir_id,
                    clause_args,
                    expr.span,
                )? {
                    if !self.interface_absent_at_pointer(
                        &subject,
                        &resolved.interface,
                        expr.span,
                    )? {
                        if let Some(method) = self.selected_method(
                            subject.clone(),
                            Some(resolved.interface),
                            name.name.as_str(),
                            expr.span,
                        )? {
                            break (method, resolved.consumed_clause_args);
                        }
                    }
                }
            }
            if let Term::Pointer(inner) = subject {
                let next = self.method_subject_view(&inner, base.span)?;
                self.check_deref_cycle(&mut visited_subjects, &next, depth, expr.span)?;
                depth += 1;
                deref_steps.push(receiver_adaptation::Layer2Step::BuiltinPtr(next.clone()));
                subject = next;
                continue;
            }
            if interface.is_none() {
                if let Some(step) = self.query_deref_step(&subject, false, expr.span)? {
                    let next = self.method_subject_view(&step.target, base.span)?;
                    self.check_deref_cycle(&mut visited_subjects, &next, depth, expr.span)?;
                    depth += 1;
                    deref_steps.push(receiver_adaptation::Layer2Step::TraitDeref(step));
                    subject = next;
                    continue;
                }
                if let Some(ref_step) = self.query_reference_step(&subject, expr.span)? {
                    let ref_subject = self.method_subject_view(&ref_step.target, base.span)?;
                    let (ref_iface, mut ref_consumed) = match self
                        .context_member_interface_with_args(
                            &ref_subject,
                            name.name.as_str(),
                            clause_args,
                            expr.span,
                        )? {
                        Some(resolved) => (Some(resolved.interface), resolved.consumed_clause_args),
                        None => (None, false),
                    };
                    let mut ref_method = self.selected_method(
                        ref_subject.clone(),
                        ref_iface.clone(),
                        name.name.as_str(),
                        expr.span,
                    )?;
                    if ref_method.is_none() && ref_iface.is_none() {
                        if let Some(discovered) = self.discovered_member_interface_with_args(
                            &ref_subject,
                            name.name.as_str(),
                            callee.hir_id,
                            clause_args,
                            expr.span,
                        )? {
                            ref_consumed = discovered.consumed_clause_args;
                            ref_method = self.selected_method(
                                ref_subject,
                                Some(discovered.interface),
                                name.name.as_str(),
                                expr.span,
                            )?;
                        }
                    }
                    if let Some(method) = ref_method {
                        terminal_reference = Some(ref_step);
                        break (method, ref_consumed);
                    }
                }
            }
            return Ok(None);
        };
        self.check_selected_method_access(Some(&method), callee.hir_id, expr.span)?;
        let has_receiver = match &method.kind {
            K::TraitMethod {
                interface, member, ..
            } => {
                let contract = self
                    .checked_traits
                    .by_id(*interface)
                    .unwrap()
                    .methods
                    .iter()
                    .find(|m| m.declaration == *member)
                    .unwrap();
                contract.by_value_receiver || contract.by_reference_receiver
            }
            K::Function(body)
            | K::FunctionInstance {
                declaration: body, ..
            } => {
                let owner = self
                    .source_declarations
                    .owner(*body)
                    .or_else(|| self.published_local_method_templates.get(body).copied())
                    .unwrap();
                let (ItemKind::Fn(sig, _) | ItemKind::Case(sig, _)) =
                    &self.package.item(owner).unwrap().kind
                else {
                    unreachable!()
                };
                sig.params
                    .first()
                    .is_some_and(|p| matches!(p.ty.kind, TyParamKind::Itself { .. }))
            }
            _ => unreachable!(),
        };
        if !has_receiver {
            return Err(error(
                expr.span,
                "value method call requires a receiver parameter",
            ));
        }
        let Term::Function { parameters, .. } = method.ty.callable_signature() else {
            unreachable!()
        };
        // The first receiver has no preceding callee inputs. Remove that
        // telescope frame before comparing with the caller's receiver type.
        let target = parameters[0]
            .ty
            .substitute_partial(&[])
            .map_err(|e| error(base.span, e.to_string()))?;
        let target = &target;
        for (step_index, step) in deref_steps.iter().enumerate() {
            match step {
                receiver_adaptation::Layer2Step::BuiltinPtr(_) => {
                    if let Term::Pointer(inner) = &receiver.ty {
                        if matches!(
                            deref_steps.get(step_index + 1),
                            Some(receiver_adaptation::Layer2Step::BuiltinPtr(_))
                        ) {
                            receiver = n::Expr {
                                ty: (**inner).clone(),
                                source: source(base.span),
                                kind: K::ReadPointer(Box::new(receiver)),
                            };
                        }
                    }
                }
                receiver_adaptation::Layer2Step::TraitDeref(dstep) => {
                    let addr = if matches!(receiver.ty, Term::Pointer(_)) {
                        receiver
                    } else {
                        self.ensure_address_of_value(receiver, base.span)?
                    };
                    receiver = self.emit_deref_call(expr, addr, dstep)?;
                }
            }
        }
        if let Some(ref_step) = terminal_reference {
            let addr = if matches!(receiver.ty, Term::Pointer(_)) {
                receiver
            } else {
                self.ensure_address_of_value(receiver, base.span)?
            };
            receiver = self.emit_reference_call(expr, addr, &ref_step)?;
        }
        if &receiver.ty != target {
            if matches!(target, Term::Pointer(inner) if **inner == receiver.ty) {
                if let K::ReadPointer(pointer) = receiver.kind {
                    receiver = *pointer;
                } else {
                    let address = n::Expr {
                        ty: target.clone(),
                        source: source(base.span),
                        kind: K::AddressOf(Box::new(receiver)),
                    };
                    if let Some(message) = n::pointer_operation_error_in(&address, self.target) {
                        return Err(error(base.span, message));
                    }
                    receiver = address;
                }
            } else if matches!(&receiver.ty, Term::Pointer(inner) if **inner == *target) {
                if !method.ty.is_comptime_callable() {
                    receiver = if self.protocols.copy.is_some() {
                        self.emit_place_read_with_copy_check(
                            receiver,
                            base.span,
                            "by-value pointer receiver requires memory transfer contracts",
                        )?
                    } else if self.intrinsic_pointer_input(target) {
                        let Term::Pointer(inner) = &receiver.ty else {
                            unreachable!()
                        };
                        n::Expr {
                            ty: (**inner).clone(),
                            source: source(base.span),
                            kind: K::ReadPointer(Box::new(receiver)),
                        }
                    } else {
                        return Err(error(
                            base.span,
                            "by-value pointer receiver requires memory transfer contracts",
                        ));
                    };
                } else {
                    let Term::Pointer(inner) = &receiver.ty else {
                        unreachable!()
                    };
                    receiver = n::Expr {
                        ty: (**inner).clone(),
                        source: source(base.span),
                        kind: K::ReadPointer(Box::new(receiver)),
                    };
                }
            }
        }
        if !method.ty.is_comptime_callable() && matches!(receiver.kind, K::ReadPointer(_)) {
            if self.protocols.copy.is_some() {
                match self.type_copy_status(&receiver.ty, base.span)? {
                    receiver_adaptation::CopyStatus::Copy => {}
                    receiver_adaptation::CopyStatus::NotCopy => {
                        let ty = self.fmt_term(&receiver.ty);
                        return Err(error(
                            base.span,
                            format!(
                                "by-value pointer receiver requires memory transfer contracts: `{ty}` is not `Copy`"
                            ),
                        )
                        .with_code(codes::TRAIT_BOUND_UNSATISFIED));
                    }
                    receiver_adaptation::CopyStatus::Unknown => {
                        let ty = self.fmt_term(&receiver.ty);
                        return Err(context_error(
                            base.span,
                            format!(
                                "by-value pointer receiver requires memory transfer contracts: `{ty}` lacks established `Copy` evidence"
                            ),
                        )
                        .with_code(codes::TRAIT_BOUND_UNSATISFIED));
                    }
                }
            } else if !self.intrinsic_pointer_input(&receiver.ty) {
                return Err(error(
                    base.span,
                    "by-value pointer receiver requires memory transfer contracts",
                ));
            }
        }
        self.require(&receiver.ty, target, base.span)?;
        Ok(Some((method, vec![receiver], consumed_clause_args)))
    }

    fn field_could_be_callable(&self, ty: &Term) -> bool {
        let mut cursor = ty;
        let mut depth = 0usize;
        while let Term::Nominal {
            declaration,
            arguments,
        } = cursor
            && let Some(newtype) = self.newtypes.get(declaration)
            && depth < 16
        {
            depth += 1;
            let mut fuel = 1_000;
            if let Ok(inner) = newtype.representation_budgeted(arguments, &[], &mut fuel) {
                return self.field_could_be_callable(&inner);
            }
            return true;
        }
        match cursor {
            Term::Primitive(_)
            | Term::Tuple(_)
            | Term::Record(_)
            | Term::Optional(_)
            | Term::ErrorResult { .. }
            | Term::Pointer(_) => false,
            Term::Nominal { declaration, .. }
                if self.structs.contains_key(declaration)
                    || self.enums.contains_key(declaration) =>
            {
                false
            }
            _ => true,
        }
    }

    fn receiver_has_field(
        &mut self,
        subject: &Term,
        name: &str,
        span: Span,
    ) -> Result<bool, Error> {
        self.ensure_nominal_type(subject, span)?;
        let field_ty = match subject {
            Term::Nominal {
                declaration,
                arguments,
            } => {
                if let Some(definition) = self.structs.get(declaration)
                    && let Some(index) = definition
                        .fields
                        .iter()
                        .position(|(field, _)| field == name)
                {
                    let frames = self.call_input_frames();
                    Some(
                        nominal_fields::metered(&mut self.required_steps, |fuel| {
                            definition.instantiate_field_bounded(index, arguments, &frames, fuel)
                        })
                        .map_err(|e| error(span, e.to_string()))?,
                    )
                } else {
                    None
                }
            }
            Term::Record(fields) => fields
                .iter()
                .find(|(field, _)| field == name)
                .map(|(_, ty)| ty.clone()),
            _ => None,
        };
        Ok(field_ty.is_some_and(|ty| self.field_could_be_callable(&ty)))
    }
}

impl Checker<'_, '_> {
    fn check_method_contract(
        &self,
        contract: &n::MethodContract,
        interface: &n::InterfaceInstance,
        subject: &Term,
        span: Span,
    ) -> Result<(), Error> {
        if !contract.type_parameters.is_empty() {
            return Ok(());
        }
        let owner = self
            .source_declarations
            .owner(contract.declaration)
            .ok_or_else(|| error(span, "missing trait method declaration"))?;
        let arguments = self.interface_substitution(interface, subject).1;
        self.check_capabilities(owner, &arguments, span)?;
        self.check_formation_requirements(owner, &FormationInputs::ready(&arguments), span)
            .map_err(|_| error(span, "trait method precondition is not established"))
    }

    pub(super) fn check_capabilities(
        &self,
        owner: OwnerId,
        arguments: &[Term],
        span: Span,
    ) -> Result<(), Error> {
        self.check_capabilities_in_environment(
            owner,
            arguments,
            &DeclarationBindings::default(),
            &BTreeSet::new(),
            span,
        )
    }

    pub(super) fn check_capabilities_in_environment(
        &self,
        owner: OwnerId,
        arguments: &[Term],
        environment: &DeclarationBindings<Term>,
        deferred: &BTreeSet<DeclarationId>,
        span: Span,
    ) -> Result<(), Error> {
        if let Some(requirements) = self.capabilities.get(&owner) {
            for requirement in requirements {
                if (matches!(
                    self.package.item(owner).map(|item| &item.kind),
                    Some(ItemKind::Struct(_) | ItemKind::Enum(_) | ItemKind::Newtype(..))
                ) || matches!(
                    self.package.item(owner).map(|item| &item.kind),
                    Some(ItemKind::Fn(signature, _)) if signature.modifiers.is_comptime
                ) || self.normal_parameters.contains_key(&owner)
                    || self.alias_contracts.contains_key(&declaration(
                        self.package,
                        &self.package_identities,
                        owner,
                    )))
                    && deferred
                        .iter()
                        .any(|parameter| requirement.mentions_rigid(*parameter))
                {
                    // Constructors, registered alias guards and comptime
                    // function instances retain these contracts for invocation.
                    continue;
                }

                if std::iter::once(&requirement.subject)
                    .chain(&requirement.interface_arguments)
                    .any(|ty| {
                        ty.substitution_parameters()
                            .is_ok_and(|slots| !slots.is_empty())
                    })
                {
                    // Ordinary inputs are supplied by calls, not by clause
                    // instantiation. Their obligations are checked below after
                    // input preparation and retained for staged specialization.
                    let signature = self.declared_signature(owner).ok_or_else(|| {
                        error(span, "ordinary capability requires function signature")
                    })?;
                    let Term::Function { parameters, .. } = signature.callable_signature() else {
                        return Err(error(
                            span,
                            "ordinary capability requires function signature",
                        ));
                    };
                    requirement
                        .instantiate_parameters_in_scope(
                            &[],
                            &[],
                            &[parameters.iter().map(|p| p.sort).collect()],
                        )
                        .map_err(|e| error(span, e.to_string()))?;
                    continue;
                }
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
                let n::TypePredicate::Trait(requirement) = self.instantiate_formation_environment(
                    &n::TypePredicate::Trait(requirement.clone()),
                    environment,
                    span,
                )?
                else {
                    unreachable!()
                };
                let frames = self.call_input_frames();
                let requirement = self
                    .input_substitution(&self.type_parameters[&owner], arguments, &frames)
                    .and_then(|substitution| substitution.instantiate_requirement(&requirement))
                    .map_err(|e| error(span, e.to_string()))?;
                let instance = requirement.interface_instance();
                let mut incomplete_given: Option<nir::NominalAdmissionError> = None;
                match self.symbolic_interface_evidence(&requirement.subject, &instance) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e @ nir::NominalAdmissionError::Unresolved(_)) => {
                        incomplete_given = Some(e);
                    }
                    Err(e) => return Err(error(span, e.to_string())),
                }
                let mut requirement = requirement;
                requirement.subject = self.callable_input_view(&requirement.subject, span)?;
                for argument in &mut requirement.interface_arguments {
                    *argument = self.capability_argument_view(argument, span)?;
                }
                let instance = requirement.interface_instance();
                match self.symbolic_interface_evidence(&requirement.subject, &instance) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e @ nir::NominalAdmissionError::Unresolved(_)) => {
                        if incomplete_given.is_none() {
                            incomplete_given = Some(e);
                        }
                    }
                    Err(e) => return Err(error(span, e.to_string())),
                }
                // A lexical premise can discharge formation during a required
                // invocation even before implementation indexing finishes.
                // Concrete dispatch must wait for the complete candidate set.
                if self.in_required_comptime && !self.interfaces_ready {
                    return Err(error(
                        span,
                        "required comptime evaluation is waiting for the trait implementation world",
                    ));
                }
                let resolution = self
                    .resolve_trait_capability(&instance, &requirement.subject, Budget::default())
                    .map_err(|e| error(span, format!("trait bound query failed: {e}")))?;
                if !matches!(
                    resolution.selection,
                    crate::implementation::Selection::Selected(_)
                ) {
                    if let Some(given_error) = incomplete_given {
                        return Err(error(span, given_error.to_string()));
                    }
                    let pred = self.fmt_predicate(&n::TypePredicate::Trait(requirement.clone()));
                    return Err(error(
                        span,
                        format!(
                            "trait bound `{pred}` is not established: {}",
                            self.fmt_selection(&resolution.selection)
                        ),
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                    .with_primary_label(format!("trait bound `{pred}` is not satisfied")));
                }
            }
        }
        Ok(())
    }
}

impl Checker<'_, '_> {
    pub(super) fn capability_assumptions(&self) -> Vec<n::TraitRequirement> {
        let mut assumptions = if let Some(capabilities) = &self.open_instance_capabilities {
            capabilities.clone()
        } else {
            self.signature_owner
                .map(|owner| self.binder_assumptions(owner))
                .unwrap_or_default()
        };
        // Positive conjunctive type facts are local trait evidence. Do not
        // extract a branch of a disjunction or turn negative facts positive.
        let mut pending = self.context.assumptions().iter().collect::<Vec<_>>();
        let mut fuel = Budget::default().steps;
        while let Some(fact) = pending.pop() {
            if fuel == 0 {
                break;
            }
            fuel -= 1;
            match fact {
                crate::ptc::Formula::Trait(query) => {
                    let requirement = n::TraitRequirement {
                        subject: query.subject.clone(),
                        interface: query.interface,
                        interface_arguments: query.arguments.clone(),
                    };
                    if !assumptions.contains(&requirement) {
                        assumptions.push(requirement);
                    }
                }
                crate::ptc::Formula::And(parts) => pending.extend(parts),
                _ => {}
            }
        }
        if let Some(implementation) = self.initializer_implementation() {
            assumptions.extend(implementation.capabilities.iter().cloned());
        }
        if let Some(interface) = self.default_interface() {
            let requirement = n::TraitRequirement {
                interface_arguments: interface.arguments,
                interface: interface.declaration,
                subject: Term::Rigid {
                    declaration: interface.declaration,
                    sort: Sort::Type,
                },
            };
            if !assumptions.contains(&requirement) {
                assumptions.push(requirement);
            }
        }
        assumptions
    }

    pub(super) fn resolve_trait_capability(
        &self,
        interface: &n::InterfaceInstance,
        subject: &Term,
        budget: Budget,
    ) -> Result<crate::implementation::TypeResolution, nir::NominalAdmissionError> {
        self.resolve_trait_capability_metered(interface, subject, &mut { budget })
    }

    pub(super) fn resolve_trait_capability_metered(
        &self,
        interface: &n::InterfaceInstance,
        subject: &Term,
        budget: &mut Budget,
    ) -> Result<crate::implementation::TypeResolution, nir::NominalAdmissionError> {
        let assumptions = self.capability_assumptions();
        let resolved = crate::capabilities::World {
            index: &self.implementation_index,
            implementations: &self.checked_implementations,
            traits: &self.checked_traits,
            assumptions: &assumptions,
            context: &self.context,
        }
        .resolve_instance_metered(interface, subject, budget)
        .map(|r| r.types)?;
        if !matches!(
            resolved.selection,
            crate::implementation::Selection::Selected(_)
        ) && self.is_contradictory_unselected_inline()
        {
            return crate::capabilities::World {
                index: &self.implementation_index,
                implementations: &self.checked_implementations,
                traits: &self.checked_traits,
                assumptions: &assumptions,
                context: &self.declared_theory,
            }
            .resolve_instance_metered(interface, subject, budget)
            .map(|r| r.types);
        }
        Ok(resolved)
    }

    pub(super) fn resolve_inherent_capability(
        &self,
        name: &str,
        subject: &Term,
        budget: Budget,
    ) -> Result<crate::capabilities::Resolution, nir::NominalAdmissionError> {
        self.resolve_inherent_capability_with_context(name, subject, budget)
            .map(|(resolved, _)| resolved)
    }

    fn resolve_inherent_capability_with_context(
        &self,
        name: &str,
        subject: &Term,
        budget: Budget,
    ) -> Result<(crate::capabilities::Resolution, bool), nir::NominalAdmissionError> {
        let assumptions = self.capability_assumptions();
        let contradictory_dead_branch = self.is_contradictory_unselected_inline();
        if contradictory_dead_branch {
            let resolved = crate::capabilities::World {
                index: &self.implementation_index,
                implementations: &self.checked_implementations,
                traits: &self.checked_traits,
                assumptions: &assumptions,
                context: &self.declared_theory,
            }
            .resolve_inherent(&self.inherent_index, name, subject, budget)?;
            return Ok((resolved, true));
        }
        let resolved = crate::capabilities::World {
            index: &self.implementation_index,
            implementations: &self.checked_implementations,
            traits: &self.checked_traits,
            assumptions: &assumptions,
            context: &self.context,
        }
        .resolve_inherent(&self.inherent_index, name, subject, budget)?;
        Ok((resolved, false))
    }
}

impl Checker<'_, '_> {
    fn retain_method_origin(&self, method: n::Expr, mut value: n::Expr) -> n::Expr {
        if let K::TraitMethod {
            interface,
            interface_arguments,
            member,
            subject,
            ..
        } = method.kind
        {
            let K::FunctionInstance { arguments, .. } = &value.kind else {
                unreachable!()
            };
            let method_arguments = arguments[1 + interface_arguments.len()..].to_vec();
            value.kind = K::TraitMethod {
                interface,
                interface_arguments,
                member,
                subject,
                method_arguments,
            };
        }
        value
    }

    pub(super) fn contextual_method_instance(
        &mut self,
        expr: &Expr<'_>,
        method: n::Expr,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        let (owner, fixed) = self
            .method_instantiation_inputs(&method, expr.span)?
            .ok_or_else(|| error(expr.span, "method has no generic declaration"))?;
        let value = self.contextual_function_instance_with_fixed_view(
            expr,
            owner,
            fixed,
            expected,
            partial,
            Some(&method),
        )?;
        self.callable_value_view(
            self.retain_method_origin(method, value),
            expected,
            expr.span,
        )
    }

    pub(super) fn invocation_callee(&mut self, callee: &Expr<'_>) -> Result<n::Expr, Error> {
        if self.protocols.splice.is_some()
            && self.runtime_value_context()
            && matches!(
                callee.kind,
                H::Application(..)
                    | H::ExtendedApplication(..)
                    | H::Block(_)
                    | H::If(..)
                    | H::Match(..)
                    | H::When(_)
                    | H::InlineControl(_)
            )
        {
            let saved = self.comptime_callee_result.replace(callee.hir_id);
            let value = self.expr(callee, None);
            self.comptime_callee_result = saved;
            return value;
        }
        // Calling a stored comptime function does not transfer that function
        // value to runtime. Only the invocation's eventual result is spliced.
        if self.runtime_value_context() {
            if let H::ResolvedDef { def_id, .. } = callee.kind {
                if let Some(owner) = self.package.definition_owner(def_id) {
                    if matches!(
                        self.package.item(owner).map(|item| &item.kind),
                        Some(ItemKind::Const(..))
                    ) {
                        let value = if self.is_build_context(owner) {
                            self.build_context_value(callee, owner)?
                        } else {
                            self.constant_value(owner, callee.span)?
                        };
                        if self.protocols.splice.is_some() && value.ty.is_comptime_callable() {
                            // This callee is invoked during comptime; only its
                            // eventual result crosses into runtime. A runtime
                            // callable constant still goes through Splice.
                            return Ok(value);
                        }
                    }
                }
            }
        }
        if let Some(owner) = self.associated_reference_owner(callee) {
            let value = self.lexical_associated_value(owner, callee.span)?;
            return Ok(n::Expr {
                ty: value.ty.clone(),
                source: value.source,
                kind: K::Block {
                    statements: vec![],
                    result: Some(Box::new(value)),
                },
            });
        }
        if let H::NFApplication(head, arguments) = &callee.kind
            && let H::Projection(base, name) = &head.kind
        {
            if let Some((value, true)) = self.associated_projection_with_args(
                base,
                name.name.as_str(),
                Some(arguments),
                head.span,
                head.hir_id,
            )? {
                return Ok(n::Expr {
                    ty: value.ty.clone(),
                    source: value.source,
                    kind: K::Block {
                        statements: vec![],
                        result: Some(Box::new(value)),
                    },
                });
            }
            if let Some((method, true)) = self.static_method_with_args(
                base,
                name.name.as_str(),
                Some(arguments),
                head.span,
                head.hir_id,
            )? {
                return Ok(method);
            }
        }
        if let H::Projection(base, name) = &callee.kind {
            // Associated values may themselves be callable. Resolve the shared
            // member namespace before asking for a method declaration.
            if let Some(value) =
                self.associated_projection(base, name.name.as_str(), callee.span, callee.hir_id)?
            {
                // This is an ordinary stored callable, not a declaration-side
                // parameter entry. Preserve its identity inside a value scope
                // without recovering names/defaults/collectors from that ID.
                return Ok(n::Expr {
                    ty: value.ty.clone(),
                    source: value.source,
                    kind: K::Block {
                        statements: vec![],
                        result: Some(Box::new(value)),
                    },
                });
            }
            if let Some(method) =
                self.static_method(base, name.name.as_str(), callee.span, callee.hir_id)?
            {
                return Ok(method);
            }
            // A projected comptime callable is an invocation input, just like
            // a directly named one. Only its result enters runtime data flow;
            // runtime callable fields still require their selected conversion.
            let saved = self.comptime_callee_result.replace(callee.hir_id);
            let value = self.expr(callee, None);
            self.comptime_callee_result = saved;
            return value;
        }
        self.expr(callee, None)
    }
}

impl Checker<'_, '_> {
    pub(super) fn partial_callable_instance(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
        arguments: Vec<Term>,
    ) -> Result<n::Expr, Error> {
        let parameters = &self.type_parameters[&owner];
        let signature = self
            .signatures
            .get(&owner)
            .or_else(|| self.interface_signatures.get(&owner))
            .ok_or_else(|| error(expr.span, "partial callable signature is missing"))?;
        let signature = self.instantiate_input_types(
            signature,
            &parameters[..arguments.len()],
            &arguments,
            expr.span,
        )?;
        Ok(n::Expr {
            ty: self.callable_type(owner, signature),
            source: source(expr.span),
            kind: K::FunctionInstance {
                declaration: declaration(self.package, &self.package_identities, owner),
                arguments,
            },
        })
    }

    pub(super) fn partial_named_method_call(
        &mut self,
        expr: &Expr<'_>,
        callee: &Expr<'_>,
        method: &n::Expr,
        clause_args: &[Arg<'_>],
        args: &[Arg<'_>],
        prefix: &mut Option<Vec<n::Expr>>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<Option<n::Expr>, Error> {
        if !matches!(
            method.kind,
            K::FunctionInstance { .. } | K::TraitMethod { .. }
        ) {
            return Ok(None);
        }
        let Some((owner, fixed)) = self.method_instantiation_inputs(method, callee.span)? else {
            return Ok(None);
        };
        let selected_method = match &method.kind {
            K::TraitMethod {
                interface,
                interface_arguments,
                member,
                subject,
                ..
            } => Some(SelectedMethod {
                interface: *interface,
                interface_arguments: interface_arguments.clone(),
                member: *member,
                subject: subject.clone(),
            }),
            _ => None,
        };
        let receiver_types: Vec<_> = prefix
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|value| arguments::inference_type(value).cloned())
            .collect();
        let splice = method.ty.is_comptime_callable()
            && self.protocols.splice.is_some()
            && self.runtime_value_context();
        if splice {
            let value = self.with_staged_input(true, |this| {
                this.with_partial_named_call_plan_with_prefix(
                    owner,
                    clause_args,
                    expr,
                    args,
                    &receiver_types,
                    fixed,
                    None,
                    None,
                    |this, plan| {
                        let taken = prefix.take().unwrap_or_default();
                        this.generic_call_with_plan(
                            expr,
                            owner,
                            args,
                            None,
                            None,
                            taken,
                            plan,
                            selected_method,
                            CallUse::Invocation,
                        )
                    },
                )
            })?;
            return value
                .map(|value| self.deliver_comptime_result(expr, value, expected))
                .transpose();
        }
        self.with_partial_named_call_plan_with_prefix(
            owner,
            clause_args,
            expr,
            args,
            &receiver_types,
            fixed,
            expected,
            partial,
            |this, plan| {
                let taken = prefix.take().unwrap_or_default();
                this.generic_call_with_plan(
                    expr,
                    owner,
                    args,
                    expected,
                    partial,
                    taken,
                    plan,
                    selected_method,
                    CallUse::Invocation,
                )
            },
        )
    }

    pub(super) fn explicit_method_instance(
        &mut self,
        expr: &Expr<'_>,
        method: n::Expr,
        args: &[Arg<'_>],
        expected: Option<&Term>,
        allow_optional: bool,
    ) -> Result<n::Expr, Error> {
        let (owner, mut fixed) = self
            .method_instantiation_inputs(&method, expr.span)?
            .ok_or_else(|| {
                error(
                    expr.span,
                    "explicit instantiation requires a generic method",
                )
            })?;
        if allow_optional {
            if let Some(arguments) =
                self.partial_positional_clause_prefix(owner, args, &fixed, expr.span)?
            {
                let value = self.partial_callable_instance(expr, owner, arguments)?;
                return Ok(self.retain_method_origin(method, value));
            }
        }
        // Dynamic trait packets retain the member declaration, not its body.
        if matches!(
            method.kind,
            K::FunctionInstance { .. } | K::TraitMethod { .. }
        ) {
            if let Some(value) =
                self.prepared_callable_instance(expr, owner, args, &fixed, None, allow_optional)?
            {
                let value = if matches!(value.kind, K::FunctionInstance { .. }) {
                    self.retain_method_origin(method, value)
                } else {
                    value
                };
                return if allow_optional {
                    Ok(value)
                } else {
                    self.callable_value_view(value, expected, expr.span)
                };
            }
        }
        if self.has_optional_type_clauses(owner)
            || self.trait_domains(owner)?[fixed.len()..]
                .iter()
                .any(|domain| *domain != p(P::Type))
        {
            let full =
                self.type_clause_arguments_with_prefix(owner, args, None, expr.span, fixed)?;
            let value = self.function_instance(expr, owner, full, None, allow_optional)?;
            let value = self.retain_method_origin(method, value);
            return if allow_optional {
                Ok(value)
            } else {
                self.callable_value_view(value, expected, expr.span)
            };
        }
        let remaining = self.type_parameters[&owner]
            .len()
            .saturating_sub(fixed.len());
        if remaining == 0 {
            return Err(error(expr.span, "method type argument count mismatch"));
        }
        let inputs = self.expanded_type_inputs(args, remaining, expr.span)?;
        if inputs.len() != remaining {
            return Err(error(expr.span, "method type argument count mismatch"));
        }
        for (name, ty) in inputs {
            if name.is_some() {
                return Err(error(
                    expr.span,
                    "explicit type arguments currently require positional inputs",
                ));
            }
            fixed.push(ty);
        }
        let value = self.function_instance(expr, owner, fixed, None, allow_optional)?;
        let value = self.retain_method_origin(method, value);
        if allow_optional {
            Ok(value)
        } else {
            self.callable_value_view(value, expected, expr.span)
        }
    }
}

impl Checker<'_, '_> {
    #[inline(never)]
    pub(super) fn generic_trait_call(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
        callee: n::Expr,
        args: &[Arg<'_>],
        prefix: Vec<n::Expr>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        let K::TraitMethod {
            interface,
            interface_arguments,
            subject,
            method_arguments,
            member,
        } = callee.kind
        else {
            unreachable!()
        };
        let fixed = std::iter::once(subject.clone())
            .chain(interface_arguments.iter().cloned())
            .chain(method_arguments)
            .collect();
        let target = SelectedMethod {
            interface,
            interface_arguments,
            member,
            subject,
        };
        self.generic_call_with_receiver(
            expr,
            owner,
            args,
            expected,
            partial,
            prefix,
            fixed,
            Some(target),
        )
    }
}

fn comptime_phase_uses_associated(trait_definition: &n::Trait, member: DeclarationId) -> bool {
    let references = |term: &Term| {
        term.structural_terms().any(|node| match node {
            Term::AssociatedType { origin, .. } => origin.member == member,
            Term::AssociatedTypeCall(call) => call.origin.member == member,
            _ => false,
        })
    };
    trait_definition
        .methods
        .iter()
        .filter(|method| method.phase == n::TraitPhase::Comptime)
        .any(|method| method.signature.type_terms().any(references))
        || trait_definition
            .associated
            .iter()
            .filter(|assoc| assoc.phase == n::TraitPhase::Comptime)
            .any(|assoc| references(&assoc.ty))
}
