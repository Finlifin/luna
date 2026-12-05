//! Concrete member source discovery preserves lexical visibility and phase tiers.
use super::parents::ResolvedMemberInterface;
use super::*;

impl Checker<'_, '_> {
    // Inspect declaration edges before inferring inputs: an unresolved impl
    // matters only to tiers that can actually supply the requested member.
    fn inherited_member_tier_available(
        &self,
        root: nir::DeclarationId,
        name: &str,
        preferred: bool,
        span: Span,
        fuel: &mut usize,
    ) -> Result<bool, Error> {
        let mut pending = vec![root];
        let mut seen = BTreeSet::new();
        while let Some(id) = pending.pop() {
            *fuel = fuel
                .checked_sub(1)
                .ok_or_else(|| error(span, "member source search budget exhausted"))?;
            if !seen.insert(id) {
                continue;
            }
            let contract = self
                .checked_traits
                .by_id(id)
                .ok_or_else(|| error(span, "unknown interface in member lookup"))?;
            if contract.methods.iter().any(|m| m.name == name)
                || contract.associated.iter().any(|a| a.name == name)
            {
                if contract.comptime_only == preferred {
                    return Ok(true);
                }
            } else {
                *fuel = fuel
                    .checked_sub(contract.parents.len())
                    .ok_or_else(|| error(span, "member source search budget exhausted"))?;
                pending.extend(contract.parents.iter().map(|parent| parent.declaration));
            }
        }
        Ok(false)
    }

    pub(super) fn discovered_member_interface_with_args(
        &mut self,
        subject: &Term,
        name: &str,
        site: hir::HirId,
        clause_args: Option<&[Arg<'_>]>,
        span: Span,
    ) -> Result<Option<ResolvedMemberInterface>, Error> {
        enum Discovered {
            Closed(n::InterfaceInstance),
            Parameterized(DeclarationId),
        }

        let Some(plan) = self.package.trait_sources.get(&site).cloned() else {
            return Ok(None);
        };
        let mut budget = Budget {
            steps: usize::try_from(self.required_steps)
                .unwrap_or(usize::MAX)
                .min(100_000),
            ..Budget::default()
        };
        let initial = budget.steps;
        let frames = self.call_input_frames();
        let result = (|| -> Result<Option<Discovered>, Error> {
            plan.charge(&mut budget.steps)
                .map_err(|message| error(span, message))?;
            if !plan.pending_exports.is_empty()
                || plan
                    .names
                    .iter()
                    .any(|name| !name.pending_exports.is_empty())
            {
                return Err(error(
                    span,
                    "trait source visibility awaits generated exports",
                ));
            }
            let mut visible = BTreeSet::new();
            for entry in &plan.names {
                match &entry.fallback {
                    Ok(Some(id)) => {
                        if let Some(owner) = self.package.definition_owner(*id) {
                            visible.insert(declaration(
                                self.package,
                                &self.package_identities,
                                owner,
                            ));
                        }
                    }
                    Ok(None) => {}
                    Err(_) if entry.ambiguous_traits.is_some() => {}
                    Err(message) => {
                        return Err(error(
                            span,
                            format!("trait source `{}`: {message}", entry.name),
                        ));
                    }
                }
            }
            if visible.is_empty()
                && !plan
                    .names
                    .iter()
                    .any(|entry| entry.ambiguous_traits.is_some())
            {
                return Ok(None);
            }
            if !self.interfaces_ready {
                return Err(error(
                    span,
                    "required comptime evaluation is waiting for the trait implementation world",
                ));
            }
            let candidates = self
                .implementation_index
                .candidates_metered(None, &[], subject, &mut budget)
                .map_err(|failure| {
                    error(span, format!("receiver source search failed: {failure:?}"))
                })?;
            let comptime = self.comptime_member_context();
            for preferred in if comptime {
                vec![true, false]
            } else {
                vec![false]
            } {
                for entry in &plan.names {
                    let Some(traits) = &entry.ambiguous_traits else {
                        continue;
                    };
                    for id in traits {
                        let owner = self.package.definition_owner(*id).ok_or_else(|| {
                            error(span, "ambiguous trait has no definition owner")
                        })?;
                        let interface = declaration(self.package, &self.package_identities, owner);
                        let contract = self.checked_traits.by_id(interface).ok_or_else(|| {
                            error(span, "ambiguous trait has no checked contract")
                        })?;
                        if !comptime && contract.comptime_only {
                            continue;
                        }
                        if self.inherited_member_tier_available(
                            interface,
                            name,
                            preferred,
                            span,
                            &mut budget.steps,
                        )? {
                            let message = entry.fallback.as_ref().err().ok_or_else(|| {
                                error(span, "invalid ambiguous trait source evidence")
                            })?;
                            return Err(error(
                                span,
                                format!("trait source `{}`: {message}", entry.name),
                            ));
                        }
                    }
                }
                let mut sources = Vec::new();
                let mut parameterized_decls = BTreeSet::new();
                let mut pending_decls = BTreeSet::new();
                let mut queried_fixed_interfaces = BTreeSet::new();
                let mut pending = false;
                for id in candidates.declarations() {
                    budget.steps = budget
                        .steps
                        .checked_sub(1)
                        .ok_or_else(|| error(span, "receiver source budget exhausted"))?;
                    let Some(head) = self.implementation_index.head(*id) else {
                        return Err(error(span, "receiver source index is stale"));
                    };
                    let Some(interface) = head.interface.filter(|id| visible.contains(id)) else {
                        continue;
                    };
                    let Some(contract) = self.checked_traits.by_id(interface) else {
                        return Err(error(span, "visible trait has no checked contract"));
                    };
                    if (!comptime && contract.comptime_only)
                        || !self.inherited_member_tier_available(
                            interface,
                            name,
                            preferred,
                            span,
                            &mut budget.steps,
                        )?
                    {
                        continue;
                    }
                    let is_fixed_trait =
                        contract.type_parameters.is_empty() && head.interface_arguments.is_empty();
                    if clause_args.is_some() && !is_fixed_trait {
                        if parameterized_decls.contains(&interface) {
                            continue;
                        }
                        let mut allowance = Budget {
                            steps: budget.steps.min(10_000),
                            ..budget
                        };
                        let reserved = allowance.steps;
                        let compatibility = head.subject_compatible_with_runtime_domains_metered(
                            subject,
                            &self.context,
                            &mut allowance,
                            self.implementation_index.parameter_domains(),
                            self.implementation_index.runtime_domains(),
                            Some(self.implementation_index.nominal_layouts()),
                        );
                        budget.steps -= reserved - allowance.steps;
                        match compatibility {
                            Ok(crate::implementation::SubjectCompatibility::Excluded) => continue,
                            Ok(crate::implementation::SubjectCompatibility::Pending) => {
                                pending_decls.insert(interface);
                                continue;
                            }
                            Ok(crate::implementation::SubjectCompatibility::Compatible {
                                parameters,
                                arguments,
                            }) => {
                                let mut cap_excluded = false;
                                let mut cap_pending = false;
                                if let Some(&position) = self.implementation_positions.get(id) {
                                    let checked_impl = &self.checked_implementations[position];
                                    if !checked_impl.capabilities.is_empty() {
                                        let bound_set: BTreeSet<DeclarationId> =
                                            parameters.iter().copied().collect();
                                        let open_set: BTreeSet<DeclarationId> = checked_impl
                                            .type_parameters
                                            .iter()
                                            .copied()
                                            .filter(|param| !bound_set.contains(param))
                                            .collect();
                                        for cap in &checked_impl.capabilities {
                                            let mut mentioned = BTreeSet::new();
                                            nir::type_computations::rigid_declarations_bounded(
                                                &cap.subject,
                                                &mut budget.steps,
                                                &mut mentioned,
                                            )
                                            .map_err(|failure| error(span, failure.to_string()))?;
                                            for argument in &cap.interface_arguments {
                                                nir::type_computations::rigid_declarations_bounded(
                                                    argument,
                                                    &mut budget.steps,
                                                    &mut mentioned,
                                                )
                                                .map_err(|failure| {
                                                    error(span, failure.to_string())
                                                })?;
                                            }
                                            if mentioned.iter().any(|decl| open_set.contains(decl))
                                            {
                                                continue;
                                            }
                                            let substitution = self
                                                .bounded_input_substitution(
                                                    &parameters,
                                                    &arguments,
                                                    &frames,
                                                    &mut budget.steps,
                                                )
                                                .map_err(|failure| {
                                                    error(span, failure.to_string())
                                                })?;
                                            let inst_subject = substitution
                                                .instantiate_bounded(
                                                    &cap.subject,
                                                    &mut budget.steps,
                                                )
                                                .map_err(|failure| {
                                                    error(span, failure.to_string())
                                                })?;
                                            let inst_interface = substitution
                                                .instantiate_interface_bounded(
                                                    &cap.interface_instance(),
                                                    &mut budget.steps,
                                                )
                                                .map_err(|failure| {
                                                    error(span, failure.to_string())
                                                })?;
                                            let resolution = self
                                                .resolve_trait_capability_metered(
                                                    &inst_interface,
                                                    &inst_subject,
                                                    &mut budget,
                                                )
                                                .map_err(|message| error(span, message))?;
                                            match resolution.selection {
                                                crate::implementation::Selection::Selected(_) => {}
                                                crate::implementation::Selection::NoApplicableCandidate => {
                                                    cap_excluded = true;
                                                    break;
                                                }
                                                _ => {
                                                    cap_pending = true;
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                                if cap_excluded {
                                    continue;
                                }
                                if cap_pending {
                                    pending_decls.insert(interface);
                                    continue;
                                }
                                parameterized_decls.insert(interface);
                                continue;
                            }
                            Err(_) => {
                                pending_decls.insert(interface);
                                continue;
                            }
                        }
                    }
                    let source = if is_fixed_trait {
                        // There are no interface inputs to infer. Discover the
                        // trait once, then let complete implementation selection
                        // assess every head and requirement for this receiver.
                        // A pending impl cannot be discarded by this shortcut.
                        if !queried_fixed_interfaces.insert(interface) {
                            continue;
                        }
                        n::InterfaceInstance {
                            declaration: interface,
                            arguments: vec![],
                        }
                    } else {
                        let mut allowance = Budget {
                            steps: budget.steps.min(10_000),
                            ..budget
                        };
                        let reserved = allowance.steps;
                        let inferred = head
                            .infer_interface_from_subject_with_runtime_domains_metered(
                                subject,
                                &self.context,
                                &mut allowance,
                                self.implementation_index.parameter_domains(),
                                self.implementation_index.runtime_domains(),
                                Some(self.implementation_index.nominal_layouts()),
                            );
                        budget.steps -= reserved - allowance.steps;
                        match inferred {
                            Ok(source) => source,
                            Err(
                                crate::implementation::TypeAssessment::Excluded(_)
                                | crate::implementation::TypeAssessment::ValueIndexMismatch {
                                    ..
                                }
                                | crate::implementation::TypeAssessment::ForbiddenSubject(_),
                            ) => continue,
                            Err(_) => {
                                pending = true;
                                continue;
                            }
                        }
                    };
                    let inherited = self.inherited_member_sources_metered(
                        subject,
                        &source,
                        name,
                        span,
                        &mut budget.steps,
                    )?;
                    let inherited: Vec<_> = inherited
                        .into_iter()
                        .filter(|origin| {
                            self.checked_traits.iter().any(|contract| {
                                contract.declaration == origin.declaration
                                    && contract.comptime_only == preferred
                                    && (contract.methods.iter().any(|method| method.name == name)
                                        || contract
                                            .associated
                                            .iter()
                                            .any(|member| member.name == name))
                            })
                        })
                        .collect();
                    if inherited.is_empty() {
                        continue;
                    }
                    let resolution = self
                        .resolve_trait_capability_metered(&source, subject, &mut budget)
                        .map_err(|message| error(span, message))?;
                    match resolution.selection {
                        crate::implementation::Selection::Selected(_) => {
                            for origin in inherited {
                                if !self.contains_interface(
                                    &sources,
                                    &origin,
                                    span,
                                    &mut budget.steps,
                                )? {
                                    sources.push(origin);
                                }
                            }
                        }
                        crate::implementation::Selection::NoApplicableCandidate => {}
                        _ => pending = true,
                    }
                }
                pending_decls.retain(|decl| !parameterized_decls.contains(decl));
                if !parameterized_decls.is_empty() {
                    sources.retain(|source| !parameterized_decls.contains(&source.declaration));
                }
                if pending || !pending_decls.is_empty() {
                    return Err(error(
                        span,
                        "trait member source remains unresolved; cannot select a fallback",
                    ));
                }
                let total_sources = sources.len() + parameterized_decls.len();
                if total_sources > 1 {
                    return Err(error(
                        span,
                        "ambiguous visible trait member; specify its interface source",
                    ));
                }
                if let Some(&decl) = parameterized_decls.iter().next() {
                    return Ok(Some(Discovered::Parameterized(decl)));
                }
                if let Some(source) = sources.pop() {
                    return Ok(Some(Discovered::Closed(source)));
                }
            }
            Ok(None)
        })();
        self.required_steps = self
            .required_steps
            .saturating_sub((initial - budget.steps) as u64);
        match result? {
            None => Ok(None),
            Some(Discovered::Closed(interface)) => Ok(Some(ResolvedMemberInterface {
                interface,
                consumed_clause_args: false,
            })),
            Some(Discovered::Parameterized(decl)) => {
                let args = clause_args.expect("parameterized discovery requires clause args");
                let interface =
                    self.instantiate_trait_declaration_args(decl, args, subject, span)?;
                Ok(Some(ResolvedMemberInterface {
                    interface,
                    consumed_clause_args: true,
                }))
            }
        }
    }
}
