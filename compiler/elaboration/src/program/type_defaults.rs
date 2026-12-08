//! Type-valued clause routing and default checking for nominal declarations.
use super::*;
use comptime_interpretor::Value;

#[derive(Clone)]
pub(super) struct PendingClause<'hir> {
    pub slot: usize,
    pub binder: DeclarationId,
    pub dependencies: Vec<DeclarationId>,
    pub explicit: Option<trait_inputs::ExplicitClause<'hir>>,
    pub observed_type: Option<Term>,
}

pub(super) type FunctionTypePlan<'hir> = (Vec<DeclarationId>, Vec<Term>, Vec<PendingClause<'hir>>);

impl<'h> Checker<'_, 'h> {
    /// Packet layout is independent of its element domains. Keep unresolved
    /// domains outside typed NIR until the caller can provide their context.
    pub(super) fn clause_packet_layout(
        &mut self,
        args: &[Arg<'_>],
        domains: &[Term],
        span: Span,
    ) -> Result<Vec<Option<Vec<Term>>>, Error> {
        if !args.iter().any(|arg| matches!(arg, Arg::Expand(_))) {
            return Ok(vec![None; args.len()]);
        }
        let empty = args
            .iter()
            .enumerate()
            .filter_map(|(index, arg)| {
                matches!(arg, Arg::Expand(value) if matches!(value.kind, H::Unit))
                    .then_some((index, 0))
            })
            .collect();
        self.spread_packet_layout_with_widths(args, domains, span, &empty)
    }

    pub(super) fn type_input_routing_error(kind: input_routing::FailureKind, span: Span) -> Error {
        use input_routing::FailureKind as F;
        error(
            span,
            match kind {
                F::UnknownName => "unknown named type argument".into(),
                F::Duplicate => "duplicate type argument".into(),
                F::TooMany | F::PacketTargetsCollection => "type argument count mismatch".into(),
                _ => kind.to_string(),
            },
        )
    }

    /// Concrete declaration arguments are required computations. A tuple
    /// producer executes once, including an empty packet; its fields must be
    /// Type values. Literal packets keep symbolic declaration binders intact.
    pub(super) fn expanded_type_inputs(
        &mut self,
        args: &[Arg<'_>],
        count: usize,
        span: Span,
    ) -> Result<Vec<(Option<hir::common::Ident>, Term)>, Error> {
        self.expand_type_inputs_with(args, count, span, CompletedType::identity)
    }

    pub(super) fn expand_type_inputs_with<T>(
        &mut self,
        args: &[Arg<'_>],
        count: usize,
        span: Span,
        consume: impl Fn(CompletedType, Span) -> Result<T, Error>,
    ) -> Result<Vec<(Option<hir::common::Ident>, T)>, Error> {
        let mut inputs = Vec::new();
        let contexts = self
            .clause_packet_layout(args, &vec![p(P::Type); count], span)?
            .into_iter()
            .map(|fields| {
                fields
                    .map(|fields| self.tuple_value_type(fields, span))
                    .transpose()
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (index, arg) in args.iter().enumerate() {
            match arg {
                Arg::Positional(value) => {
                    inputs.push((None, consume(self.completed_type(value)?, value.span)?))
                }
                Arg::Named(name, value) => inputs.push((
                    Some(*name),
                    consume(self.completed_type(value)?, value.span)?,
                )),
                Arg::Expand(value) => {
                    if matches!(value.kind, H::Unit) {
                        continue;
                    }
                    if let H::Tuple(fields) = value.kind {
                        for field in fields {
                            inputs.push((None, consume(self.completed_type(field)?, field.span)?));
                        }
                    } else {
                        let (packet, ty) =
                            self.required_typed_expression(value, contexts[index].as_ref())?;
                        let Term::Tuple(fields) = self.structural_type(&ty, value.span)? else {
                            return Err(error(
                                value.span,
                                "type argument spread requires a tuple of Type values",
                            ));
                        };
                        for field in &fields {
                            self.require(field, &p(P::Type), value.span)?;
                        }
                        let Value::Tuple(values) = packet else {
                            return Err(error(
                                value.span,
                                "type argument spread did not produce a tuple",
                            ));
                        };
                        for value in values {
                            let ty = match value {
                                Value::Type(ty) => CompletedType::Identity(ty),
                                Value::Description(leaf) => CompletedType::Description(leaf),
                                Value::TypeParameter(declaration) => {
                                    CompletedType::Identity(Term::Rigid {
                                        declaration,
                                        sort: Sort::Type,
                                    })
                                }
                                _ => {
                                    return Err(error(
                                        span,
                                        "type argument spread element must be a Type value",
                                    ));
                                }
                            };
                            inputs.push((None, consume(ty, span)?));
                        }
                    }
                }
                _ => return Err(error(span, "unsupported type argument routing protocol")),
            }
        }
        Ok(inputs)
    }

    pub(super) fn type_clause_params(
        &self,
        owner: OwnerId,
    ) -> std::borrow::Cow<'h, [hir::clause::ClauseParam<'h>]> {
        use std::borrow::Cow;
        match &self.package.item(owner).unwrap().kind {
            ItemKind::Trait(def) => Cow::Borrowed(def.clause_params),
            ItemKind::EffectGroup(group) => Cow::Borrowed(group.clause_params),
            ItemKind::Struct(def) => Cow::Borrowed(def.clause_params),
            ItemKind::Enum(def) => Cow::Borrowed(def.clause_params),
            ItemKind::Impl(def) => Cow::Borrowed(def.clause_params),
            ItemKind::Deriver(def) => Cow::Borrowed(def.clause_params),
            ItemKind::Derive(req) => Cow::Borrowed(req.clause_params),
            ItemKind::TypeAlias(_, clauses, _) | ItemKind::Newtype(_, clauses, _) => {
                Cow::Borrowed(clauses)
            }
            ItemKind::Fn(sig, _)
            | ItemKind::Case(sig, _)
            | ItemKind::FnDeclaration(sig)
            | ItemKind::Effect(sig, _) => Cow::Borrowed(sig.clause_params),
            ItemKind::Const(annotation, _) => function_types::normal_form_inputs(annotation)
                .into_iter()
                .flatten()
                .filter_map(|input| {
                    let (name, kind) = match input.kind {
                        TyParamKind::Varadic(name, ty) => {
                            (name, hir::clause::ClauseParamKind::Varadic(name, ty))
                        }
                        TyParamKind::PositionalDependencyCatched(name, ty) => {
                            (name, hir::clause::ClauseParamKind::Positional(name, ty))
                        }
                        TyParamKind::Positional(ty) => {
                            // An unnamed callable input still has a positional
                            // slot. The empty name cannot be written as a source
                            // argument label and creates no public named entry.
                            let name = hir::common::Ident::new("", input.span);
                            (name, hir::clause::ClauseParamKind::Positional(name, ty))
                        }
                        _ => return None,
                    };
                    Some(hir::clause::ClauseParam {
                        hir_id: input.hir_id,
                        definition: None,
                        name,
                        kind,
                        span: input.span,
                    })
                })
                .collect(),
            _ => Cow::Borrowed(&[]),
        }
    }

    pub(super) fn has_optional_type_clauses(&self, owner: OwnerId) -> bool {
        self.type_clause_params(owner).iter().any(|clause| {
            matches!(
                clause.kind.unquoted(),
                hir::clause::ClauseParamKind::Optional(..)
            )
        })
    }

    /// Build a Type-valued application while retaining computations and their
    /// source order. Fresh bindings let defaults reuse preceding inputs once.
    pub(super) fn defaulted_type_expression(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'_>],
        span: Span,
        expected: Option<&Term>,
    ) -> Result<n::Expr, Error> {
        self.defaulted_type_expression_in(owner, args, span, expected, None)
    }

    pub(super) fn defaulted_type_expression_in(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'_>],
        span: Span,
        expected: Option<&Term>,
        caller: Option<&nominal::InputEnvironment<'_>>,
    ) -> Result<n::Expr, Error> {
        if let Some(value) =
            self.contextual_nominal_expression_in(owner, args, span, expected, caller)?
        {
            return Ok(value);
        }
        self.build_type_instance(owner, args, span, expected, caller)
            .map(|(value, _)| value)
    }

    /// Retain the prepared input values for a selected member of this instance.
    /// Local inputs refer to bindings in the returned expression's outer block.
    pub(super) fn prepared_type_instance(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'_>],
        span: Span,
        expected: Option<&Term>,
    ) -> Result<(n::Expr, Vec<n::Expr>), Error> {
        self.build_type_instance(owner, args, span, expected, None)
    }

    fn build_type_instance(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'_>],
        span: Span,
        expected: Option<&Term>,
        caller: Option<&nominal::InputEnvironment<'_>>,
    ) -> Result<(n::Expr, Vec<n::Expr>), Error> {
        let parameters = self.type_parameters[&owner].clone();
        let mut domains = self.trait_domains(owner)?;
        if domains.is_empty() {
            domains.resize(parameters.len(), p(P::Type));
        }
        let saved_normal_bindings = self.normal_default_bindings.clone();
        let saved_locals = self.locals.clone();
        let saved_substitution = self.alias_substitution.clone();
        let saved_bindings = self.alias_value_bindings.clone();
        let saved_owner = self.signature_owner;
        let saved_context = self.context.clone();
        let saved_mode = self.in_required_comptime;
        let result = (|| {
            // A recursive use has a fresh own telescope; only selected lexical
            // captures specialize its domains before explicit input checking.
            for parameter in &parameters {
                self.alias_substitution.remove(parameter);
            }
            let domains = domains
                .iter()
                .map(|domain| self.substituted_trait_domain(domain, span))
                .collect::<Result<Vec<_>, _>>()?;
            self.alias_substitution = saved_substitution.clone();
            let telescope = self
                .input_binders(&parameters)
                .into_iter()
                .zip(&domains)
                .map(|(binder, domain)| (binder.declaration, binder.sort, domain.clone()))
                .collect::<Vec<_>>();
            let defaults = nominal::InputEnvironment {
                substitution: &saved_substitution,
                bindings: &saved_bindings,
                normal_bindings: &saved_normal_bindings,
                context: &saved_context,
            };
            if let Some(caller) = caller {
                self.alias_substitution = caller.substitution.clone();
                self.alias_value_bindings = caller.bindings.clone();
                self.normal_default_bindings = caller.normal_bindings.clone();
                self.context = caller.context.clone();
            }
            let prepared = self.planned_typed_declaration_inputs(
                owner,
                args,
                span,
                telescope,
                Some(&defaults),
            )?;
            self.alias_substitution = saved_substitution.clone();
            self.alias_value_bindings = saved_bindings.clone();
            self.normal_default_bindings = saved_normal_bindings.clone();
            self.context = saved_context.clone();
            let n::ClauseOperands {
                mut statements,
                arguments,
                ..
            } = prepared.operands;
            for argument in &arguments {
                if let K::Local(binding) = &argument.kind {
                    self.locals.insert(*binding, argument.ty.clone());
                }
            }
            let mut prepared_arguments = arguments.clone();
            let body =
                if let ItemKind::TypeAlias(value, ..) = &self.package.item(owner).unwrap().kind {
                    self.alias_value_expression(owner, value, arguments, span)?
                } else {
                    let formation = prepared.observations.into_formation();
                    let mut terms = formation.terms;
                    let mut deferred = formation.deferred;
                    deferred.extend(
                        self.nominal_captures(owner, span)?
                            .into_iter()
                            .filter(|id| {
                                self.alias_value_bindings.contains_key(id)
                                    || self
                                        .trait_input_domain(*id)
                                        .is_some_and(|domain| domain != p(P::Type))
                            }),
                    );
                    self.check_formation_application(
                        owner,
                        FormationInputs {
                            terms: terms.clone(),
                            deferred: deferred.clone(),
                            environment: DeclarationBindings::default(),
                            ordinary_inputs: Vec::new(),
                            ordinary_check_caps: false,
                            ordinary_check_reqs: false,
                            ordinary_only: false,
                        },
                        span,
                    )?;
                    let normal_head = self.normal_parameters.contains_key(&owner);
                    let mut arguments = arguments;
                    if !normal_head {
                        let captures = self.nominal_capture_expressions(owner, span)?;
                        let captures = captures
                            .into_iter()
                            .map(|capture| self.bind_type_input(capture, &mut statements, span))
                            .collect::<Result<Vec<_>, _>>()?;
                        // Member projection consumes the complete container
                        // telescope, including its lexical environment. Reuse
                        // these expressions; do not evaluate captures again.
                        prepared_arguments.extend(captures.iter().cloned());
                        terms.extend(captures.iter().filter_map(|capture| match &capture.kind {
                            K::TypeValue(ty) => Some(ty.clone()),
                            _ => None,
                        }));
                        arguments.extend(captures);
                    }
                    let kind = if normal_head {
                        K::NormalFormType {
                            plan: None,
                            head: declaration(self.package, &self.package_identities, owner),
                            arguments: arguments
                                .into_iter()
                                .map(n::NormalFormArgument::Value)
                                .collect(),
                        }
                    } else if deferred.is_empty() {
                        K::TypeValue(Term::Nominal {
                            declaration: declaration(self.package, &self.package_identities, owner),
                            arguments: terms,
                        })
                    } else {
                        self.ensure_nominal(owner, span)?;
                        K::NominalType {
                            preparations: vec![],
                            bindings: None,
                            order: None,
                            declaration: declaration(self.package, &self.package_identities, owner),
                            arguments: arguments
                                .into_iter()
                                .map(n::NormalFormArgument::Value)
                                .collect(),
                        }
                    };
                    n::Expr {
                        source: source(span),
                        ty: p(P::Type),
                        kind,
                    }
                };
            let ty = if statements.iter().any(|value| is_never(&value.ty)) {
                p(P::Never)
            } else {
                body.ty.clone()
            };
            if let Some(expected) = expected {
                self.require_expression(&ty, expected, span)?;
            }
            if statements.is_empty() {
                Ok((body, prepared_arguments))
            } else {
                Ok((
                    n::Expr {
                        source: source(span),
                        ty,
                        kind: K::Block {
                            statements,
                            result: Some(Box::new(body)),
                        },
                    },
                    prepared_arguments,
                ))
            }
        })();
        self.locals = saved_locals;
        self.alias_substitution = saved_substitution;
        self.alias_value_bindings = saved_bindings;
        self.normal_default_bindings = saved_normal_bindings;
        self.signature_owner = saved_owner;
        self.context = saved_context;
        self.in_required_comptime = saved_mode;
        result
    }

    pub(super) fn bind_type_input(
        &mut self,
        value: n::Expr,
        statements: &mut Vec<n::Expr>,
        span: Span,
    ) -> Result<n::Expr, Error> {
        if matches!(value.kind, K::TypeValue(_)) {
            return Ok(value);
        }
        let binding = self.spread_binding(span)?;
        let ty = value.ty.clone();
        self.locals.insert(binding, ty.clone());
        statements.push(n::Expr {
            source: value.source,
            ty: if is_never(&value.ty) {
                p(P::Never)
            } else {
                p(P::Void)
            },
            kind: K::Let {
                binding,
                value: Box::new(value),
            },
        });
        Ok(n::Expr {
            source: source(span),
            ty,
            kind: K::Local(binding),
        })
    }

    /// Keep mandatory parameters available for inference while fixing defaults.
    pub(super) fn function_type_plan(
        &mut self,
        owner: OwnerId,
        known: &[Term],
        span: Span,
    ) -> Result<FunctionTypePlan<'static>, Error> {
        let parameters = self.type_parameters[&owner].clone();
        if known.len() > parameters.len() {
            return Err(error(span, "too many fixed generic call arguments"));
        }
        let clauses = self.type_clause_params(owner);
        let inherited = parameters.len() - clauses.len();
        let mut plan = (Vec::new(), known.to_vec(), Vec::new());
        if known.len() == parameters.len() {
            return Ok(plan);
        }
        let binders = self.input_binders(&parameters);
        for (index, binder) in binders.iter().enumerate().skip(known.len()) {
            self.plan_omitted_function_clause(
                owner,
                binder,
                index
                    .checked_sub(inherited)
                    .map(|slot| (slot, &clauses[slot])),
                &mut plan,
                span,
            )?;
        }
        Ok(plan)
    }

    pub(super) fn plan_omitted_function_clause(
        &mut self,
        owner: OwnerId,
        binder: &nir::DeclarationParameter,
        clause: Option<(usize, &hir::clause::ClauseParam<'_>)>,
        plan: &mut FunctionTypePlan<'_>,
        span: Span,
    ) -> Result<(), Error> {
        let (inferred, inputs, pending) = plan;
        if let Some((slot, clause)) = clause
            && matches!(
                clause.kind.unquoted(),
                hir::clause::ClauseParamKind::Optional(..)
            )
        {
            let dependencies =
                self.function_default_dependencies(owner, slot, inputs, inferred, span)?;
            if dependencies.is_empty() {
                inputs.push(self.type_clause_default(owner, slot, inputs, None, span)?);
                return Ok(());
            }
            pending.push(PendingClause {
                slot: inputs.len(),
                binder: binder.declaration,
                dependencies,
                explicit: None,
                observed_type: None,
            });
        }
        inferred.push(binder.declaration);
        inputs.push(Term::Rigid {
            declaration: binder.declaration,
            sort: binder.sort,
        });
        Ok(())
    }

    pub(super) fn default_domain_has_rigid(
        &mut self,
        domain: &Term,
        span: Span,
    ) -> Result<bool, Error> {
        nominal_fields::metered(&mut self.required_steps, |fuel| {
            nir::type_computations::has_rigid_parameters_bounded(domain, fuel)
        })
        .map_err(|failure| {
            error(
                span,
                format!("default input domain inspection failed: {failure}"),
            )
        })
    }

    fn function_default_dependencies(
        &mut self,
        owner: OwnerId,
        slot: usize,
        inputs: &[Term],
        inferred: &[DeclarationId],
        span: Span,
    ) -> Result<Vec<DeclarationId>, Error> {
        if inferred.is_empty() {
            return Ok(Vec::new());
        }
        let clauses = self.type_clause_params(owner);
        let hir::clause::ClauseParamKind::Optional(_, domain, value) =
            *clauses[slot].kind.unquoted()
        else {
            unreachable!()
        };
        if self.active_type_defaults.len() >= 64 || !self.active_type_defaults.insert((owner, slot))
        {
            return Err(error(span, "cyclic or excessively deep type default"));
        }
        let saved_owner = self.signature_owner.replace(owner);
        let saved_context = self.context.clone();
        let saved_mode = std::mem::replace(&mut self.in_required_comptime, true);
        let saved_substitution = self.alias_substitution.clone();
        self.context = self.binder_context(owner);
        if let Some(captures) = self.code_method_captures.get(&owner) {
            self.alias_substitution.extend(
                captures
                    .iter()
                    .map(|(id, value)| (*id, std::sync::Arc::new(value.clone()))),
            );
        }
        self.alias_substitution.extend(
            self.type_parameters[&owner]
                .iter()
                .copied()
                .zip(inputs.iter().cloned().map(std::sync::Arc::new)),
        );
        let result = (|| {
            let domain = self.type_expr(domain)?;
            if domain != p(P::Type) {
                // A default needs its domain as well as the values read by its
                // expression. In particular, index:T can become a Type input
                // only after T is supplied; substituting index alone loses that
                // domain evidence.
                let source_inputs = self.expression_declaration_dependencies(owner, value)?;
                let mut dependencies = BTreeSet::new();
                for id in source_inputs {
                    // To supply a read value the VM also needs its domain.
                    // Its rigid identity alone does not encode that domain.
                    if let Some(ty) = self.trait_input_domain(id) {
                        let ty = self.substituted_trait_domain(&ty, span)?;
                        dependencies.extend(self.term_declaration_inputs(&ty, span)?);
                    }
                    if let Some(actual) = self.alias_substitution.get(&id).cloned() {
                        dependencies.extend(self.term_declaration_inputs(&actual, span)?);
                    } else {
                        dependencies.insert(id);
                    }
                }
                let inferred_set = inferred.iter().copied().collect::<BTreeSet<_>>();
                dependencies.extend(self.term_declaration_inputs(&domain, span)?);
                dependencies.retain(|id| inferred_set.contains(id));
                if !dependencies.is_empty() {
                    return Ok(dependencies.into_iter().collect());
                }
            }
            if let Term::Lift(inner) = &domain {
                self.check_runtime_default(owner, value, inner)?;
                return Ok(Vec::new());
            }
            let checked = self.expr(value, Some(&domain))?;
            let structural = self
                .checked_normal_input_in(&checked, &BTreeMap::new(), span)?
                .is_some();
            if structural {
                return Ok(Vec::new());
            }
            let mut dependencies = self.checked_declaration_inputs(&checked, span)?;
            let inferred = inferred.iter().copied().collect::<BTreeSet<_>>();
            dependencies.retain(|id| inferred.contains(id));
            Ok(dependencies.into_iter().collect())
        })();
        self.signature_owner = saved_owner;
        self.context = saved_context;
        self.in_required_comptime = saved_mode;
        self.alias_substitution = saved_substitution;
        self.active_type_defaults.remove(&(owner, slot));
        result
    }

    pub(super) fn settle_function_defaults(
        &mut self,
        owner: OwnerId,
        parameters: &[DeclarationId],
        template: &[Term],
        pending: &[PendingClause<'_>],
        resolved: &mut BTreeMap<usize, Term>,
        candidate: &mut crate::calls::CallCandidate,
        span: Span,
    ) -> Result<bool, Error> {
        let all = self.type_parameters[&owner].clone();
        let inherited = all.len() - self.type_clause_params(owner).len();
        let pending_binder = |slot: usize| match template[slot] {
            Term::Rigid { declaration, .. } => declaration,
            _ => unreachable!("pending default has an inference binder"),
        };
        for (&slot, value) in resolved.iter() {
            let index = parameters
                .iter()
                .position(|id| *id == pending_binder(slot))
                .unwrap();
            candidate
                .constrain_type_argument(index, value, crate::ptc::Budget::default())
                .map_err(|e| call_inference_error(span, e))?;
        }
        if !resolved.is_empty() {
            self.refine_call_views(candidate, span)?;
        }
        for clause in pending {
            let slot = clause.slot;
            if resolved.contains_key(&slot) {
                continue;
            }
            let mut substitutions = Vec::new();
            let mut available = Vec::new();
            let mut ready = true;
            for dependency in &clause.dependencies {
                if pending
                    .iter()
                    .any(|other| other.binder == *dependency && !resolved.contains_key(&other.slot))
                {
                    ready = false;
                    break;
                }
                let index = parameters.iter().position(|id| id == dependency).unwrap();
                if let Some(value) = candidate
                    .type_argument(index)
                    .map_err(|e| call_inference_error(span, e))?
                {
                    substitutions.push(*dependency);
                    available.push(value);
                } else {
                    ready = false;
                    break;
                }
            }
            if !ready {
                continue;
            }
            let value = if let Some(source) = &clause.explicit {
                let span = source.span();
                let domain = declaration_inputs::copy_input_domain(
                    &self.lexical_input_domains[&clause.binder],
                    &mut self.required_steps,
                    span,
                )?;
                let domain =
                    self.instantiate_input_types(&domain, &substitutions, &available, span)?;
                let domain = self.callable_input_view(&domain, span)?;
                source.admit(self, &domain)?
            } else {
                let inputs = template[..slot]
                    .iter()
                    .map(|ty| self.instantiate_input_types(ty, &substitutions, &available, span))
                    .collect::<Result<Vec<_>, _>>()?;
                self.type_clause_default(owner, slot - inherited, &inputs, None, span)?
            };
            if let Some(expected) = &clause.observed_type {
                self.require_type_identity(&value, expected, span)?;
            }
            let index = parameters
                .iter()
                .position(|id| *id == clause.binder)
                .unwrap();
            candidate
                .constrain_type_argument(index, &value, crate::ptc::Budget::default())
                .map_err(|e| call_inference_error(span, e))?;
            resolved.insert(slot, value);
            // Settling a default can expose associated types in parameter and
            // result contexts. Refresh their evidence before checking delayed
            // arguments or finishing this candidate, including on retries.
            self.refine_call_views(candidate, span)?;
        }
        Ok(resolved.len() == pending.len())
    }

    pub(in crate::program) fn refine_call_views(
        &self,
        candidate: &mut crate::calls::CallCandidate,
        span: Span,
    ) -> Result<(), Error> {
        let mut budget = crate::ptc::Budget::default();
        budget.steps = budget.steps.max(1_000_000);
        candidate
            .refine_type_views_metered(
                |ty, budget| self.callable_input_view_metered(ty, budget),
                budget,
            )
            .map_err(|error| call_inference_error(span, error))
    }

    pub(super) fn type_clause_arguments(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'_>],
        subject: Option<&Term>,
        span: Span,
    ) -> Result<Vec<Term>, Error> {
        let prefix = self.lexical_function_arguments(owner, span)?;
        self.type_clause_arguments_with_prefix(owner, args, subject, span, prefix)
    }

    pub(super) fn type_clause_arguments_with_prefix(
        &mut self,
        owner: OwnerId,
        args: &[Arg<'_>],
        subject: Option<&Term>,
        span: Span,
        prefix: Vec<Term>,
    ) -> Result<Vec<Term>, Error> {
        let clauses = self.type_clause_params(owner);
        let domains = self.trait_domains(owner)?;
        let own_start = domains.len().saturating_sub(clauses.len());
        if domains[own_start..].iter().any(|ty| *ty != p(P::Type)) {
            return self.trait_clause_arguments_with_prefix(
                owner, args, subject, span, &domains, None, prefix,
            );
        }
        let count = clauses
            .iter()
            .filter(|clause| !matches!(clause.kind, hir::clause::ClauseParamKind::Optional(..)))
            .count();
        let values = self.expanded_type_inputs(args, count, span)?;
        self.type_clause_values(owner, values, subject, span, prefix)
    }

    pub(super) fn route_type_slots<T>(
        clauses: &[hir::clause::ClauseParam<'_>],
        values: Vec<(Option<hir::common::Ident>, T)>,
        span: Span,
    ) -> Result<Vec<Option<T>>, Error> {
        let inputs = values
            .iter()
            .map(|(name, _)| {
                name.map_or(input_routing::Input::Positional, |name| {
                    input_routing::Input::Named(name.name)
                })
            })
            .collect::<Vec<_>>();
        let mut routing =
            input_routing::Cursor::new(clause_inputs::entries(clauses), &inputs, None)
                .map_err(|failure| Self::type_input_routing_error(failure.kind, span))?;
        let mut supplied = (0..clauses.len()).map(|_| None).collect::<Vec<_>>();
        for ((_, value), input) in values.into_iter().zip(&inputs) {
            let slot = routing
                .select(input)
                .map_err(|kind| Self::type_input_routing_error(kind, span))?
                .parameter;
            // This consumer supplies complete Type slots, not a collection
            // builder. Repeated elements still require the collection consumer.
            if supplied[slot].replace(value).is_some() {
                return Err(error(span, "duplicate type argument"));
            }
        }
        Ok(supplied)
    }

    pub(super) fn type_clause_values(
        &mut self,
        owner: OwnerId,
        values: Vec<(Option<hir::common::Ident>, Term)>,
        subject: Option<&Term>,
        span: Span,
        prefix: Vec<Term>,
    ) -> Result<Vec<Term>, Error> {
        let clauses = self.type_clause_params(owner);
        let supplied = Self::route_type_slots(&clauses, values, span)?;
        let mut arguments = prefix;
        for (slot, supplied) in supplied.into_iter().enumerate() {
            arguments.push(match supplied {
                Some(value) => value,
                None => self.type_clause_default(owner, slot, &arguments, subject, span)?,
            });
        }
        Ok(arguments)
    }

    /// Validate a default under its declaration binders without invoking it.
    /// Concrete normalization is performed separately when the slot is omitted.
    pub(super) fn check_type_defaults(&mut self, owner: OwnerId) -> Result<(), Error> {
        let domains = self.trait_domains(owner)?;
        let clauses = self.type_clause_params(owner);
        if !clauses.iter().any(|clause| {
            matches!(
                clause.kind.unquoted(),
                hir::clause::ClauseParamKind::Optional(..)
            )
        }) {
            return Ok(());
        }
        let own_start = domains.len().saturating_sub(clauses.len());
        if domains[own_start..].iter().any(|ty| *ty != p(P::Type)) {
            return self.check_trait_defaults(owner, &domains);
        }
        if self
            .normal_parameters
            .get(&owner)
            .is_some_and(|inputs| inputs.iter().any(|(_, _, ty)| *ty != p(P::Type)))
        {
            return self.check_normal_defaults(owner);
        }
        self.in_formal_declaration(owner, |this| {
            this.in_required_comptime = true;
            this.context = this.binder_context(owner);
            let offset = this.type_parameters[&owner].len() - clauses.len();
            this.forbidden_default_inputs
                .extend(&this.type_parameters[&owner][offset..]);
            for (slot, clause) in clauses.iter().enumerate() {
                if let hir::clause::ClauseParamKind::Optional(_, _, value) = clause.kind.unquoted()
                {
                    let checked = this.expr(value, Some(&p(P::Type)))?;
                    let reads = this.checked_declaration_inputs(&checked, value.span)?;
                    if !reads.is_disjoint(&this.forbidden_default_inputs) {
                        return Err(error(
                            value.span,
                            "clause default references itself or a later parameter",
                        ));
                    }
                }
                this.forbidden_default_inputs
                    .remove(&this.type_parameters[&owner][offset + slot]);
            }
            Ok(())
        })
    }

    pub(super) fn type_clause_default(
        &mut self,
        owner: OwnerId,
        slot: usize,
        previous: &[Term],
        subject: Option<&Term>,
        span: Span,
    ) -> Result<Term, Error> {
        let clauses = self.type_clause_params(owner);
        let slot_index = self.type_parameters[&owner].len() - clauses.len() + slot;
        let hir::clause::ClauseParamKind::Optional(_, ty, value) = *clauses[slot].kind.unquoted()
        else {
            return Err(error(span, "type argument count mismatch"));
        };
        if self.active_type_defaults.len() >= 64
            || self.active_type_defaults.contains(&(owner, slot))
        {
            return Err(error(span, "cyclic or excessively deep type default"));
        }
        let caller_frames = self.call_input_frames();
        let caller_scope = self.retain_input_domains(span)?;
        self.active_type_defaults.insert((owner, slot));
        let caller_owner = self.default_input_owner.or(self.signature_owner);
        let saved_input_scope = self.default_input_scope.replace(caller_scope);
        let saved_input_owner = self.default_input_owner;
        self.default_input_owner = caller_owner;
        let saved_owner = self.signature_owner.replace(owner);
        let context = self.definition_context(owner);
        let saved_context = std::mem::replace(&mut self.context, context);
        let saved_substitution = self.alias_substitution.clone();
        if let Some(captures) = self.code_method_captures.get(&owner) {
            self.alias_substitution.extend(
                captures
                    .iter()
                    .map(|(id, value)| (*id, std::sync::Arc::new(value.clone()))),
            );
        }
        let result = (|| {
            let parameters: Vec<_> = subject
                .map(|_| declaration(self.package, &self.package_identities, owner))
                .into_iter()
                .chain(self.type_parameters[&owner][..slot_index].iter().copied())
                .collect();
            let arguments: Vec<_> = subject
                .cloned()
                .into_iter()
                .chain(previous.iter().cloned())
                .collect();
            // Defaults are invocations in this concrete telescope, not symbolic
            // computations followed by substitution of only the returned Type.
            self.alias_substitution.extend(
                parameters
                    .iter()
                    .copied()
                    .zip(arguments.iter().cloned().map(std::sync::Arc::new)),
            );
            let domain = self.type_expr(ty)?;
            let default = if matches!(domain, Term::Lift(_)) {
                let param = self.type_parameters[&owner][slot_index];
                self.default_runtime_argument(
                    owner,
                    param,
                    caller_owner,
                    &arguments,
                    value,
                    &domain,
                    span,
                )?
            } else {
                self.normal_value_argument(value, &domain)?
            };
            if self.type_parameters[&owner][slot_index..]
                .iter()
                .any(|id| default.mentions_rigid(*id))
            {
                return Err(error(
                    value.span,
                    "clause default references itself or a later parameter",
                ));
            }
            self.instantiate_input_types_in_scope(
                &default,
                &parameters,
                &arguments,
                &caller_frames,
                span,
            )
        })();
        self.alias_substitution = saved_substitution;
        self.context = saved_context;
        self.signature_owner = saved_owner;
        self.active_type_defaults.remove(&(owner, slot));
        self.default_input_scope = saved_input_scope;
        self.default_input_owner = saved_input_owner;
        result
    }
}
