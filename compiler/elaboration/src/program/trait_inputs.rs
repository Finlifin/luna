//! Source trait input domains and declaration-ordered supplied/default indices.
use super::*;

mod call_evidence;
mod forward;

use super::input_selection::Selection;

#[derive(Clone)]
pub(super) enum ExplicitClause<'hir> {
    Contextual(&'hir Expr<'hir>),
    OpenDescription(&'hir Expr<'hir>),
    Selection(Selection<'hir>),
    Computed { value: Box<n::Expr>, span: Span },
}

pub(super) fn frozen_operand(value: Term, actual: Term, span: Span) -> Box<n::Expr> {
    let kind = if actual == p(P::Type) {
        K::TypeValue(value)
    } else {
        K::ComptimeValue(value)
    };
    Box::new(n::Expr {
        source: source(span),
        ty: actual,
        kind,
    })
}

impl ExplicitClause<'_> {
    fn computed(value: Term, actual: Term, span: Span) -> Self {
        Self::Computed {
            value: frozen_operand(value, actual, span),
            span,
        }
    }

    pub(super) fn span(&self) -> Span {
        match self {
            Self::Contextual(source) | Self::OpenDescription(source) => source.span,
            Self::Selection(selection) => selection.span(),
            Self::Computed { span, .. } => *span,
        }
    }

    pub(super) fn admit(
        &self,
        checker: &mut Checker<'_, '_>,
        domain: &Term,
    ) -> Result<Term, Error> {
        match self {
            Self::Contextual(source) => checker.normal_value_argument(source, domain),
            Self::OpenDescription(source) => {
                let saved = std::mem::replace(&mut checker.describing_open_call, true);
                let description = checker.normal_value_argument(source, domain);
                checker.describing_open_call = saved;
                description
            }
            Self::Selection(selection) => selection.admit(checker, domain),
            Self::Computed { value, span } => {
                let value = checker.deliver_computed_value(value, domain, *span)?;
                checker
                    .checked_normal_input_in(&value, &BTreeMap::new(), *span)?
                    .ok_or_else(|| error(*span, "converted clause value has no normal identity"))
            }
        }
    }
}

impl Checker<'_, '_> {
    pub(super) fn trait_domains(&mut self, owner: OwnerId) -> Result<Vec<Term>, Error> {
        let span = self
            .package
            .item(owner)
            .map(|item| item.span)
            .unwrap_or_default();
        if let Some(domains) = self.trait_parameter_types.get(&owner) {
            return domains
                .iter()
                .map(|domain| {
                    declaration_inputs::copy_input_domain(domain, &mut self.required_steps, span)
                })
                .collect();
        }
        if !matches!(
            self.package.item(owner).map(|i| &i.kind),
            Some(
                ItemKind::Trait(_)
                    | ItemKind::Struct(_)
                    | ItemKind::Enum(_)
                    | ItemKind::Impl(_)
                    | ItemKind::Newtype(..)
                    | ItemKind::TypeAlias(..)
            )
        ) {
            return Ok(Vec::new());
        }
        let mut domains = Vec::new();
        for clause in self.type_clause_params(owner).iter() {
            domains.push(match *clause.kind.unquoted() {
                hir::clause::ClauseParamKind::Positional(_, ty)
                | hir::clause::ClauseParamKind::Optional(_, ty, _)
                | hir::clause::ClauseParamKind::Varadic(_, ty) => self.type_expr(ty)?,
                _ => p(P::Type),
            });
        }
        let retained = domains
            .iter()
            .map(|domain| {
                declaration_inputs::copy_input_domain(domain, &mut self.required_steps, span)
            })
            .collect::<Result<_, _>>()?;
        for (id, domain) in self.type_parameters[&owner].iter().zip(&domains) {
            self.implementation_index
                .register_parameter_domain(*id, domain.clone())
                .map_err(|message| error(self.package.item(owner).unwrap().span, message))?;
            self.inherent_index
                .register_parameter_domain(*id, domain.clone())
                .map_err(|message| error(self.package.item(owner).unwrap().span, message))?;
        }
        for &id in &self.type_parameters[&owner] {
            self.parameter_domain_owners.entry(id).or_insert(owner);
        }
        self.trait_parameter_types.insert(owner, retained);
        // Self skeletons may be registered before explicit value domains are
        // known. Refresh all nominal members when their telescope is complete.
        if matches!(
            self.package.item(owner).map(|item| &item.kind),
            Some(ItemKind::Struct(_) | ItemKind::Enum(_))
        ) {
            let ty = self.nominal_self_type(owner);
            self.self_types.insert(owner, ty.clone());
            for (member, container) in &self.self_containers {
                if *container == owner {
                    self.self_types.insert(*member, ty.clone());
                }
            }
        }

        Ok(domains)
    }

    pub(super) fn declaration_binders(&self, owner: OwnerId) -> Vec<nir::DeclarationParameter> {
        self.input_binders(&self.type_parameters[&owner])
    }

    pub(super) fn input_binders(
        &self,
        parameters: &[DeclarationId],
    ) -> Vec<nir::DeclarationParameter> {
        parameters
            .iter()
            .map(|id| nir::DeclarationParameter {
                declaration: *id,
                sort: self
                    .trait_input_domain(*id)
                    .as_ref()
                    .map_or(Sort::Type, Sort::of_comptime_domain),
            })
            .collect()
    }

    pub(super) fn trait_input_domain(&self, id: DeclarationId) -> Option<Term> {
        self.observe_input_domain(id, || Ok(()))
            .expect("unmetered domain observation cannot exhaust fuel")
            .cloned()
    }

    // One lookup order for both existing owned consumers and bounded borrowed
    // observers. Inspecting a sort does not require copying the domain payload.
    pub(super) fn observe_input_domain(
        &self,
        id: DeclarationId,
        mut charge: impl FnMut() -> Result<(), nir::type_computations::Error>,
    ) -> Result<Option<&Term>, nir::type_computations::Error> {
        charge()?;
        if !self.lexical_input_domains.is_empty()
            && let Some(domain) = self.lexical_input_domains.get(&id)
        {
            return Ok(Some(domain));
        }
        charge()?;
        if !self.nominal_input_prefixes.is_empty()
            && let Some(domain) = self.nominal_input_prefixes.get(&id)
        {
            return Ok(Some(domain));
        }
        if let Some(&owner) = self.parameter_domain_owners.get(&id) {
            charge()?;
            if let Some(domains) = self.trait_parameter_types.get(&owner) {
                for (index, input) in self.type_parameters[&owner].iter().enumerate() {
                    charge()?;
                    if *input == id {
                        if let Some(domain) = domains.get(index) {
                            return Ok(Some(domain));
                        }
                        break;
                    }
                }
            }
            for prefix in self
                .normal_input_prefixes
                .get(&owner)
                .into_iter()
                .chain(self.normal_parameters.get(&owner))
            {
                charge()?;
                for (parameter, _, domain) in prefix {
                    charge()?;
                    if *parameter == id {
                        return Ok(Some(domain));
                    }
                }
            }
        }
        Ok(None)
    }

    pub(super) fn bounded_input_substitution<'a>(
        &self,
        parameters: &[DeclarationId],
        arguments: &'a [Term],
        frames: &'a [Vec<Sort>],
        fuel: &mut usize,
    ) -> Result<nir::DeclarationSubstitution<'a>, nir::type_computations::Error> {
        use nir::type_computations::Error::Budget;
        *fuel = fuel.checked_sub(parameters.len()).ok_or(Budget)?;
        let mut domains = Vec::with_capacity(parameters.len());
        for id in parameters {
            let domain = self.observe_input_domain(*id, || {
                *fuel = fuel.checked_sub(1).ok_or(Budget)?;
                Ok(())
            })?;
            domains.push(domain.unwrap_or(&Term::Primitive(P::Type)));
        }
        nir::DeclarationSubstitution::bounded_domains(
            parameters,
            &domains,
            arguments,
            nir::DeclarationInputScope::Caller(frames),
            fuel,
        )
    }

    pub(super) fn substituted_trait_domain(
        &mut self,
        domain: &Term,
        span: Span,
    ) -> Result<Term, Error> {
        // An empty environment (or a primitive domain with no rigid references)
        // still goes through domain validation and associated-type observation.
        // It needs no declaration-table scan.
        if self.alias_substitution.is_empty() || matches!(domain, Term::Primitive(_)) {
            return self.instantiate_trait_domain(domain, &[], &[], span);
        }
        // Only inspect bindings in `alias_substitution` that `domain` actually
        // mentions as rigid parameters instead of scanning every trait owner in
        // `self.trait_parameter_types` (which scales with the entire sysroot).
        let mut mentioned: Vec<DeclarationId> = Vec::new();
        for &id in self.alias_substitution.keys() {
            if domain.mentions_rigid(id) {
                mentioned.push(id);
            }
        }
        if mentioned.is_empty() {
            return self.instantiate_trait_domain(domain, &[], &[], span);
        }
        let mut resolved: Vec<(
            (OwnerId, usize),
            nir::DeclarationParameter,
            std::sync::Arc<Term>,
        )> = Vec::with_capacity(mentioned.len());
        let mut needs_fallback_scan = false;
        for id in mentioned {
            let Some(value) = self.alias_substitution.shared(&id).cloned() else {
                continue;
            };
            if let Some(owner) = self.source_declarations.owner(id)
                && self.trait_parameter_types.contains_key(&owner)
            {
                resolved.push((
                    (owner, 0),
                    nir::DeclarationParameter {
                        declaration: id,
                        sort: Sort::Type,
                    },
                    value,
                ));
                continue;
            }
            if let Some(&owner) = self.parameter_domain_owners.get(&id)
                && self.trait_parameter_types.contains_key(&owner)
                && let Some(pos) = self.type_parameters[&owner]
                    .iter()
                    .position(|&param| param == id)
            {
                let binder = self.input_binders(&[id])[0];
                resolved.push(((owner, pos + 1), binder, value));
                continue;
            }
            needs_fallback_scan = true;
            break;
        }
        if !needs_fallback_scan {
            if resolved.len() > 1 {
                resolved.sort_by_key(|(key, _, _)| *key);
            }
            let mut binders = Vec::with_capacity(resolved.len());
            let mut values = Vec::with_capacity(resolved.len());
            for (_, binder, value) in resolved {
                binders.push(binder);
                values.push(self.copy_alias_type(&value, span)?);
            }
            return self.instantiate_trait_domain(domain, &binders, &values, span);
        }
        let mut binders = Vec::new();
        let mut values = Vec::new();
        // Members can inherit the same declaration parameter. A substitution
        // telescope contains that identity once, regardless of its owners.
        let mut seen = BTreeSet::new();
        for owner in self.trait_parameter_types.keys() {
            let self_binder = nir::DeclarationParameter {
                declaration: declaration(self.package, &self.package_identities, *owner),
                sort: Sort::Type,
            };
            // Select identities before obtaining their sorts. Constructing the
            // complete binder list here repeatedly searched the global domain
            // table for every unrelated parameter at every type reference.
            for id in std::iter::once(self_binder.declaration)
                .chain(self.type_parameters[owner].iter().copied())
            {
                if !seen.insert(id) {
                    continue;
                }
                let Some(value) = self.alias_substitution.shared(&id) else {
                    continue;
                };
                if !domain.mentions_rigid(id) {
                    continue;
                }
                let binder = if id == self_binder.declaration {
                    self_binder
                } else {
                    self.input_binders(&[id])[0]
                };
                binders.push(binder);
                values.push(value.clone());
            }
        }
        let values = values
            .iter()
            .map(|value| self.copy_alias_type(value, span))
            .collect::<Result<Vec<_>, _>>()?;
        self.instantiate_trait_domain(domain, &binders, &values, span)
    }

    pub(super) fn instantiate_trait_domain(
        &mut self,
        domain: &Term,
        binders: &[nir::DeclarationParameter],
        values: &[Term],
        span: Span,
    ) -> Result<Term, Error> {
        let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let before = fuel;
        let ids = binders
            .iter()
            .map(|binder| binder.declaration)
            .collect::<Vec<_>>();
        let domains = ids
            .iter()
            .map(|id| self.trait_input_domain(*id).unwrap_or_else(|| p(P::Type)))
            .collect::<Vec<_>>();
        let frames = self.call_input_frames();
        let result =
            nir::DeclarationSubstitution::bounded(&ids, &domains, values, &frames, &mut fuel)
                .and_then(|substitution| substitution.instantiate_bounded(domain, &mut fuel));
        self.required_steps -= (before - fuel) as u64;
        let domain = result
            .map_err(|e| error(span, format!("trait input domain substitution failed: {e}")))?;
        // Substituting Self may make a previously abstract associated domain
        // concrete. Obtain that view before contextual literals are checked,
        // so widths and overflow rules come from the selected implementation.
        self.callable_input_view(&domain, span)
    }

    fn supplied_trait_domain<'v>(
        &mut self,
        owner: OwnerId,
        domain: &Term,
        supplied: impl IntoIterator<Item = Option<&'v Term>>,
        prefix: &'v [Term],
        subject: Option<&Term>,
        span: Span,
    ) -> Result<Term, Error> {
        let binders = self.declaration_binders(owner);
        let mut substitutions = Vec::new();
        let mut values = Vec::new();
        if let Some(subject) = subject {
            substitutions.push(nir::DeclarationParameter {
                declaration: declaration(self.package, &self.package_identities, owner),
                sort: Sort::Type,
            });
            values.push(self.copy_alias_type(subject, span)?);
        }
        for (binder, supplied) in binders.iter().zip(prefix.iter().map(Some).chain(supplied)) {
            if let Some(value) = supplied {
                substitutions.push(*binder);
                values.push(self.copy_alias_type(value, span)?);
            }
        }
        self.instantiate_trait_domain(domain, &substitutions, &values, span)
    }

    pub(super) fn check_trait_defaults(
        &mut self,
        owner: OwnerId,
        domains: &[Term],
    ) -> Result<(), Error> {
        let clauses = self.type_clause_params(owner);
        let inherited = self.type_parameters[&owner]
            .len()
            .saturating_sub(clauses.len());
        let parameters = self.type_parameters[&owner][inherited..].to_vec();
        let domains = &domains[inherited..];
        self.in_formal_declaration(owner, |this| {
            this.in_required_comptime = true;
            this.context = this.definition_context(owner);
            this.input_facts.supplied = this.input_facts.supplied.child(
                &[],
                &[],
                &mut this.required_steps,
                this.package.item(owner).unwrap().span,
            )?;
            // Captured parent inputs are already in lexical scope before the
            // member's own telescope, including in its default expressions.
            for parameter in this.nominal_captures(owner, this.package.item(owner).unwrap().span)? {
                if let Some(domain) = this
                    .trait_input_domain(parameter)
                    .filter(|ty| Sort::of_comptime_domain(ty) == Sort::ComptimeValue)
                {
                    this.install_abstract_clause_input(
                        parameter,
                        &domain,
                        this.package.item(owner).unwrap().span,
                    )?;
                }
            }
            this.forbidden_default_inputs.extend(&parameters);
            for (slot, clause) in clauses.iter().enumerate() {
                if let hir::clause::ClauseParamKind::Optional(_, _, value) = clause.kind.unquoted()
                {
                    if let Term::Lift(inner) = &domains[slot] {
                        this.check_runtime_default(owner, value, inner)?;
                    } else if matches!(
                        this.package.item(owner).map(|item| &item.kind),
                        Some(
                            ItemKind::Struct(_)
                                | ItemKind::Enum(_)
                                | ItemKind::Newtype(..)
                                | ItemKind::TypeAlias(..)
                        )
                    ) && this.default_domain_has_rigid(&domains[slot], value.span)?
                    {
                        this.dependent_normal_argument(value, 0)?;
                    } else {
                        this.expr(value, Some(&domains[slot]))?;
                    }
                }
                this.forbidden_default_inputs.remove(&parameters[slot]);
                if Sort::of_comptime_domain(&domains[slot]) == Sort::ComptimeValue {
                    this.install_abstract_clause_input(
                        parameters[slot],
                        &domains[slot],
                        clause.span,
                    )?;
                }
            }
            Ok(())
        })
    }

    fn install_abstract_clause_input(
        &mut self,
        parameter: DeclarationId,
        domain: &Term,
        span: Span,
    ) -> Result<(), Error> {
        let binding = self.spread_binding(span)?;
        let value = Term::Rigid {
            declaration: parameter,
            sort: Sort::ComptimeValue,
        };
        self.input_facts.supplied.supply(
            binding,
            domain,
            &value,
            &mut self.required_steps,
            span,
        )?;
        self.locals.insert(binding, domain.clone());
        self.immutable.insert(binding);
        self.normal_default_bindings
            .insert(parameter, (binding, domain.clone()));
        Ok(())
    }

    /// Fix an explicitly supplied positional prefix; remaining declaration
    /// inputs are solved by the ordinary call candidate, not guessed here.
    pub(super) fn partial_positional_clause_prefix(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'_>],
        fixed: &[Term],
        span: Span,
    ) -> Result<Option<Vec<Term>>, Error> {
        let clauses = self.type_clause_params(owner);
        let count = self.type_parameters[&owner].len();
        let inherited = count.saturating_sub(clauses.len());
        if fixed.len() < inherited
            || fixed.len() > count
            || args.is_empty()
            || args.len() >= count - fixed.len()
            || !args.iter().all(|arg| matches!(arg, Arg::Positional(_)))
        {
            return Ok(None);
        }
        let offset = fixed.len() - inherited;
        let remaining = &clauses[offset..];
        let is_mandatory_positional = |clause: &hir::clause::ClauseParam<'_>| {
            !matches!(
                clause.kind.unquoted(),
                hir::clause::ClauseParamKind::Optional(..)
                    | hir::clause::ClauseParamKind::Varadic(..)
            )
        };
        if !remaining[..args.len()].iter().all(is_mandatory_positional)
            || !remaining[args.len()..].iter().any(is_mandatory_positional)
        {
            return Ok(None);
        }
        let domains = self.trait_domains(owner)?;
        let mut supplied = vec![None; clauses.len()];
        for (slot, value) in fixed[inherited..].iter().enumerate() {
            supplied[slot] = Some(value.clone());
        }
        let mut result = fixed.to_vec();
        for arg in args {
            let Arg::Positional(value) = arg else {
                unreachable!()
            };
            let slot = result.len() - inherited;
            let domain = self.supplied_trait_domain(
                owner,
                &domains[result.len()],
                supplied.iter().map(Option::as_ref),
                &fixed[..inherited],
                None,
                span,
            )?;
            let value = self.normal_value_argument(value, &domain)?;
            supplied[slot] = Some(value.clone());
            result.push(value);
        }
        Ok(Some(result))
    }

    pub(super) fn trait_clause_arguments(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'_>],
        subject: Option<&Term>,
        span: Span,
        domains: &[Term],
    ) -> Result<Vec<Term>, Error> {
        self.trait_clause_arguments_with_environment(owner, args, subject, span, domains, None)
    }

    pub(super) fn trait_clause_arguments_with_environment(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'_>],
        subject: Option<&Term>,
        span: Span,
        domains: &[Term],
        defaults: Option<&BTreeMap<DeclarationId, std::sync::Arc<Term>>>,
    ) -> Result<Vec<Term>, Error> {
        self.trait_clause_arguments_with_prefix(
            owner,
            args,
            subject,
            span,
            domains,
            defaults,
            Vec::new(),
        )
    }

    pub(super) fn trait_clause_arguments_with_prefix(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'_>],
        subject: Option<&Term>,
        span: Span,
        domains: &[Term],
        defaults: Option<&BTreeMap<DeclarationId, std::sync::Arc<Term>>>,
        prefix: Vec<Term>,
    ) -> Result<Vec<Term>, Error> {
        self.prepare_clause_arguments(
            owner,
            args,
            subject,
            span,
            domains,
            defaults,
            prefix,
            None,
            vec![],
        )
        .map(|plan| plan.1)
    }

    /// A direct invocation can solve missing mandatory slots from its ordinary
    /// arguments. A standalone specialization still needs a complete telescope.
    pub(super) fn with_partial_named_call_plan<'src, R>(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'src>],
        site: &Expr<'_>,
        ordinary: &[Arg<'_>],
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
        finish: impl FnOnce(&mut Self, type_defaults::FunctionTypePlan<'src>) -> Result<R, Error>,
    ) -> Result<Option<R>, Error> {
        let prefix = self.lexical_function_arguments(owner, site.span)?;
        self.with_partial_named_call_plan_with_prefix(
            owner,
            args,
            site,
            ordinary,
            &[],
            prefix,
            expected,
            partial,
            finish,
        )
    }

    pub(super) fn with_partial_named_call_plan_with_prefix<'src, R>(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'src>],
        site: &Expr<'_>,
        ordinary: &[Arg<'_>],
        receiver_types: &[Option<Term>],
        prefix: Vec<Term>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
        finish: impl FnOnce(&mut Self, type_defaults::FunctionTypePlan<'src>) -> Result<R, Error>,
    ) -> Result<Option<R>, Error> {
        let span = site.span;
        if args.is_empty() {
            return Ok(None);
        }
        let Some(flat) = arguments::literal_spread_arguments(args) else {
            return Ok(None);
        };
        let clauses = self.type_clause_params(owner);
        let ids = &self.type_parameters[&owner];
        let inherited = ids.len().saturating_sub(clauses.len());
        if prefix.len() != inherited {
            return Ok(None);
        }
        let positional = flat
            .iter()
            .filter(|arg| matches!(arg, Arg::Positional(_)))
            .count();
        let mandatory_non_variadic: Vec<_> = clauses
            .iter()
            .enumerate()
            .filter(|(_, clause)| {
                !matches!(
                    clause.kind.unquoted(),
                    hir::clause::ClauseParamKind::Optional(..)
                        | hir::clause::ClauseParamKind::Varadic(..)
                )
            })
            .map(|(slot, _)| slot)
            .collect();
        if positional >= mandatory_non_variadic.len() {
            return Ok(None);
        }
        let omitted: Vec<_> = mandatory_non_variadic
            .into_iter()
            .skip(positional)
            .collect();
        let domains = self.trait_domains(owner)?;
        let ids = &self.type_parameters[&owner];
        let missing_types: Vec<_> = omitted
            .into_iter()
            .map(|slot| slot + prefix.len())
            .filter(|slot| domains.get(*slot) == Some(&p(P::Type)))
            .filter_map(|slot| ids.get(slot).copied())
            .collect();
        let mut needed = BTreeSet::new();
        if !missing_types.is_empty() {
            for argument in &flat {
                if let Arg::Named(name, _) = argument
                    && let Some(index) = clauses
                        .iter()
                        .position(|clause| clause.name.name == name.name)
                    && let Some(domain) = domains.get(prefix.len() + index)
                {
                    needed.extend(input_observation::pending_domain_inputs(
                        domain,
                        missing_types.iter().map(|id| (*id, false)),
                        &mut self.required_steps,
                        span,
                    )?);
                }
            }
        }
        let needed: Vec<_> = missing_types
            .into_iter()
            .filter(|id| needed.contains(id))
            .collect();
        let evidence = self.observed_call_clause_types_with_prefix(
            owner,
            site,
            ordinary,
            &prefix,
            receiver_types,
            expected,
            partial,
            &needed,
        )?;
        let mut locals = Vec::new();
        let result = self
            .prepare_clause_arguments(
                owner,
                &flat,
                None,
                span,
                &domains,
                None,
                prefix,
                Some(&mut locals),
                evidence,
            )
            .and_then(|plan| finish(self, plan));
        for id in locals {
            self.lexical_input_domains.remove(&id);
        }
        result.map(Some)
    }

    fn call_clause_binder(
        &mut self,
        owner: OwnerId,
        domain: Term,
        locals: &mut Vec<DeclarationId>,
        span: Span,
    ) -> Result<nir::DeclarationParameter, Error> {
        let binder = nir::DeclarationParameter {
            declaration: self.fresh_type_binder(owner, span)?.declaration,
            sort: Sort::of_comptime_domain(&domain),
        };
        locals.push(binder.declaration);
        self.lexical_input_domains
            .insert(binder.declaration, domain);
        Ok(binder)
    }

    fn prepare_clause_arguments<'src>(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'src>],
        subject: Option<&Term>,
        span: Span,
        domains: &[Term],
        defaults: Option<&BTreeMap<DeclarationId, std::sync::Arc<Term>>>,
        prefix: Vec<Term>,
        mut inference_locals: Option<&mut Vec<DeclarationId>>,
        evidence: Vec<(DeclarationId, Term)>,
    ) -> Result<type_defaults::FunctionTypePlan<'src>, Error> {
        let clauses = self.type_clause_params(owner);
        let all_parameters = self.type_parameters[&owner].clone();
        if all_parameters.len() != prefix.len() + clauses.len()
            || domains.len() != all_parameters.len()
        {
            return Err(error(span, "clause input prefix arity mismatch"));
        }
        let parameters = all_parameters[prefix.len()..].to_vec();
        let mut supplied: Vec<Option<Term>> = vec![None; clauses.len()];
        for (id, ty) in evidence {
            let slot = parameters
                .iter()
                .position(|p| *p == id)
                .ok_or_else(|| error(span, "inferred input is outside the call telescope"))?;
            supplied[slot] = Some(ty);
        }
        let mut destinations = forward::ClauseDomains::new(
            owner,
            &all_parameters,
            domains,
            &prefix,
            subject,
            &clauses,
            args,
            span,
        );
        let domains = &domains[prefix.len()..];
        let mut pending_explicit = vec![None; clauses.len()];
        let mut pending_runtime = vec![None; clauses.len()];
        let mut positional = 0;
        // Explicit inputs run in caller/source order. Defaults run afterwards
        // in the definition environment; no caller name becomes a default.
        let mut pending: std::collections::VecDeque<_> = args.iter().cloned().collect();
        while let Some(arg) = pending.pop_front() {
            let (name, value) = match arg {
                Arg::Positional(value) => (None, value),
                Arg::Named(name, value) => (Some(name), value),
                Arg::Expand(value) => {
                    if matches!(value.kind, H::Unit) {
                        continue;
                    }
                    if let H::Tuple(fields) = value.kind {
                        self.required_steps = self
                            .required_steps
                            .checked_sub(fields.len() as u64)
                            .ok_or_else(|| {
                                error(value.span, "trait input packet budget exhausted")
                            })?;
                        for field in fields.iter().rev() {
                            pending.push_front(Arg::Positional(field));
                        }
                        continue;
                    }
                    // Infer only an unambiguous positional layout. The layout
                    // probe reads signatures/shapes and never invokes a packet.
                    let remaining_slots: Vec<_> = (positional..clauses.len())
                        .filter(|slot| {
                            !matches!(
                                clauses[*slot].kind.unquoted(),
                                hir::clause::ClauseParamKind::Optional(..)
                            )
                        })
                        .collect();
                    let remaining_args: Vec<_> = std::iter::once(Arg::Expand(value))
                        .chain(pending.iter().cloned())
                        .collect();
                    let empty = remaining_args
                        .iter()
                        .enumerate()
                        .filter_map(|(index, arg)| {
                            matches!(arg, Arg::Expand(expr) if matches!(expr.kind, H::Unit))
                                .then_some((index, 0))
                        })
                        .collect();
                    let layout = self.spread_packet_layout_with_widths(
                        &remaining_args,
                        &remaining_slots,
                        value.span,
                        &empty,
                    )?;
                    let mut context = None;
                    if let Some(slots) = &layout[0] {
                        let mut types = Vec::new();
                        let mut ready = true;
                        for slot in slots {
                            let (domain, available) =
                                destinations.checking_domain(self, *slot, &supplied, value.span)?;
                            if !available {
                                ready = false;
                                break;
                            }
                            types.push(domain);
                        }
                        if ready {
                            context = Some(self.tuple_value_type(types, value.span)?);
                        }
                    }
                    let (packet, ty) = self.required_typed_expression(value, context.as_ref())?;
                    let Term::Tuple(fields) = self.structural_type(&ty, value.span)? else {
                        return Err(error(value.span, "trait argument spread requires a tuple"));
                    };
                    let comptime_interpretor::Value::Tuple(values) = packet else {
                        return Err(error(
                            value.span,
                            "trait argument spread did not produce a tuple",
                        ));
                    };
                    if fields.len() != values.len() {
                        return Err(error(value.span, "trait argument packet shape mismatch"));
                    }
                    for (actual, element) in fields.into_iter().zip(values) {
                        while positional < clauses.len()
                            && matches!(
                                clauses[positional].kind.unquoted(),
                                hir::clause::ClauseParamKind::Optional(..)
                            )
                        {
                            positional += 1;
                        }
                        let slot = positional;
                        positional += 1;
                        if slot >= clauses.len() {
                            return Err(error(value.span, "trait argument count mismatch"));
                        }
                        if supplied[slot].is_some()
                            || pending_explicit[slot].is_some()
                            || pending_runtime[slot].is_some()
                        {
                            return Err(error(value.span, "duplicate trait argument"));
                        }
                        let element = match element {
                            comptime_interpretor::Value::TypeParameter(declaration)
                                if actual == p(P::Type) =>
                            {
                                Term::Rigid {
                                    declaration,
                                    sort: Sort::Type,
                                }
                            }
                            element => self.required_normal_term(element, value.span)?,
                        };
                        let field = ExplicitClause::computed(element, actual, value.span);
                        let (domain, ready) =
                            destinations.checking_domain(self, slot, &supplied, value.span)?;
                        if ready {
                            let actual = field.admit(self, &domain)?;
                            destinations.confirm(self, slot, &actual, value.span)?;
                            supplied[slot] = Some(actual);
                        } else {
                            pending_explicit[slot] = Some(field);
                        }
                    }
                    continue;
                }
                _ => return Err(error(span, "unsupported trait argument routing protocol")),
            };
            let slot = if let Some(name) = name {
                clauses
                    .iter()
                    .position(|clause| {
                        clause.name.name == name.name
                            && matches!(
                                clause.kind.unquoted(),
                                hir::clause::ClauseParamKind::Optional(..)
                                    | hir::clause::ClauseParamKind::Varadic(..)
                            )
                    })
                    .ok_or_else(|| error(span, "unknown named trait argument"))?
            } else {
                while positional < clauses.len()
                    && matches!(
                        clauses[positional].kind.unquoted(),
                        hir::clause::ClauseParamKind::Optional(..)
                            | hir::clause::ClauseParamKind::Varadic(..)
                    )
                {
                    positional += 1;
                }
                let slot = positional;
                positional += 1;
                slot
            };
            if slot >= domains.len() {
                return Err(error(span, "trait argument count mismatch"));
            }
            if supplied[slot].is_some()
                || pending_explicit[slot].is_some()
                || pending_runtime[slot].is_some()
            {
                return Err(error(span, "duplicate trait argument"));
            }
            let (domain, ready) =
                destinations.checking_domain(self, slot, &supplied, value.span)?;
            if !ready && (clauses[slot].kind.is_quote() || matches!(domain, Term::Lift(_))) {
                pending_runtime[slot] = Some(value);
                continue;
            }
            // A closed literal expression can receive its context after earlier
            // slots settle. Producers with observable evaluation stay in source order.
            if !ready && self.is_closed_input_literal(value)? {
                pending_explicit[slot] = Some(ExplicitClause::Contextual(value));
                continue;
            }
            if !ready && let Some(selection) = Selection::prepare_clause(self, value)? {
                pending_explicit[slot] = Some(selection);
                continue;
            }
            if !ready {
                // Preserve source-order invocation when an earlier declaration
                // slot is supplied later (or by a default). The expression's
                // own checked type is retained for the final domain check.
                let symbolic_domain = if let H::ResolvedClauseParam(_, id) = value.kind {
                    let input = self.visible_clause_input(id, value.span)?;
                    self.trait_input_domain(input)
                } else {
                    None
                };
                let (input, actual) = if let Some(actual) = symbolic_domain {
                    // A caller clause is already a stable symbolic input.
                    // Keep it symbolic while the callee's domain awaits an
                    // earlier default; no invocation can supply its local yet.
                    let actual = self.substituted_trait_domain(&actual, value.span)?;
                    let input = self.normal_value_argument(value, &actual)?;
                    (input, actual)
                } else {
                    let (computed, actual) = self.required_typed_expression(value, None)?;
                    (self.required_normal_term(computed, value.span)?, actual)
                };
                pending_explicit[slot] = Some(ExplicitClause::computed(input, actual, value.span));
            } else {
                let actual = self.normal_value_argument(value, &domain)?;
                destinations.confirm(self, slot, &actual, value.span)?;
                supplied[slot] = Some(actual);
            }
        }
        let mut observations = destinations.observed;
        struct CallerScope {
            owner: Option<OwnerId>,
            context: crate::ptc::Context,
            aliases: DeclarationBindings<Term>,
            forbidden: BTreeSet<DeclarationId>,
            bindings: DeclarationBindings<(n::LocalId, Term)>,
            value_bindings: DeclarationBindings<n::LocalId>,
        }
        impl CallerScope {
            fn swap(&mut self, checker: &mut Checker<'_, '_>) {
                std::mem::swap(&mut self.owner, &mut checker.signature_owner);
                std::mem::swap(&mut self.context, &mut checker.context);
                std::mem::swap(&mut self.aliases, &mut checker.alias_substitution);
                std::mem::swap(&mut self.forbidden, &mut checker.forbidden_default_inputs);
                std::mem::swap(&mut self.bindings, &mut checker.normal_default_bindings);
                std::mem::swap(&mut self.value_bindings, &mut checker.alias_value_bindings);
            }
            fn with_caller<R>(
                &mut self,
                checker: &mut Checker<'_, '_>,
                run: impl FnOnce(&mut Checker<'_, '_>) -> R,
            ) -> R {
                self.swap(checker);
                let result = run(checker);
                self.swap(checker);
                result
            }
        }
        let mut caller_scope = CallerScope {
            owner: self.signature_owner.replace(owner),
            context: self.context.clone(),
            aliases: self.alias_substitution.clone(),
            forbidden: self.forbidden_default_inputs.clone(),
            bindings: self.normal_default_bindings.clone(),
            value_bindings: self.alias_value_bindings.clone(),
        };
        if let Some(environment) = defaults {
            self.alias_substitution.extend(environment.clone());
        }
        if let Some(environment) = defaults {
            for parameter in environment.keys() {
                self.normal_default_bindings.remove(parameter);
                self.alias_value_bindings.remove(parameter);
            }
        }
        // Explicit inputs were evaluated in the caller. Defaults now belong to
        // this application, even when a recursive generator reuses binder IDs.
        for parameter in &parameters {
            self.normal_default_bindings.remove(parameter);
        }
        self.context = self.definition_context(owner);
        if let Some(subject) = subject {
            self.alias_substitution.insert(
                declaration(self.package, &self.package_identities, owner),
                std::sync::Arc::new(subject.clone()),
            );
        }
        let result = (|| {
            for (parameter, value) in all_parameters.iter().zip(&prefix) {
                self.alias_substitution
                    .insert(*parameter, std::sync::Arc::new(value.clone()));
                self.normal_default_bindings.remove(parameter);
                self.alias_value_bindings.remove(parameter);
            }
            let mut plan = (Vec::new(), prefix, Vec::new());
            for (slot, supplied) in supplied.into_iter().enumerate() {
                let value = if let Some(value) = supplied {
                    value
                } else if let Some(explicit) = pending_explicit[slot].take() {
                    let span = explicit.span();
                    let domain = self.substituted_trait_domain(&domains[slot], span)?;
                    let dependencies = self.term_declaration_inputs(&domain, span)?;
                    let waiting: Vec<_> = plan
                        .0
                        .iter()
                        .copied()
                        .filter(|id| dependencies.contains(id))
                        .collect();
                    if let Some(locals) = inference_locals
                        .as_deref_mut()
                        .filter(|_| !waiting.is_empty())
                    {
                        let binder = self.call_clause_binder(owner, domain, locals, span)?;
                        plan.2.push(type_defaults::PendingClause {
                            slot: plan.1.len(),
                            binder: binder.declaration,
                            dependencies: waiting,
                            explicit: Some(explicit),
                            observed_type: None,
                        });
                        plan.0.push(binder.declaration);
                        Term::Rigid {
                            declaration: binder.declaration,
                            sort: binder.sort,
                        }
                    } else {
                        caller_scope.with_caller(self, |this| explicit.admit(this, &domain))?
                    }
                } else if let Some(runtime_expr) = pending_runtime[slot] {
                    let domain =
                        self.substituted_trait_domain(&domains[slot], runtime_expr.span)?;
                    caller_scope.with_caller(self, |this| {
                        this.normal_value_argument(runtime_expr, &domain)
                    })?
                } else if let Some(locals) = inference_locals.as_deref_mut() {
                    // Allocate a call-local binder before admitting an omitted
                    // slot. An explicit argument may refer to the very same
                    // declaration in a recursive caller.
                    let domain = self.substituted_trait_domain(&domains[slot], span)?;
                    let binder = self.call_clause_binder(owner, domain, locals, span)?;
                    caller_scope.with_caller(self, |this| {
                        this.plan_omitted_function_clause(
                            owner,
                            &binder,
                            Some((slot, &clauses[slot])),
                            &mut plan,
                            span,
                        )
                    })?;
                    let value = plan.1.last().expect("planned clause slot");
                    if let Some(expected) = observations.remove(&slot) {
                        if let Some(pending) =
                            plan.2.last_mut().filter(|p| p.binder == binder.declaration)
                        {
                            pending.observed_type = Some(expected);
                        } else {
                            caller_scope.with_caller(self, |this| {
                                this.require_type_identity(value, &expected, span)
                            })?;
                        }
                    }
                    self.alias_substitution
                        .insert(parameters[slot], std::sync::Arc::new(value.clone()));
                    continue;
                } else {
                    let hir::clause::ClauseParamKind::Optional(_, _, value) =
                        *clauses[slot].kind.unquoted()
                    else {
                        return Err(error(span, "trait argument count mismatch"));
                    };
                    if self.active_type_defaults.len() >= 64
                        || !self.active_type_defaults.insert((owner, slot))
                    {
                        return Err(error(span, "cyclic or excessively deep trait default"));
                    }
                    self.forbidden_default_inputs
                        .extend(parameters[slot..].iter().copied());
                    let result = (|| {
                        let domain = self.substituted_trait_domain(&domains[slot], value.span)?;
                        if matches!(domain, Term::Lift(_)) {
                            let prefix_args: Vec<_> = subject
                                .cloned()
                                .into_iter()
                                .chain(plan.1.iter().cloned())
                                .collect();
                            self.default_runtime_argument(
                                owner,
                                parameters[slot],
                                caller_scope.owner,
                                &prefix_args,
                                value,
                                &domain,
                                span,
                            )
                        } else {
                            self.normal_value_argument(value, &domain)
                        }
                    })();
                    self.forbidden_default_inputs = caller_scope.forbidden.clone();
                    self.active_type_defaults.remove(&(owner, slot));
                    result?
                };
                if let Some(expected) = observations.remove(&slot) {
                    caller_scope.with_caller(self, |this| {
                        this.require_type_identity(&value, &expected, span)
                    })?;
                }
                self.alias_substitution
                    .insert(parameters[slot], std::sync::Arc::new(value.clone()));
                plan.1.push(value);
            }
            Ok(plan)
        })();
        caller_scope.swap(self);
        result
    }
}
