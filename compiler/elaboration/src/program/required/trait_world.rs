//! Project a coherent implementation world onto the code a required root can
//! observe. Keep completed associated data for type theory and method links
//! for slot checking; only compatible initializer programs enter this source.
use super::*;

pub(super) struct TraitWorld {
    pub(super) traits: nir::SharedVec<n::Trait>,
    pub(super) implementations: nir::SharedVec<n::Implementation>,
    pub(super) method_links: Vec<n::MethodLink>,
}

impl Checker<'_, '_> {
    pub(super) fn required_trait_world(
        &mut self,
        retained: &BTreeSet<Dependency>,
        span: Span,
    ) -> Result<TraitWorld, Error> {
        let mut unchecked_trait_methods: BTreeMap<DeclarationId, BTreeSet<DeclarationId>> =
            BTreeMap::new();
        for dep in retained {
            let (member, is_method) = match dep {
                Dependency::InterfaceMember(Member::Associated(member)) => (*member, false),
                Dependency::InterfaceMember(Member::Method(member)) => (*member, true),
                _ => continue,
            };
            let Some(member_owner) = self.associated_owner(member) else {
                continue;
            };
            let Some(trait_owners) = self.trait_memberships.get(&member_owner) else {
                continue;
            };
            for &trait_owner in trait_owners {
                let decl = declaration(self.package, &self.package_identities, trait_owner);
                if self.checked_traits.by_id(decl).is_none() {
                    let entry = unchecked_trait_methods.entry(decl).or_default();
                    if is_method {
                        entry.insert(member);
                    }
                }
            }
        }
        let mut synthesized_traits = Vec::new();
        if !unchecked_trait_methods.is_empty() {
            let mut visited = BTreeSet::new();
            let mut pending: Vec<(DeclarationId, BTreeSet<DeclarationId>)> =
                unchecked_trait_methods.into_iter().collect();
            while let Some((decl, needed_methods)) = pending.pop() {
                if !visited.insert(decl) || self.checked_traits.by_id(decl).is_some() {
                    continue;
                }
                if let Some(contract) =
                    self.declaration_trait_contract(decl, &needed_methods, span)?
                {
                    for parent in &contract.parents {
                        if !visited.contains(&parent.declaration)
                            && self.checked_traits.by_id(parent.declaration).is_none()
                        {
                            pending.push((parent.declaration, BTreeSet::new()));
                        }
                    }
                    synthesized_traits.push(contract);
                }
            }
        }
        let mut retained_methods = Vec::new();
        let mut retained_assoc_inits = Vec::new();
        for dep in retained {
            match dep {
                Dependency::InterfaceMember(Member::Method(id)) => retained_methods.push(*id),
                Dependency::ImplementationMember {
                    implementation,
                    member: Member::Associated(id),
                } => retained_assoc_inits.push((*implementation, *id)),
                _ => {}
            }
        }
        let has_retained_methods = !retained_methods.is_empty();
        let has_retained_assoc_inits = !retained_assoc_inits.is_empty();
        if !has_retained_methods && !has_retained_assoc_inits && synthesized_traits.is_empty() {
            let (implementations, total_inits) =
                self.checked_implementations.base_required_snapshot();
            self.required_steps = self
                .required_steps
                .checked_sub(total_inits as u64)
                .ok_or_else(|| {
                    error(
                        span,
                        "required associated program directory budget exhausted",
                    )
                })?;
            return Ok(TraitWorld {
                traits: self.base_required_traits(),
                implementations,
                method_links: Vec::new(),
            });
        }

        // Fast path: reuse a cached filtered `(SharedVec<Trait>, SharedVec<Implementation>)`
        // snapshot when no unsynthesized traits are added and the retained method/initializer
        // filter matches a prior query. Preserving `SharedVec` identity keeps downstream
        // `Weak`-keyed caches warm across repeated comptime evaluations.
        if synthesized_traits.is_empty() {
            let mut retained_default_defs = Vec::new();
            if has_retained_methods {
                for dep in retained {
                    if let Dependency::Definition(id) = dep {
                        retained_default_defs.push(*id);
                    }
                }
            }
            let traits_ptr = std::sync::Arc::as_ptr(&self.checked_traits);
            let cached_hit = {
                let mut cache = self.checked_implementations.filtered_required.write().unwrap();
                let pos = cache.iter().position(|entry| {
                    std::ptr::eq(entry.traits_weak.as_ptr(), traits_ptr)
                        && entry.traits_weak.strong_count() > 0
                        && entry.retained_methods == retained_methods
                        && entry.retained_assoc_inits == retained_assoc_inits
                        && entry.retained_default_defs == retained_default_defs
                });
                pos.map(|idx| {
                    if idx + 1 < cache.len() {
                        let last = cache.len() - 1;
                        cache.swap(idx, last);
                        let entry = &cache[last];
                        (
                            entry.traits.clone(),
                            entry.implementations.clone(),
                            entry.targets.clone(),
                            entry.total_inits,
                        )
                    } else {
                        let entry = &cache[idx];
                        (
                            entry.traits.clone(),
                            entry.implementations.clone(),
                            entry.targets.clone(),
                            entry.total_inits,
                        )
                    }
                })
            };
            if let Some((traits, implementations, targets, total_inits)) = cached_hit {
                self.required_steps = self
                    .required_steps
                    .checked_sub(total_inits as u64)
                    .ok_or_else(|| {
                        error(
                            span,
                            "required associated program directory budget exhausted",
                        )
                    })?;
                let method_links = targets
                    .into_iter()
                    .filter(|id| !retained.contains(&Dependency::Definition(*id)))
                    .map(|id| self.required_method_link(id, span))
                    .collect::<Result<_, _>>()?;
                return Ok(TraitWorld {
                    traits,
                    implementations,
                    method_links,
                });
            }

            let mut method_names = BTreeMap::new();
            let mut traits = if !has_retained_methods {
                self.base_required_traits()
            } else {
                let mut traits = Vec::with_capacity(self.checked_traits.len());
                for interface in self.checked_traits.iter() {
                    let mut methods = Vec::new();
                    for method in &interface.methods {
                        if retained.contains(&Dependency::InterfaceMember(Member::Method(
                            method.declaration,
                        ))) {
                            method_names
                                .entry(interface.declaration)
                                .or_insert_with(BTreeSet::new)
                                .insert(method.name.as_str());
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
                nir::SharedVec::from_vec(traits)
            };

            let mut implementations = Vec::with_capacity(self.checked_implementations.len());
            let mut targets = BTreeSet::new();
            let mut total_inits = 0usize;
            for row in &self.checked_implementations {
                let names = row.interface.and_then(|id| method_names.get(&id));
                let mut methods = Vec::new();
                for (name, body) in &row.methods {
                    if names.is_some_and(|names| names.contains(name.as_str())) {
                        targets.insert(*body);
                        methods.push((name.clone(), *body));
                    }
                }
                let mut associated_initializers = Vec::new();
                total_inits = total_inits.saturating_add(row.associated_initializers.len());
                self.required_steps = self
                    .required_steps
                    .checked_sub(row.associated_initializers.len() as u64)
                    .ok_or_else(|| {
                        error(
                            span,
                            "required associated program directory budget exhausted",
                        )
                    })?;
                if has_retained_assoc_inits {
                    for (member, program) in &row.associated_initializers {
                        if retained.contains(&Dependency::ImplementationMember {
                            implementation: row.declaration,
                            member: Member::Associated(*member),
                        }) {
                            associated_initializers.push((*member, program.clone()));
                        }
                    }
                }
                implementations.push(n::Implementation {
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
                    associated_initializers,
                    methods,
                });
            }
            if has_retained_methods {
                for method in traits
                    .iter_mut()
                    .flat_map(|interface| &mut interface.methods)
                {
                    if method.default.is_some_and(|id| {
                        !targets.contains(&id) && !retained.contains(&Dependency::Definition(id))
                    }) {
                        method.default = None;
                    }
                }
            }
            let implementations = nir::SharedVec::from_vec(implementations);
            let targets_vec: Vec<DeclarationId> = targets.into_iter().collect();
            {
                let mut cache = self.checked_implementations.filtered_required.write().unwrap();
                const MAX_FILTERED_CACHE: usize = 64;
                if cache.len() >= MAX_FILTERED_CACHE {
                    cache.remove(0);
                }
                cache.push(FilteredRequiredEntry {
                    traits_weak: std::sync::Arc::downgrade(&self.checked_traits),
                    retained_methods,
                    retained_assoc_inits,
                    retained_default_defs,
                    traits: traits.clone(),
                    implementations: implementations.clone(),
                    targets: targets_vec.clone(),
                    total_inits,
                });
            }
            let method_links = targets_vec
                .into_iter()
                .filter(|id| !retained.contains(&Dependency::Definition(*id)))
                .map(|id| self.required_method_link(id, span))
                .collect::<Result<_, _>>()?;
            return Ok(TraitWorld {
                traits,
                implementations,
                method_links,
            });
        }

        let mut method_names = BTreeMap::new();
        let mut traits = if !has_retained_methods && synthesized_traits.is_empty() {
            self.base_required_traits()
        } else {
            let mut traits =
                Vec::with_capacity(self.checked_traits.len() + synthesized_traits.len());
            for interface in self.checked_traits.iter() {
                let mut methods = Vec::new();
                for method in &interface.methods {
                    if retained.contains(&Dependency::InterfaceMember(Member::Method(
                        method.declaration,
                    ))) {
                        method_names
                            .entry(interface.declaration)
                            .or_insert_with(BTreeSet::new)
                            .insert(method.name.as_str());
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
            traits.extend(synthesized_traits);
            nir::SharedVec::from_vec(traits)
        };

        let mut implementations = Vec::with_capacity(self.checked_implementations.len());
        let mut targets = BTreeSet::new();
        for row in &self.checked_implementations {
            let names = row.interface.and_then(|id| method_names.get(&id));
            let mut methods = Vec::new();
            for (name, body) in &row.methods {
                if names.is_some_and(|names| names.contains(name.as_str())) {
                    targets.insert(*body);
                    methods.push((name.clone(), *body));
                }
            }
            let mut associated_initializers = Vec::new();
            self.required_steps = self
                .required_steps
                .checked_sub(row.associated_initializers.len() as u64)
                .ok_or_else(|| {
                    error(
                        span,
                        "required associated program directory budget exhausted",
                    )
                })?;
            if has_retained_assoc_inits {
                for (member, program) in &row.associated_initializers {
                    if retained.contains(&Dependency::ImplementationMember {
                        implementation: row.declaration,
                        member: Member::Associated(*member),
                    }) {
                        associated_initializers.push((*member, program.clone()));
                    }
                }
            }
            implementations.push(n::Implementation {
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
                associated_initializers,
                methods,
            });
        }
        if has_retained_methods {
            for method in traits
                .iter_mut()
                .flat_map(|interface| &mut interface.methods)
            {
                if method.default.is_some_and(|id| {
                    !targets.contains(&id) && !retained.contains(&Dependency::Definition(id))
                }) {
                    method.default = None;
                }
            }
        }
        let method_links = targets
            .into_iter()
            .filter(|id| !retained.contains(&Dependency::Definition(*id)))
            .map(|id| self.required_method_link(id, span))
            .collect::<Result<_, _>>()?;
        Ok(TraitWorld {
            traits,
            implementations: nir::SharedVec::from_vec(implementations),
            method_links,
        })
    }

    fn required_method_link(
        &mut self,
        id: DeclarationId,
        span: Span,
    ) -> Result<n::MethodLink, Error> {
        let (source, phase, is_quote, parameters) =
            if let Some(function) = self.generated_functions.declaration(id) {
                (
                    function.source,
                    function.phase,
                    false,
                    &function.type_parameters,
                )
            } else {
                let owner = self
                    .source_declarations
                    .owner(id)
                    .ok_or_else(|| error(span, "implementation method declaration is missing"))?;
                let item = self
                    .package
                    .item(owner)
                    .expect("indexed source declaration");
                let ItemKind::Fn(signature, _) = &item.kind else {
                    return Err(error(span, "implementation method is not a function"));
                };
                (
                    source(item.span),
                    function_bodies::phase(&signature.modifiers),
                    signature.modifiers.is_quote,
                    &self.type_parameters[&owner],
                )
            };
        self.required_steps = self
            .required_steps
            .checked_sub(1 + parameters.len() as u64)
            .ok_or_else(|| error(span, "implementation method link budget exhausted"))?;
        Ok(n::MethodLink {
            source,
            declaration: id,
            phase,
            is_quote,
            type_parameters: parameters.clone(),
        })
    }
}
