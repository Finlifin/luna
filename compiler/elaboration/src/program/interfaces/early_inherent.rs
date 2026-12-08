//! Demand a complete name-specific inherent candidate set before trait setup.
use super::*;

impl Checker<'_, '_> {
    pub(in crate::program) fn early_inherent_index(&self) -> &EarlyInherentIndex {
        self.early_inherent_index.get_or_init(|| {
            let mut inherent_const_impls: std::collections::HashMap<String, Vec<OwnerId>> =
                std::collections::HashMap::new();
            let mut inherent_method_containers: std::collections::HashMap<String, Vec<OwnerId>> =
                std::collections::HashMap::new();
            let mut unnamed_trait_impls = Vec::new();
            for (owner, info) in self.package.owners() {
                if self.comptime_fn_local_owners.contains(&owner) {
                    continue;
                }
                match &info.node.expect_item().kind {
                    ItemKind::Impl(def) => {
                        if def.trait_ref.is_none() {
                            for &member in &def.items {
                                let Some(member_item) = self.package.item(member) else {
                                    continue;
                                };
                                match member_item.kind {
                                    ItemKind::Const(..) => {
                                        let list = inherent_const_impls
                                            .entry(member_item.ident.name.as_str().to_string())
                                            .or_default();
                                        if list.last() != Some(&owner) {
                                            list.push(owner);
                                        }
                                    }
                                    ItemKind::Fn(..)
                                    | ItemKind::Case(..)
                                    | ItemKind::FnDeclaration(_) => {
                                        let list = inherent_method_containers
                                            .entry(member_item.ident.name.as_str().to_string())
                                            .or_default();
                                        if list.last() != Some(&owner) {
                                            list.push(owner);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        } else if self.package.impl_name(owner).is_none() {
                            unnamed_trait_impls.push(owner);
                        }
                    }
                    ItemKind::Struct(def) => {
                        for &member in &def.nested_items {
                            let Some(member_item) = self.package.item(member) else {
                                continue;
                            };
                            if matches!(
                                member_item.kind,
                                ItemKind::Fn(..) | ItemKind::Case(..) | ItemKind::FnDeclaration(_)
                            ) {
                                let list = inherent_method_containers
                                    .entry(member_item.ident.name.as_str().to_string())
                                    .or_default();
                                if list.last() != Some(&owner) {
                                    list.push(owner);
                                }
                            }
                        }
                    }
                    ItemKind::Enum(def) => {
                        for &member in &def.nested_items {
                            let Some(member_item) = self.package.item(member) else {
                                continue;
                            };
                            if matches!(
                                member_item.kind,
                                ItemKind::Fn(..) | ItemKind::Case(..) | ItemKind::FnDeclaration(_)
                            ) {
                                let list = inherent_method_containers
                                    .entry(member_item.ident.name.as_str().to_string())
                                    .or_default();
                                if list.last() != Some(&owner) {
                                    list.push(owner);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            EarlyInherentIndex {
                inherent_const_impls,
                inherent_method_containers,
                unnamed_trait_impls,
            }
        })
    }

    pub(super) fn early_inherent_name_available(&self, name: &str) -> bool {
        self.early_inherent_index()
            .inherent_method_containers
            .contains_key(name)
    }

    pub(super) fn early_inherent_method(
        &mut self,
        subject: Term,
        name: &str,
        allow_contextual: bool,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        if self.active_early_inherent.len() >= 64 || !self.active_early_inherent.insert(name.into())
        {
            return Err(error(
                span,
                "cyclic or excessively deep inherent method preparation",
            ));
        }
        let saved_owner = self.signature_owner;
        let saved_context = self.context.clone();
        let result = self.prepare_early_inherent_method(subject, name, allow_contextual, span);
        self.signature_owner = saved_owner;
        self.context = saved_context;
        self.active_early_inherent.remove(name);
        result
    }

    fn declared_nominal_receiver(&self, mut receiver: &Expr<'_>) -> Option<OwnerId> {
        while let H::Cast(base, _) = receiver.kind {
            receiver = base;
        }
        let head = match receiver.kind {
            H::NFApplication(head, _) => head,
            _ => receiver,
        };
        let H::ResolvedDef { def_id, .. } = head.kind else {
            return None;
        };
        let owner = self.package.definition_owner(def_id)?;
        matches!(
            self.package.item(owner)?.kind,
            ItemKind::Struct(_) | ItemKind::Enum(_) | ItemKind::Newtype(..)
        )
        .then_some(owner)
    }

    fn prepare_early_inherent_method(
        &mut self,
        subject: Term,
        name: &str,
        allow_contextual: bool,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        let context = self.context.clone();
        let query_owner = self.signature_owner;
        let mut index = crate::implementation::InherentIndex::for_builtin_packages(
            self.target,
            self.protocols
                .builtin_implementation_packages
                .iter()
                .copied(),
        );
        let mut members = BTreeMap::new();
        let mut needs_trait_world = BTreeSet::new();
        let mut comptime_only_impls = BTreeSet::new();
        // Enumerate all source declarations for this name. An incomplete world
        // must never silently choose the first currently available candidate.
        let matching_owners: Vec<OwnerId> = self
            .early_inherent_index()
            .inherent_method_containers
            .get(name)
            .cloned()
            .unwrap_or_default();
        for owner in matching_owners {
            self.required_steps = self
                .required_steps
                .checked_sub(1)
                .ok_or_else(|| error(span, "inherent method preparation budget exhausted"))?;
            let item = self.package.item(owner).unwrap();
            let candidates = match &item.kind {
                ItemKind::Impl(def) if def.trait_ref.is_none() => &def.items,
                ItemKind::Struct(def) => &def.nested_items,
                ItemKind::Enum(def) => &def.nested_items,
                _ => continue,
            };
            self.required_steps = self
                .required_steps
                .checked_sub(candidates.len() as u64)
                .ok_or_else(|| error(span, "inherent method preparation budget exhausted"))?;
            let named = candidates
                .iter()
                .copied()
                .filter(|member| {
                    self.package.item(*member).is_some_and(|item| {
                        item.ident.name.as_str() == name
                            && matches!(
                                item.kind,
                                ItemKind::Fn(..) | ItemKind::Case(..) | ItemKind::FnDeclaration(_)
                            )
                    })
                })
                .collect::<Vec<_>>();
            if named.is_empty() {
                continue;
            }
            if named.len() != 1 {
                return Err(error(item.span, "duplicate implementation member"));
            }
            if let Term::Nominal {
                declaration: requested,
                ..
            } = &subject
            {
                // Distinct declared nominal constructors stay disjoint for
                // every choice of inputs. Do not demand a different receiver's
                // defaults or trait prerequisites just to discover its head.
                let nominal_owner = match &item.kind {
                    ItemKind::Impl(def) => self.declared_nominal_receiver(def.self_ty),
                    _ => Some(owner),
                };
                if nominal_owner.is_some_and(|candidate| {
                    declaration(self.package, &self.package_identities, candidate) != *requested
                }) {
                    continue;
                }
            }
            self.signature_owner = Some(owner);
            self.context = self.binder_context(owner);
            self.ensure_contract(owner, item.span)?;
            let receiver = match &item.kind {
                ItemKind::Impl(def) => self.type_expr(def.self_ty)?,
                _ => self.nominal_self_type(owner),
            };
            if matches!(receiver, Term::NormalForm { .. }) {
                index.set_normal_form_metadata(self.normal_form_metadata());
                index.set_normal_form_results(self.normal_form_results());
            }
            let identity = declaration(self.package, &self.package_identities, owner);
            index
                .check_ownership(&receiver, identity.package)
                .map_err(|e| {
                    error(
                        item.span,
                        format!("inherent implementation admission failed: {e:?}"),
                    )
                })?;
            let mut parameters = self.type_parameters[&owner].clone();
            parameters.extend(self.nominal_capture_ids(owner));
            index
                .insert(
                    crate::implementation::InherentHead {
                        parameter_types: parameters
                            .iter()
                            .map(|id| self.trait_input_domain(*id).unwrap_or_else(|| p(P::Type)))
                            .collect(),
                        declaration: identity,
                        subject: receiver,
                        type_parameters: parameters,
                        requirements: self.requirements[&owner].clone(),
                        members: BTreeSet::from([name.into()]),
                    },
                    Budget::default(),
                )
                .map_err(|e| {
                    error(
                        item.span,
                        format!("inherent implementation admission failed: {e:?}"),
                    )
                })?;
            if self
                .capabilities
                .get(&owner)
                .is_some_and(|items| !items.is_empty())
            {
                needs_trait_world.insert(identity);
            }
            if matches!(
                &item.kind,
                ItemKind::Impl(def) if def.phase == hir::ImplementationPhase::Comptime
            ) {
                comptime_only_impls.insert(identity);
            }
            members.insert(identity, named[0]);
        }
        for (id, domain) in self.implementation_index.parameter_domains() {
            index
                .register_parameter_domain(*id, domain.clone())
                .map_err(|message| error(span, message))?;
        }
        index.set_nominal_layouts(
            self.structs.values_snapshot(),
            self.enums.values_snapshot(),
            self.newtypes.values_snapshot(),
        );
        index.set_normal_form_metadata(self.normal_form_metadata());
        index.set_normal_form_results(self.normal_form_results());
        // Preparing a candidate may discover List after the caller's context
        // was saved. Refresh its checked head metadata without importing the
        // candidate's binder assumptions into the caller's proof context.
        self.context = context;
        self.refresh_list_inference_metadata();
        let context = self.context.clone();
        index
            .check_coherence(&self.nominal_context(), Budget::default())
            .map_err(|message| error(span, message))?;
        let query_context = if self.in_unselected_inline
            && matches!(
                context.prove(
                    crate::ptc::Formula::Not(Box::new(crate::ptc::Formula::equal(
                        p(P::Bool),
                        p(P::Bool),
                    ))),
                    Budget::default(),
                ),
                crate::ptc::Outcome::Entailed(_)
            ) {
            &self.declared_theory
        } else {
            &context
        };
        let resolution = index
            .resolve_types(name, &subject, query_context, Budget::default())
            .map_err(|e| error(span, format!("inherent method query failed: {e:?}")))?;
        // Assess every possible receiver first. Trait evidence can only
        // restrict a head that already matches; it cannot revive a head
        // excluded by receiver matching. Pending heads must still wait.
        if resolution.assessments.iter().any(|(id, assessment)| {
            needs_trait_world.contains(id)
                && assessment.applicability() != crate::implementation::Applicability::Excluded
        }) {
            return Err(error(
                span,
                "required comptime evaluation is waiting for the trait implementation world",
            ));
        }
        let selected = match resolution.selection {
            crate::implementation::Selection::NoApplicableCandidate => return Ok(None),
            crate::implementation::Selection::Selected(id) => id,
            other => {
                return Err(error(
                    span,
                    format!("inherent method applicability is unresolved: {other}"),
                ));
            }
        };
        let Some(crate::implementation::TypeAssessment::Applicable(evidence)) =
            resolution.assessments.get(&selected)
        else {
            return Err(error(
                span,
                "selected inherent implementation has no type evidence",
            ));
        };
        index
            .verify_evidence(name, evidence, &subject, query_context, Budget::default())
            .map_err(|e| error(span, format!("inherent method evidence replay failed: {e}")))?;
        let method = members[&selected];
        if comptime_only_impls.contains(&selected) && !self.comptime_member_context() {
            return Err(error(
                span,
                "comptime inherent implementation requires comptime context",
            ));
        }
        self.signature_owner = query_owner;
        self.context = context.clone();
        if self.is_data_consumer(method) {
            self.ensure_data_consumer(method, span)?;
        } else if !self.is_code_generator(method) && !self.is_pattern_generator(method) {
            self.ensure_signature(method, span)?;
        }
        self.ensure_contract(method, span)?;
        if self
            .capabilities
            .get(&method)
            .is_some_and(|items| !items.is_empty())
        {
            return Err(error(
                span,
                "required comptime evaluation is waiting for the trait implementation world",
            ));
        }
        self.context = context;
        self.inherent_method_value(
            method,
            evidence.type_arguments.clone(),
            allow_contextual,
            span,
        )
    }

    pub(in crate::program) fn inherent_constant(
        &mut self,
        subject: Term,
        name: &str,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        let _t = crate::timings::detail("inner.inherent_constant");
        if !self
            .early_inherent_index()
            .inherent_const_impls
            .contains_key(name)
        {
            return Ok(None);
        }
        let guard_key = format!("const:{name}");
        if self.active_early_inherent.len() >= 64
            || !self.active_early_inherent.insert(guard_key.clone())
        {
            return Err(error(
                span,
                "cyclic or excessively deep inherent constant preparation",
            ));
        }
        let saved_owner = self.signature_owner;
        let saved_context = self.context.clone();
        let result = self.prepare_inherent_constant(subject, name, span);
        self.signature_owner = saved_owner;
        self.context = saved_context;
        self.active_early_inherent.remove(&guard_key);
        result
    }

    fn prepare_inherent_constant(
        &mut self,
        subject: Term,
        name: &str,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        let context = self.context.clone();
        let query_owner = self.signature_owner;
        let mut index = crate::implementation::InherentIndex::for_builtin_packages(
            self.target,
            self.protocols
                .builtin_implementation_packages
                .iter()
                .copied(),
        );
        let mut members: BTreeMap<DeclarationId, (OwnerId, OwnerId)> = BTreeMap::new();
        let mut comptime_only_impls = BTreeSet::new();
        let matching_impls: Vec<OwnerId> = self
            .early_inherent_index()
            .inherent_const_impls
            .get(name)
            .cloned()
            .unwrap_or_default();
        for owner in matching_impls {
            let item = self.package.item(owner).unwrap();
            let ItemKind::Impl(def) = &item.kind else {
                continue;
            };
            let named = def
                .items
                .iter()
                .copied()
                .filter(|member| {
                    self.package.item(*member).is_some_and(|item| {
                        item.ident.name.as_str() == name && matches!(item.kind, ItemKind::Const(..))
                    })
                })
                .collect::<Vec<_>>();
            if named.is_empty() {
                continue;
            }
            if named.len() != 1 {
                return Err(error(item.span, "duplicate implementation member"));
            }
            if let Term::Nominal {
                declaration: requested,
                ..
            } = &subject
            {
                let nominal_owner = self.declared_nominal_receiver(def.self_ty);
                if nominal_owner.is_some_and(|candidate| {
                    declaration(self.package, &self.package_identities, candidate) != *requested
                }) {
                    continue;
                }
            }
            self.signature_owner = Some(owner);
            self.context = self.binder_context(owner);
            self.ensure_contract(owner, item.span)?;
            let receiver = self.type_expr(def.self_ty)?;
            if matches!(receiver, Term::NormalForm { .. }) {
                index.set_normal_form_metadata(self.normal_form_metadata());
                index.set_normal_form_results(self.normal_form_results());
            }
            let identity = declaration(self.package, &self.package_identities, owner);
            index
                .check_ownership(&receiver, identity.package)
                .map_err(|e| {
                    error(
                        item.span,
                        format!("inherent implementation admission failed: {e:?}"),
                    )
                })?;
            let mut parameters = self.type_parameters[&owner].clone();
            parameters.extend(self.nominal_capture_ids(owner));
            index
                .insert(
                    crate::implementation::InherentHead {
                        parameter_types: parameters
                            .iter()
                            .map(|id| self.trait_input_domain(*id).unwrap_or_else(|| p(P::Type)))
                            .collect(),
                        declaration: identity,
                        subject: receiver,
                        type_parameters: parameters,
                        requirements: self.requirements[&owner].clone(),
                        members: BTreeSet::from([name.into()]),
                    },
                    Budget::default(),
                )
                .map_err(|e| {
                    error(
                        item.span,
                        format!("inherent implementation admission failed: {e:?}"),
                    )
                })?;
            if def.phase == hir::ImplementationPhase::Comptime {
                comptime_only_impls.insert(identity);
            }
            members.insert(identity, (owner, named[0]));
        }
        for (id, domain) in self.implementation_index.parameter_domains() {
            index
                .register_parameter_domain(*id, domain.clone())
                .map_err(|message| error(span, message))?;
        }
        index.set_nominal_layouts(
            self.structs.values_snapshot(),
            self.enums.values_snapshot(),
            self.newtypes.values_snapshot(),
        );
        index.set_normal_form_metadata(self.normal_form_metadata());
        index.set_normal_form_results(self.normal_form_results());
        self.context = context;
        self.refresh_list_inference_metadata();
        let context = self.context.clone();
        index
            .check_coherence(&self.nominal_context(), Budget::default())
            .map_err(|message| error(span, message))?;
        let resolution = index
            .resolve_types(name, &subject, &context, Budget::default())
            .map_err(|e| error(span, format!("inherent constant query failed: {e:?}")))?;
        let selected = match resolution.selection {
            crate::implementation::Selection::NoApplicableCandidate => return Ok(None),
            crate::implementation::Selection::Selected(id) => id,
            other => {
                return Err(error(
                    span,
                    format!("inherent constant applicability is unresolved: {other}"),
                ));
            }
        };
        let Some(crate::implementation::TypeAssessment::Applicable(evidence)) =
            resolution.assessments.get(&selected)
        else {
            return Err(error(
                span,
                "selected inherent implementation has no type evidence",
            ));
        };
        index
            .verify_evidence(name, evidence, &subject, &context, Budget::default())
            .map_err(|e| error(span, format!("inherent constant evidence replay failed: {e}")))?;
        let (impl_owner, const_owner) = members[&selected];
        if comptime_only_impls.contains(&selected) && !self.comptime_member_context() {
            return Err(error(
                span,
                "comptime inherent implementation requires comptime context",
            ));
        }
        self.signature_owner = query_owner;
        self.context = context;
        if evidence.type_arguments.is_empty() {
            self.constant_value(const_owner, span).map(Some)
        } else {
            let mut parameters = self.type_parameters[&impl_owner].clone();
            parameters.extend(self.nominal_capture_ids(impl_owner));
            let saved_substitution = self.alias_substitution.clone();
            self.alias_substitution.extend(
                parameters
                    .into_iter()
                    .zip(evidence.type_arguments.iter().cloned().map(std::sync::Arc::new)),
            );
            let value = self.constant_value(const_owner, span);
            self.alias_substitution = saved_substitution;
            value.map(Some)
        }
    }

    pub(super) fn early_trait_method(
        &mut self,
        subject: Term,
        interface: n::InterfaceInstance,
        name: &str,
        allow_contextual: bool,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        let key = format!(
            "\0trait:{}:{}:{name}",
            interface.declaration.package, interface.declaration.local
        );
        if self.active_early_inherent.len() >= 64 || !self.active_early_inherent.insert(key.clone())
        {
            return Err(error(
                span,
                "required comptime evaluation is waiting for the trait implementation world",
            ));
        }
        let saved_owner = self.signature_owner;
        let saved_context = self.context.clone();
        let result = self.prepare_early_trait_method(
            subject,
            interface,
            name,
            allow_contextual,
            span,
        );
        self.signature_owner = saved_owner;
        self.context = saved_context;
        self.active_early_inherent.remove(&key);
        result
    }

    fn declared_trait_head(&self, mut trait_ref: &Expr<'_>) -> Option<DeclarationId> {
        loop {
            match &trait_ref.kind {
                H::Cast(base, _) => trait_ref = base,
                H::NFApplication(head, _) => trait_ref = head,
                H::ResolvedDef { def_id, .. } => {
                    let owner = self.package.definition_owner(*def_id)?;
                    return matches!(self.package.item(owner)?.kind, ItemKind::Trait(_))
                        .then(|| declaration(self.package, &self.package_identities, owner));
                }
                _ => return None,
            }
        }
    }

    fn prepare_early_trait_method(
        &mut self,
        subject: Term,
        interface: n::InterfaceInstance,
        name: &str,
        allow_contextual: bool,
        span: Span,
    ) -> Result<Option<n::Expr>, Error> {
        let waiting = || {
            error(
                span,
                "required comptime evaluation is waiting for the trait implementation world",
            )
        };
        let Some(trait_owner) = self.source_declarations.owner(interface.declaration) else {
            return Err(waiting());
        };
        let Some(trait_item) = self.package.item(trait_owner) else {
            return Err(waiting());
        };
        let ItemKind::Trait(trait_def) = &trait_item.kind else {
            return Err(waiting());
        };
        let trait_comptime_only = trait_def.comptime_only;
        let trait_member = trait_def.items.iter().copied().find(|member| {
            self.package
                .item(*member)
                .is_some_and(|item| item.ident.name.as_str() == name)
        });
        let Some(trait_member) = trait_member else {
            // Supertrait lookup requires the complete trait hierarchy.
            return Err(waiting());
        };
        let trait_member_item = self.package.item(trait_member).unwrap();
        if matches!(trait_member_item.kind, ItemKind::Associated(_)) {
            return Ok(None);
        }
        let default_method = matches!(
            trait_member_item.kind,
            ItemKind::Fn(..) | ItemKind::Case(..)
        )
        .then_some(trait_member);
        let known_member_phase = self.member_phases.get(&trait_member).copied();

        let context = self.context.clone();
        let query_owner = self.signature_owner;
        let mut index = crate::implementation::Index::for_builtin_packages(
            self.target,
            self.protocols
                .builtin_implementation_packages
                .iter()
                .copied(),
        );
        for (id, domain) in self.implementation_index.parameter_domains() {
            index
                .register_parameter_domain(*id, domain.clone())
                .map_err(|message| error(span, message))?;
        }
        let mut phase_members: BTreeMap<(DeclarationId, bool), OwnerId> = BTreeMap::new();
        let mut phase_seen: BTreeSet<(DeclarationId, bool)> = BTreeSet::new();
        let mut needs_trait_world = BTreeSet::new();
        let mut impl_count = 0usize;

        let candidate_impls = self.early_inherent_index().unnamed_trait_impls.clone();
        for owner in candidate_impls {
            let item = self.package.item(owner).unwrap();
            let ItemKind::Impl(def) = &item.kind else {
                continue;
            };
            let Some(trait_ref) = def.trait_ref else {
                continue;
            };
            if self
                .declared_trait_head(trait_ref)
                .is_some_and(|head| head != interface.declaration)
            {
                continue;
            }
            self.required_steps = self
                .required_steps
                .checked_sub(1)
                .ok_or_else(|| error(span, "early trait method preparation budget exhausted"))?;

            self.signature_owner = Some(owner);
            self.context = self.binder_context(owner);
            self.ensure_contract(owner, item.span)?;
            let impl_subject = self.type_expr(def.self_ty)?;
            let impl_instance = self.interface_expr_for(trait_ref, &impl_subject)?;
            if impl_instance.declaration != interface.declaration {
                continue;
            }
            if matches!(impl_subject, Term::NormalForm { .. }) {
                index.set_normal_form_metadata(self.normal_form_metadata());
                index.set_normal_form_results(self.normal_form_results());
            }
            let mut parameters = self.type_parameters[&owner].clone();
            parameters.extend(self.nominal_capture_ids(owner));
            let own = declaration(self.package, &self.package_identities, owner);
            let head = crate::implementation::ImplementationHead {
                parameter_types: self
                    .trait_parameter_types
                    .get(&owner)
                    .cloned()
                    .unwrap_or_default(),
                declaration: own,
                interface: Some(interface.declaration),
                subject: impl_subject,
                type_parameters: parameters,
                interface_arguments: impl_instance.arguments,
                requirements: self.requirements[&owner].clone(),
            };
            let phase = def.phase;
            let is_comptime_phase = phase == hir::ImplementationPhase::Comptime;
            let relationship = index
                .insert_phase(head, phase, Budget::default())
                .map_err(|e| {
                    error(
                        item.span,
                        format!(
                            "implementation admission failed: {}",
                            self.fmt_impl_error(&e)
                        ),
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                })?;
            impl_count += 1;
            phase_seen.insert((relationship, is_comptime_phase));
            if self
                .capabilities
                .get(&owner)
                .is_some_and(|items| !items.is_empty())
            {
                needs_trait_world.insert(relationship);
            }
            let named = def
                .items
                .iter()
                .copied()
                .filter(|member| {
                    self.package.item(*member).is_some_and(|m| {
                        m.ident.name.as_str() == name
                            && matches!(
                                m.kind,
                                ItemKind::Fn(..) | ItemKind::Case(..) | ItemKind::FnDeclaration(_)
                            )
                    })
                })
                .collect::<Vec<_>>();
            if named.len() > 1 {
                return Err(error(item.span, "duplicate implementation member"));
            }
            if let Some(&method_owner) = named.first() {
                phase_members.insert((relationship, is_comptime_phase), method_owner);
            }
        }
        if impl_count == 0 {
            return Err(waiting());
        }
        for (id, domain) in self.implementation_index.parameter_domains() {
            index
                .register_parameter_domain(*id, domain.clone())
                .map_err(|message| error(span, message))?;
        }
        index.set_nominal_layouts(
            self.structs.values_snapshot(),
            self.enums.values_snapshot(),
            self.newtypes.values_snapshot(),
        );
        index.set_normal_form_metadata(self.normal_form_metadata());
        index.set_normal_form_results(self.normal_form_results());
        self.context = context;
        self.refresh_list_inference_metadata();
        let context = self.context.clone();
        let coherence_context = self.nominal_context();
        let mut coherence_budget = Budget::default();
        let max_pairs = impl_count.saturating_mul(impl_count.saturating_sub(1)) / 2;
        coherence_budget.steps = coherence_budget
            .steps
            .max(max_pairs.saturating_mul(2).saturating_add(100_000));
        let empty_verified = BTreeSet::new();
        let coherence = index.check_type_coherence_by_interface_skipping(
            &coherence_context,
            &empty_verified,
            coherence_budget,
        );
        if !index.verify_type_coherence_by_interface_skipping(
            &coherence,
            &coherence_context,
            &empty_verified,
            coherence_budget,
        ) {
            return Err(waiting());
        }
        let query_context = if self.in_unselected_inline
            && matches!(
                context.prove(
                    crate::ptc::Formula::Not(Box::new(crate::ptc::Formula::equal(
                        p(P::Bool),
                        p(P::Bool),
                    ))),
                    Budget::default(),
                ),
                crate::ptc::Outcome::Entailed(_)
            ) {
            &self.declared_theory
        } else {
            &context
        };
        let resolution = index
            .resolve_types(
                interface.declaration,
                &interface.arguments,
                &subject,
                query_context,
                Budget::default(),
            )
            .map_err(|_| waiting())?;
        if resolution.assessments.iter().any(|(id, assessment)| {
            needs_trait_world.contains(id)
                && assessment.applicability() != crate::implementation::Applicability::Excluded
        }) {
            return Err(waiting());
        }
        let selected = match resolution.selection {
            crate::implementation::Selection::Selected(id) => id,
            _ => return Err(waiting()),
        };
        let Some(crate::implementation::TypeAssessment::Applicable(evidence)) =
            resolution.assessments.get(&selected)
        else {
            return Err(waiting());
        };
        let required_comptime_phase = if trait_comptime_only {
            Some(true)
        } else {
            known_member_phase.map(|phase| phase == n::TraitPhase::Comptime)
        };
        let method = match required_comptime_phase {
            Some(is_comptime) => {
                if !phase_seen.contains(&(selected, is_comptime)) {
                    return Err(error(
                        span,
                        format!(
                            "selected implementation lacks {} trait phase",
                            if is_comptime { "comptime" } else { "runtime" }
                        ),
                    ));
                }
                phase_members
                    .get(&(selected, is_comptime))
                    .copied()
                    .or(default_method)
            }
            None => {
                if self.comptime_member_context() {
                    phase_members
                        .get(&(selected, true))
                        .copied()
                        .or_else(|| phase_members.get(&(selected, false)).copied())
                        .or(default_method)
                } else {
                    phase_members
                        .get(&(selected, false))
                        .copied()
                        .or(default_method)
                }
            }
        };
        let Some(method) = method else {
            return Err(waiting());
        };
        self.signature_owner = query_owner;
        self.context = context.clone();
        if self.is_data_consumer(method) {
            self.ensure_data_consumer(method, span)?;
        } else if !self.is_code_generator(method) && !self.is_pattern_generator(method) {
            self.ensure_signature(method, span)?;
        }
        self.ensure_contract(method, span)?;
        if self
            .capabilities
            .get(&method)
            .is_some_and(|items| !items.is_empty())
        {
            return Err(waiting());
        }
        self.context = context;
        self.inherent_method_value(
            method,
            evidence.type_arguments.clone(),
            allow_contextual,
            span,
        )
    }
}
