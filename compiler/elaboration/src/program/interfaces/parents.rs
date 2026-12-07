use super::*;
use std::collections::HashSet;

#[derive(Clone, Debug)]
pub(in crate::program) struct ResolvedMemberInterface {
    pub(in crate::program) interface: n::InterfaceInstance,
    /// `true` when the projection's trailing `<...>` clause arguments were
    /// consumed to instantiate the open parameterized trait declaration;
    /// `false` when they remain available for the member's own clause params.
    pub(in crate::program) consumed_clause_args: bool,
}

impl Checker<'_, '_> {
    /// Classify an explicit method view by declaration identity, not by the
    /// spelling of a Type producer or the shape of its application syntax.
    pub(in crate::program) fn is_trait_view_target(&self, expr: &Expr<'_>) -> bool {
        let head = match expr.kind {
            H::NFApplication(head, _) => head,
            _ => expr,
        };
        let H::ResolvedDef { def_id, .. } = head.kind else {
            return false;
        };
        self.package
            .definition_owner(def_id)
            .and_then(|owner| self.package.item(owner))
            .is_some_and(|item| matches!(item.kind, ItemKind::Trait(_)))
    }

    /// Resolve an explicit `.as(named_impl)` view target to its named
    /// implementation owner and canonical [`DeclarationId`].
    pub(in crate::program) fn named_impl_view_target(
        &self,
        expr: &Expr<'_>,
    ) -> Option<(OwnerId, DeclarationId)> {
        let head = match expr.kind {
            H::NFApplication(head, _) => head,
            _ => expr,
        };
        let H::ResolvedDef { def_id, .. } = head.kind else {
            return None;
        };
        let owner = self.package.definition_owner(def_id)?;
        if self.package.impl_name(owner).is_some()
            && matches!(
                self.package.item(owner).map(|item| &item.kind),
                Some(ItemKind::Impl(_))
            )
        {
            let decl = declaration(self.package, &self.package_identities, owner);
            return Some((owner, decl));
        }
        None
    }

    pub(in crate::program) fn interface_expr_for(
        &mut self,
        expr: &Expr<'_>,
        subject: &Term,
    ) -> Result<n::InterfaceInstance, Error> {
        self.interface_expr_optional_subject(expr, Some(subject))
    }

    pub(in crate::program) fn interface_expr_optional_subject(
        &mut self,
        expr: &Expr<'_>,
        subject: Option<&Term>,
    ) -> Result<n::InterfaceInstance, Error> {
        let (head, args) = match &expr.kind {
            H::NFApplication(head, args) => (*head, Some(*args)),
            _ => (expr, None),
        };
        let H::ResolvedDef { def_id, .. } = head.kind else {
            return Err(error(
                expr.span,
                "interface expression requires a fixed trait declaration",
            ));
        };
        let owner = self
            .package
            .definition_owner(def_id)
            .ok_or_else(|| error(expr.span, "interface has no declaration"))?;
        if !matches!(
            self.package.item(owner).map(|i| &i.kind),
            Some(ItemKind::Trait(_))
        ) {
            return Err(error(expr.span, "interface expression must be a trait"));
        }
        let arguments = self
            .type_clause_arguments(owner, args.unwrap_or_default(), subject, expr.span)
            .map_err(|mut failure| {
                if failure.message == "type argument count mismatch" {
                    failure.message = "interface type argument count mismatch".into();
                }
                failure
            })?;
        self.check_type_application(owner, &arguments, expr.span)?;
        Ok(n::InterfaceInstance {
            declaration: declaration(self.package, &self.package_identities, owner),
            arguments,
        })
    }

    pub(crate) fn parent_interfaces(
        &mut self,
        expr: &Expr<'_>,
    ) -> Result<Vec<n::InterfaceInstance>, Error> {
        let owner = self
            .signature_owner
            .ok_or_else(|| error(expr.span, "parent interface requires declaration context"))?;
        let subject = self.self_type(owner, expr.span)?;
        self.parent_interfaces_for(expr, &subject)
    }

    pub(crate) fn parent_interfaces_for(
        &mut self,
        expr: &Expr<'_>,
        subject: &Term,
    ) -> Result<Vec<n::InterfaceInstance>, Error> {
        let mut pending = vec![expr];
        let mut seen = HashSet::new();
        let mut parents = Vec::new();
        let mut fuel = Budget::default().steps;
        while let Some(expr) = pending.pop() {
            fuel = fuel
                .checked_sub(1)
                .ok_or_else(|| error(expr.span, "parent interface budget exhausted"))?;
            if let H::Binary(BinOp::Add, left, right) = expr.kind {
                pending.push(right);
                pending.push(left);
            } else {
                let interface = self
                    .interface_expr_for(expr, subject)
                    .map_err(|mut failure| {
                        if failure.message == "interface expression must be a trait" {
                            failure.message = "parent interface must be a trait".into();
                        }
                        failure
                    })?;
                if seen.insert(interface.clone()) {
                    parents.push(interface);
                }
            }
        }
        Ok(parents)
    }

    pub(super) fn validate_parent_graph(
        &self,
        traits: &BTreeMap<DeclarationId, n::Trait>,
    ) -> Result<(), Error> {
        let frames = self.call_input_frames();
        for (owner, info) in self.package.owners() {
            let mut fuel = Budget::default().steps;
            let id = declaration(self.package, &self.package_identities, owner);
            let Some(interface) = traits.get(&id) else {
                continue;
            };
            let span = info.node.expect_item().span;
            let root = n::InterfaceInstance {
                declaration: id,
                arguments: interface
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
            let mut ancestors = Vec::new();
            let mut finished = Vec::new();
            self.visit_parent_instance(
                &root,
                0,
                traits,
                &frames,
                span,
                &mut ancestors,
                &mut finished,
                &mut fuel,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_parent_instance(
        &self,
        instance: &n::InterfaceInstance,
        depth: usize,
        traits: &BTreeMap<DeclarationId, n::Trait>,
        frames: &[Vec<Sort>],
        span: Span,
        ancestors: &mut Vec<n::InterfaceInstance>,
        finished: &mut Vec<n::InterfaceInstance>,
        fuel: &mut usize,
    ) -> Result<(), Error> {
        *fuel = fuel
            .checked_sub(1)
            .ok_or_else(|| error(span, "parent interface graph budget exhausted"))?;
        if self.contains_proven_interface(ancestors, instance, span, fuel)? {
            return Err(error(span, "cyclic parent interface contract"));
        }
        let same_declaration_depth = ancestors
            .iter()
            .filter(|ancestor| ancestor.declaration == instance.declaration)
            .count();
        if depth >= 64 || same_declaration_depth >= 8 {
            return Err(error(
                span,
                "cyclic or excessively deep parent interface contract",
            ));
        }
        if self.contains_proven_interface(finished, instance, span, fuel)? {
            return Ok(());
        }
        let trait_def = traits
            .get(&instance.declaration)
            .ok_or_else(|| error(span, "unknown parent interface"))?;
        let subject = Term::Rigid {
            declaration: trait_def.self_parameter,
            sort: Sort::Type,
        };
        let inputs: Vec<_> = std::iter::once(subject)
            .chain(instance.arguments.iter().cloned())
            .collect();
        let substitution = trait_def
            .input_substitution(&inputs, frames, fuel)
            .map_err(|e| error(span, e.to_string()))?;
        ancestors.push(instance.clone());
        for ancestor in &trait_def.parents {
            let instantiated = substitution
                .instantiate_interface_bounded(ancestor, fuel)
                .map_err(|e| error(span, e.to_string()))?;
            self.visit_parent_instance(
                &instantiated,
                depth + 1,
                traits,
                frames,
                span,
                ancestors,
                finished,
                fuel,
            )?;
        }
        ancestors.pop();
        finished.push(instance.clone());
        Ok(())
    }

    fn contains_proven_interface(
        &self,
        sources: &[n::InterfaceInstance],
        requested: &n::InterfaceInstance,
        span: Span,
        fuel: &mut usize,
    ) -> Result<bool, Error> {
        for source in sources {
            *fuel = fuel
                .checked_sub(1)
                .ok_or_else(|| error(span, "interface identity comparison budget exhausted"))?;
            if source.declaration != requested.declaration
                || source.arguments.len() != requested.arguments.len()
            {
                continue;
            }
            let mut matched = true;
            for (left, right) in source.arguments.iter().zip(&requested.arguments) {
                match type_resolution::input_identity::equivalent(
                    &self.context,
                    left,
                    right,
                    Budget::default().max_depth,
                    &[],
                    self.context.scope(),
                    fuel,
                ) {
                    Ok(true) => {}
                    Ok(false) | Err(nir::NominalAdmissionError::Unresolved(_)) => {
                        matched = false;
                        break;
                    }
                    Err(failure) => {
                        return Err(error(
                            span,
                            format!("interface identity comparison failed: {failure}"),
                        ));
                    }
                }
            }
            if matched {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn same_interface(
        &self,
        a: &n::InterfaceInstance,
        b: &n::InterfaceInstance,
        span: Span,
        fuel: &mut usize,
    ) -> Result<bool, Error> {
        *fuel = fuel
            .checked_sub(1)
            .ok_or_else(|| error(span, "interface identity comparison budget exhausted"))?;
        if a.declaration != b.declaration || a.arguments.len() != b.arguments.len() {
            return Ok(false);
        }
        for (left, right) in a.arguments.iter().zip(&b.arguments) {
            let equal = type_resolution::input_identity::equivalent(
                &self.context,
                left,
                right,
                Budget::default().max_depth,
                &[],
                self.context.scope(),
                fuel,
            )
            .map_err(|failure| {
                error(
                    span,
                    format!("interface identity comparison failed: {failure}"),
                )
            })?;
            if !equal {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn contains_interface<'a>(
        &self,
        sources: impl IntoIterator<Item = &'a n::InterfaceInstance>,
        requested: &n::InterfaceInstance,
        span: Span,
        fuel: &mut usize,
    ) -> Result<bool, Error> {
        let mut incomplete = None;
        for source in sources {
            match self.same_interface(source, requested, span, fuel) {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(failure) => {
                    // An independently established identity can still witness
                    // membership; unfinished comparisons cannot prove absence.
                    incomplete.get_or_insert(failure);
                }
            }
        }
        match incomplete {
            Some(failure) => Err(failure),
            None => Ok(false),
        }
    }

    fn unique_interfaces(
        &self,
        sources: Vec<n::InterfaceInstance>,
        span: Span,
        fuel: &mut usize,
    ) -> Result<Vec<n::InterfaceInstance>, Error> {
        let mut unique = Vec::new();
        for source in sources {
            if !self.contains_interface(&unique, &source, span, fuel)? {
                unique.push(source);
            }
        }
        Ok(unique)
    }

    pub(crate) fn interface_substitution(
        &self,
        interface: &n::InterfaceInstance,
        subject: &Term,
    ) -> (Vec<DeclarationId>, Vec<Term>) {
        let def = self.checked_traits.by_id(interface.declaration).unwrap();
        (
            def.parameters_with_self(),
            std::iter::once(subject.clone())
                .chain(interface.arguments.iter().cloned())
                .collect(),
        )
    }

    pub(in crate::program) fn inherited_member_source(
        &self,
        subject: &Term,
        root: &n::InterfaceInstance,
        name: &str,
        span: Span,
    ) -> Result<Option<n::InterfaceInstance>, Error> {
        let mut fuel = Budget::default().steps;
        let sources =
            self.inherited_member_sources_metered(subject, root, name, span, &mut fuel)?;
        let mut sources = self.unique_interfaces(sources, span, &mut fuel)?;
        if sources.len() > 1 {
            return Err(error(
                span,
                "ambiguous inherited member; specify its interface source",
            ));
        }
        Ok(sources.pop())
    }

    fn inherited_member_sources(
        &self,
        subject: &Term,
        root: &n::InterfaceInstance,
        name: &str,
        span: Span,
    ) -> Result<Vec<n::InterfaceInstance>, Error> {
        self.inherited_member_sources_metered(
            subject,
            root,
            name,
            span,
            &mut Budget::default().steps,
        )
    }

    pub(super) fn inherited_member_sources_metered(
        &self,
        subject: &Term,
        root: &n::InterfaceInstance,
        name: &str,
        span: Span,
        fuel: &mut usize,
    ) -> Result<Vec<n::InterfaceInstance>, Error> {
        let mut pending = vec![root.clone()];
        let frames = self.call_input_frames();
        let mut seen = HashSet::new();
        let mut sources = Vec::new();
        while let Some(instance) = pending.pop() {
            *fuel = fuel
                .checked_sub(1)
                .ok_or_else(|| error(span, "member source search budget exhausted"))?;
            if !seen.insert(instance.clone()) {
                continue;
            }
            let interface = self
                .checked_traits
                .by_id(instance.declaration)
                .ok_or_else(|| error(span, "unknown interface in member lookup"))?;
            if interface.methods.iter().any(|m| m.name == name)
                || interface.associated.iter().any(|a| a.name == name)
            {
                // Source consumers apply phase tiers before semantic identity
                // queries. An irrelevant tier must not demand unresolved inputs.
                sources.push(instance);
            } else {
                let (_, arguments) = self.interface_substitution(&instance, subject);
                let substitution = interface
                    .input_substitution(&arguments, &frames, fuel)
                    .map_err(|e| error(span, e.to_string()))?;
                for parent in &interface.parents {
                    pending.push(
                        substitution
                            .instantiate_interface_bounded(parent, fuel)
                            .map_err(|e| error(span, e.to_string()))?,
                    );
                }
            }
        }
        Ok(sources)
    }

    pub(super) fn default_interface(&self) -> Option<n::InterfaceInstance> {
        let owner = self.signature_owner?;
        if self.checked_traits.is_empty() {
            return None;
        }
        let decl_id = declaration(self.package, &self.package_identities, owner);
        let t = self.checked_traits.default_member_interface(decl_id)?;
        Some(n::InterfaceInstance {
            declaration: t.declaration,
            arguments: t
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
        })
    }

    pub(in crate::program) fn symbolic_interface_evidence(
        &self,
        subject: &Term,
        target: &n::InterfaceInstance,
    ) -> Result<bool, nir::NominalAdmissionError> {
        let assumptions = self.capability_assumptions();
        let world = crate::capabilities::World {
            index: &self.implementation_index,
            implementations: &self.checked_implementations,
            traits: &self.checked_traits,
            assumptions: &assumptions,
            context: &self.context,
        };
        let requirement = n::TraitRequirement {
            subject: subject.clone(),
            interface: target.declaration,
            interface_arguments: target.arguments.clone(),
        };
        // An open definition has a complete sort frame but no complete Type
        // telescope. Context facts must be queried in that original frame.
        if self.context.scope() == self.call_input_frames().as_slice() {
            world
                .given_in_context(&requirement, Budget::default())
                .map(|given| given.is_some())
        } else if self
            .call_inference_domains()
            .iter()
            .any(|(_, domain)| domain.is_none())
        {
            world
                .given_in_input_scope(&requirement, Budget::default(), &self.call_input_frames())
                .map(|given| given.is_some())
        } else {
            world
                .given_in_scope(
                    &requirement,
                    Budget::default(),
                    &self.call_inference_scope(),
                )
                .map(|given| given.is_some())
        }
    }

    pub(super) fn comptime_member_context(&self) -> bool {
        !self.in_code_body
            && (self.in_required_comptime
                || self.in_staged_input
                || self
                    .captures
                    .last()
                    .map(|frame| frame.comptime)
                    .unwrap_or_else(|| {
                        self.signature_owner
                            .and_then(|owner| self.package.item(owner))
                            .is_some_and(|item| {
                                matches!(
                                    &item.kind,
                                    ItemKind::Fn(sig, _) | ItemKind::FnDeclaration(sig)
                                        if sig.modifiers.is_comptime
                                            || sig.modifiers.is_normal_form_head
                                )
                            })
                    }))
    }

    pub(in crate::program) fn instantiate_trait_declaration_args(
        &mut self,
        trait_decl: DeclarationId,
        args: &[Arg<'_>],
        subject: &Term,
        span: Span,
    ) -> Result<n::InterfaceInstance, Error> {
        let owner = self
            .source_declarations
            .owner(trait_decl)
            .ok_or_else(|| error(span, "parameterized interface source has no declaration"))?;
        if !matches!(
            self.package.item(owner).map(|item| &item.kind),
            Some(ItemKind::Trait(_))
        ) {
            return Err(error(span, "interface expression must be a trait"));
        }
        let arguments = self
            .type_clause_arguments(owner, args, Some(subject), span)
            .map_err(|mut failure| {
                if failure.message == "type argument count mismatch" {
                    failure.message = "interface type argument count mismatch".into();
                }
                failure
            })?;
        self.check_type_application(owner, &arguments, span)?;
        Ok(n::InterfaceInstance {
            declaration: trait_decl,
            arguments,
        })
    }

    fn collect_context_member_sources(
        &self,
        subject: &Term,
        name: &str,
        span: Span,
    ) -> Result<(Vec<n::InterfaceInstance>, Vec<Vec<n::InterfaceInstance>>), Error> {
        let mut sources = Vec::new();
        let mut pending_sources = Vec::new();
        let mut inherited_ambiguities = Vec::new();
        let mut fuel = Budget::default().steps;
        let frames = self.call_input_frames();
        for capability in crate::capabilities::capability_sources_with_layouts(
            &self.checked_traits,
            &self.capability_assumptions(),
            Budget::default(),
            &frames,
            self.implementation_index.parameter_domains(),
            Some(self.implementation_index.nominal_layouts()),
        )
        .map_err(|message| error(span, message))?
        {
            let proven = if capability.subject == *subject {
                true
            } else {
                match self.context.prove(
                    Formula::equal(capability.subject.clone(), subject.clone()),
                    Budget::default(),
                ) {
                    Outcome::Entailed(_) => true,
                    Outcome::NotEntailed(_) => continue,
                    Outcome::Unknown { .. } => {
                        match self.context.prove(
                            Formula::equal(capability.subject.clone(), subject.clone()).negate(),
                            Budget::default(),
                        ) {
                            Outcome::Entailed(_) => continue,
                            Outcome::IllFormed(message) => return Err(error(span, message)),
                            Outcome::NotEntailed(_) | Outcome::Unknown { .. } => false,
                        }
                    }
                    Outcome::IllFormed(message) => return Err(error(span, message)),
                }
            };
            let inherited = self.inherited_member_sources(
                subject,
                &capability.interface_instance(),
                name,
                span,
            )?;
            if proven && inherited.len() > 1 {
                inherited_ambiguities.push(inherited.clone());
            }
            for source in inherited {
                let target = if proven {
                    &mut sources
                } else {
                    &mut pending_sources
                };
                target.push(source);
            }
        }
        let comptime_only = |source: &n::InterfaceInstance| {
            self.checked_traits.iter().any(|contract| {
                contract.declaration == source.declaration && contract.comptime_only
            })
        };
        if self.comptime_member_context() {
            if sources.iter().chain(&pending_sources).any(comptime_only) {
                sources.retain(comptime_only);
                pending_sources.retain(comptime_only);
            }
        } else {
            sources.retain(|source| !comptime_only(source));
            pending_sources.retain(|source| !comptime_only(source));
        }
        if !pending_sources.is_empty() {
            return Err(error(
                span,
                "capability member source remains unresolved; cannot select a fallback",
            ));
        }
        let sources = self.unique_interfaces(sources, span, &mut fuel)?;
        Ok((sources, inherited_ambiguities))
    }

    fn context_member_ambiguity_error(
        &self,
        sources: &[n::InterfaceInstance],
        inherited_ambiguities: &[Vec<n::InterfaceInstance>],
        span: Span,
    ) -> Result<Error, Error> {
        let mut fuel = Budget::default().steps;
        let mut inherited_ambiguity = false;
        for group in inherited_ambiguities {
            let mut count = 0;
            for source in sources {
                if self.contains_interface(group, source, span, &mut fuel)? {
                    count += 1;
                }
            }
            if count > 1 {
                inherited_ambiguity = true;
                break;
            }
        }
        Ok(error(
            span,
            if inherited_ambiguity {
                "ambiguous inherited member; specify its interface source"
            } else {
                "ambiguous capability member; specify its interface source"
            },
        ))
    }

    pub(in crate::program) fn context_member_interface(
        &self,
        subject: &Term,
        name: &str,
        span: Span,
    ) -> Result<Option<n::InterfaceInstance>, Error> {
        let (mut sources, inherited_ambiguities) =
            self.collect_context_member_sources(subject, name, span)?;
        if sources.len() > 1 {
            return Err(self.context_member_ambiguity_error(
                &sources,
                &inherited_ambiguities,
                span,
            )?);
        }
        Ok(sources.pop())
    }

    pub(in crate::program) fn context_member_interface_with_args(
        &mut self,
        subject: &Term,
        name: &str,
        clause_args: Option<&[Arg<'_>]>,
        span: Span,
    ) -> Result<Option<ResolvedMemberInterface>, Error> {
        let (mut sources, inherited_ambiguities) =
            self.collect_context_member_sources(subject, name, span)?;
        if sources.is_empty() {
            return Ok(None);
        }
        let Some(args) = clause_args else {
            if sources.len() > 1 {
                return Err(self.context_member_ambiguity_error(
                    &sources,
                    &inherited_ambiguities,
                    span,
                )?);
            }
            return Ok(sources.pop().map(|interface| ResolvedMemberInterface {
                interface,
                consumed_clause_args: false,
            }));
        };
        let distinct_decls: BTreeSet<DeclarationId> =
            sources.iter().map(|source| source.declaration).collect();
        if distinct_decls.len() > 1 {
            return Err(self.context_member_ambiguity_error(
                &sources,
                &inherited_ambiguities,
                span,
            )?);
        }
        let decl = *distinct_decls.iter().next().unwrap();
        let (is_parameterized, method_has_local_params) = self
            .checked_traits
            .by_id(decl)
            .map(|contract| {
                let has_local = contract
                    .methods
                    .iter()
                    .find(|method| method.name == name)
                    .is_some_and(|method| !method.type_parameters.is_empty());
                (!contract.type_parameters.is_empty(), has_local)
            })
            .unwrap_or((false, false));
        // When a single complete capability instance is already fixed in the
        // context (e.g. `where T :- Keep<.px>`) and the member itself declares
        // method-local clause parameters (`fn keep<U>(...)`), preserve `<...>`
        // for the member's own parameters. When multiple instances of the same
        // parameterized trait exist in context or the member has no local
        // clause parameters, `<...>` selects the parameterized trait instance.
        if is_parameterized && (sources.len() > 1 || !method_has_local_params) {
            let interface = self.instantiate_trait_declaration_args(decl, args, subject, span)?;
            return Ok(Some(ResolvedMemberInterface {
                interface,
                consumed_clause_args: true,
            }));
        }
        if sources.len() > 1 {
            return Err(self.context_member_ambiguity_error(
                &sources,
                &inherited_ambiguities,
                span,
            )?);
        }
        Ok(sources.pop().map(|interface| ResolvedMemberInterface {
            interface,
            consumed_clause_args: false,
        }))
    }
}
