//! Type-position computation preserves data until a consumer demands an identity.
use super::*;
use comptime_interpretor::Value;

/// A completed Type-valued computation at the elaboration boundary.
/// An identity consumer must explicitly request the identity.
#[derive(Clone, Debug)]
pub(super) enum CompletedType {
    Identity(Term),
    Description(n::DescriptionLiteral),
}

impl std::fmt::Display for CompletedType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Identity(ty) => write!(f, "(type-value {ty})"),
            Self::Description(leaf) => std::fmt::Display::fmt(leaf, f),
        }
    }
}

impl CompletedType {
    pub(super) fn from_value(value: Value, span: Span) -> Result<Self, Error> {
        match value {
            Value::Type(ty) => Ok(Self::Identity(ty)),
            Value::Description(leaf) => Ok(Self::Description(leaf)),
            _ => Err(error(span, "expected a completed Type value")),
        }
    }

    pub(super) fn identity(self, span: Span) -> Result<Term, Error> {
        match self {
            Self::Identity(ty) => Ok(ty),
            Self::Description(_) => Err(error(
                span,
                "this use requires a type identity; the completed Type value is a gradual description",
            )),
        }
    }

    pub(super) fn into_expression(self, span: Span) -> n::Expr {
        n::Expr {
            source: source(span),
            ty: p(P::Type),
            kind: match self {
                Self::Identity(ty) => K::TypeValue(ty),
                Self::Description(leaf) => K::Literal(n::Literal::Description(leaf)),
            },
        }
    }
}

impl Checker<'_, '_> {
    pub(super) fn fresh_type_binder(
        &mut self,
        owner: OwnerId,
        span: Span,
    ) -> Result<nir::DeclarationParameter, Error> {
        self.required_steps = self
            .required_steps
            .checked_sub(1)
            .ok_or_else(|| error(span, "Type binder budget exhausted"))?;
        let index = self
            .definition_identities
            .reserve()
            .ok_or_else(|| error(span, "Type binder identity space exhausted"))?;
        Ok(nir::DeclarationParameter {
            declaration: DeclarationId {
                package: declaration(self.package, &self.package_identities, owner).package,
                local: index,
            },
            sort: Sort::Type,
        })
    }

    pub(super) fn fresh_value_binder(
        &mut self,
        owner: OwnerId,
        span: Span,
    ) -> Result<nir::DeclarationParameter, Error> {
        self.required_steps = self
            .required_steps
            .checked_sub(1)
            .ok_or_else(|| error(span, "ComptimeValue binder budget exhausted"))?;
        let index = self
            .definition_identities
            .reserve()
            .ok_or_else(|| error(span, "ComptimeValue binder identity space exhausted"))?;
        Ok(nir::DeclarationParameter {
            declaration: DeclarationId {
                package: declaration(self.package, &self.package_identities, owner).package,
                local: index,
            },
            sort: Sort::ComptimeValue,
        })
    }

    pub(super) fn type_expr(&mut self, expr: &Expr<'_>) -> Result<Term, Error> {
        self.completed_type(expr)?.identity(expr.span)
    }

    pub(super) fn complete_checked_type(
        &mut self,
        expr: &Expr<'_>,
        checked: n::Expr,
    ) -> Result<CompletedType, Error> {
        match checked.kind {
            K::TypeValue(ty) => Ok(CompletedType::Identity(ty)),
            K::Literal(n::Literal::Description(leaf)) => Ok(CompletedType::Description(leaf)),
            _ => CompletedType::from_value(
                self.required_normal_input(expr, checked, Vec::new())?.0,
                expr.span,
            ),
        }
    }

    /// A literal type binding has no input acquisition or execution effects.
    pub(super) fn atomic_type_data(
        &mut self,
        expr: &Expr<'_>,
    ) -> Result<Option<CompletedType>, Error> {
        match &expr.kind {
            H::Builtin(name) if name.as_str() == "Any" => {
                Ok(Some(CompletedType::Description(n::DescriptionLiteral::Any)))
            }
            H::Builtin(_) | H::TyType | H::TyNoReturn => self
                .form_type_identity(expr)
                .map(CompletedType::Identity)
                .map(Some),
            _ => Ok(None),
        }
    }

    pub(super) fn complete_type_data(
        &mut self,
        expr: &Expr<'_>,
        describe_input: bool,
    ) -> Result<CompletedType, Error> {
        if let H::Cast(..) = &expr.kind {
            let (base_ty, _) = self.resolve_type_annotation_with_views(expr)?;
            return Ok(CompletedType::Identity(base_ty));
        }
        if let H::DeliveredType(ty) = &expr.kind {
            return self
                .delivered_type(expr.hir_id, ty, expr.span)
                .map(CompletedType::Identity);
        }
        if let H::ResolvedLocal(_, id) = expr.kind
            && !self.callable_type_inputs.contains_key(&local(id))
            && !self.generator_data.contains_key(&local(id))
        {
            if let Some(ty) = self.observed_local_type(local(id), expr.span)? {
                return Ok(CompletedType::Identity(ty));
            }
            if let Some(ty) = self.named_type_identity(local(id), source(expr.span), expr.span)? {
                return Ok(CompletedType::Identity(ty));
            }
        }
        if let H::Projection(value, field) = &expr.kind {
            if let H::Projection(base, namespace) = &value.kind
                && namespace.name.as_str() == "vars"
                && self.metatype_namespace_receiver(base)?
            {
                let term = match field.name.as_str() {
                    "Closure" => Term::ClosureContextType,
                    "EffectRow" => Term::EffectRowType,
                    "ErrorRow" => Term::ErrorRowType,
                    "ReachSet" | "Reachability" => Term::ReachabilityType,
                    "Any" => Term::AnyType,
                    _ => {
                        return Err(error(
                            field.span,
                            format!(
                                "unknown Type.vars domain `{}`; expected one of Closure, EffectRow, ErrorRow, ReachSet, Any",
                                field.name
                            ),
                        ));
                    }
                };
                return Ok(CompletedType::Identity(term));
            }
        }
        // This is a type position: computed member receivers are required
        // inputs, not runtime values to deliver through Splice. Ordinary
        // expression projections retain the caller's phase in their probe.
        let saved_code = std::mem::replace(&mut self.in_code_body, false);
        let saved_mode = std::mem::replace(&mut self.in_required_comptime, true);
        let projected = self.projected_member_data(expr);
        self.in_required_comptime = saved_mode;
        self.in_code_body = saved_code;
        if let Some(data) = projected? {
            return Ok(data);
        }
        if let Some(ty) = self.observed_projection_type(expr)? {
            return Ok(CompletedType::Identity(ty));
        }
        if self.projected_constant_owner(expr)?.is_some() {
            return CompletedType::from_value(
                self.required_expression(expr, Some(&p(P::Type)))?,
                expr.span,
            );
        }
        if let H::RefinementSubject = &expr.kind {
            return self
                .refinement_subjects
                .last()
                .cloned()
                .map(CompletedType::Identity)
                .ok_or_else(|| error(expr.span, "Itself has no active refinement subject"));
        }
        if let H::RefinedType { requirement, base } = &expr.kind {
            return self.complete_refined_type(expr, base, requirement);
        }
        if let H::Defer(value) = &expr.kind {
            // Signature annotations prepare open computations separately. Other
            // type positions still demand a completed computation here; never
            // manufacture an opaque normal-form head for unavailable inputs.
            return self.completed_type(value);
        }
        if let H::NFApplication(head, args) = &expr.kind
            && let H::Projection(value, field) = &head.kind
        {
            let saved_mode = (!describe_input && !self.collecting_named_types())
                .then(|| std::mem::replace(&mut self.in_required_comptime, true));
            let projected = self.associated_projection_with_args(
                value,
                field.name.as_str(),
                Some(args),
                head.span,
                head.hir_id,
            );
            if let Some(saved_mode) = saved_mode {
                self.in_required_comptime = saved_mode;
            }
            if let Some((value, true)) = projected? {
                return self.associated_type_data(value, expr);
            }
        }
        if let H::Projection(value, field) = &expr.kind {
            let saved_mode = (!describe_input && !self.collecting_named_types())
                .then(|| std::mem::replace(&mut self.in_required_comptime, true));
            let projected =
                self.associated_projection(value, field.name.as_str(), expr.span, expr.hir_id);
            if let Some(saved_mode) = saved_mode {
                self.in_required_comptime = saved_mode;
            }
            if let Some(value) = projected? {
                return self.associated_type_data(value, expr);
            }
        }
        match &expr.kind {
            H::ResolvedLocal(_, id)
                if !self.callable_type_inputs.contains_key(&local(*id))
                    && self.generator_data.contains_key(&local(*id)) =>
            {
                match self.generator_data.get(&local(*id)) {
                    Some(Some(value)) if matches!(value.kind, K::TypeValue(_)) => {
                        constants::charge_copy(value, &mut self.required_steps, expr.span)?;
                        let K::TypeValue(ty) = &value.kind else {
                            unreachable!()
                        };
                        Ok(CompletedType::Identity(ty.clone()))
                    }
                    Some(Some(n::Expr {
                        kind: K::Literal(n::Literal::Description(leaf)),
                        ..
                    })) => Ok(CompletedType::Description(leaf.clone())),
                    _ => Err(error(
                        expr.span,
                        "local constant used as a type must contain a completed Type value",
                    )),
                }
            }
            H::Application(callee, args) => {
                let saved_mode = (!describe_input && !self.collecting_named_types())
                    .then(|| std::mem::replace(&mut self.in_required_comptime, true));
                let associated = self.associated_type_call_data(expr, callee, args);
                if let Some(saved_mode) = saved_mode {
                    self.in_required_comptime = saved_mode;
                }
                if let Some(result) = associated? {
                    return Ok(result);
                }
                if !self.generator_data.is_empty() && self.data_consumer_call(expr)?.is_none() {
                    return self.generator_type_data(expr);
                }
                if !describe_input
                    && !self.collecting_named_types()
                    && let H::ResolvedDef { def_id, .. } = callee.kind
                    && let Some(callee_owner) = self.package.definition_owner(def_id)
                    && self
                        .pure_field_type_builtin_wrapper(declaration(
                            self.package,
                            &self.package_identities,
                            callee_owner,
                        ))
                        .is_some()
                {
                    let checked =
                        self.with_staged_input(true, |this| this.expr(expr, Some(&p(P::Type))))?;
                    if let Some(identity) =
                        self.preserved_input_identity(&checked, |_, _| Ok(None), expr.span)?
                    {
                        let open = nominal_fields::metered(&mut self.required_steps, |fuel| {
                            Ok(identity.check_scope(&[]).is_err()
                                || nir::type_computations::has_rigid_parameters_bounded(
                                    &identity, fuel,
                                )?)
                        })
                        .map_err(|failure| error(expr.span, failure.to_string()))?;
                        if open {
                            return Ok(CompletedType::Identity(identity));
                        }
                    }
                }
                if describe_input {
                    let checked = self.with_staged_input(true, |this| {
                        let checked = this.expr(expr, Some(&p(P::Type)))?;
                        this.check_open_fragment(&checked, expr.span, false)?;
                        Ok(checked)
                    })?;
                    if let Some(identity) =
                        self.preserved_input_identity(&checked, |_, _| Ok(None), expr.span)?
                    {
                        return Ok(CompletedType::Identity(identity));
                    }
                    if let Some(identity) =
                        self.deferred_definition_input(expr.hir_id.owner, &checked, expr.span)?
                    {
                        return Ok(CompletedType::Identity(identity));
                    }
                    return self.complete_checked_type(expr, checked);
                }
                if self.collecting_named_types() && self.data_consumer_call(expr)?.is_none() {
                    return self.computed_annotation_type(expr);
                }
                let value = self.required_value(expr, P::Type)?;
                CompletedType::from_value(value, expr.span)
            }
            H::ExtendedApplication(..)
            | H::Projection(..)
            | H::Index(..)
            | H::If(..)
            | H::When(_)
            | H::Match(..)
            | H::Block(_) => {
                // After member/associated-type and observed-field selection,
                // remaining projections are ordinary computations. Evaluate
                // the complete receiver and projection at the required stage;
                // a Type field's declared domain alone is not its identity.
                if !self.generator_data.is_empty() && self.data_consumer_call(expr)?.is_none() {
                    return self.generator_type_data(expr);
                }
                if describe_input {
                    let checked = self.with_staged_input(true, |this| {
                        let checked = this.expr(expr, Some(&p(P::Type)))?;
                        this.check_open_fragment(&checked, expr.span, false)?;
                        Ok(checked)
                    })?;
                    if let Some(identity) =
                        self.preserved_input_identity(&checked, |_, _| Ok(None), expr.span)?
                    {
                        return Ok(CompletedType::Identity(identity));
                    }
                    if let Some(identity) =
                        self.deferred_definition_input(expr.hir_id.owner, &checked, expr.span)?
                    {
                        return Ok(CompletedType::Identity(identity));
                    }
                    return self.complete_checked_type(expr, checked);
                }
                if self.collecting_named_types() && self.data_consumer_call(expr)?.is_none() {
                    return self.computed_annotation_type(expr);
                }
                let value = self.required_value(expr, P::Type)?;
                CompletedType::from_value(value, expr.span)
            }
            H::NFApplication(head, args) => self.applied_type_data(expr, head, args),
            H::ResolvedDef { def_id, .. } => {
                let owner = self.package.definition_owner(*def_id).ok_or_else(|| {
                    error(expr.span, "resolved type declaration has no HIR owner")
                })?;
                self.declared_type_data(expr, owner)
            }
            _ => match self.atomic_type_data(expr)? {
                Some(data) => Ok(data),
                None => self.form_type_identity(expr).map(CompletedType::Identity),
            },
        }
    }

    fn declared_type_data(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
    ) -> Result<CompletedType, Error> {
        if let Some(ty) = self.local_def_template_type(owner).cloned() {
            return Ok(CompletedType::Identity(ty));
        }
        match self.package.item(owner).map(|item| &item.kind) {
            Some(ItemKind::Associated(_)) => {
                let value = self.lexical_associated_value(owner, expr.span)?;
                self.associated_type_data(value, expr)
            }
            Some(ItemKind::Const(..)) => {
                let value = self.constant_value(owner, expr.span)?;
                self.complete_checked_type(expr, value)
            }
            Some(ItemKind::TypeAlias(target, ..)) => self.bare_alias(owner, target, expr.span),
            Some(ItemKind::Struct(_) | ItemKind::Enum(_) | ItemKind::Newtype(..)) => {
                if !self.aliases.insert(owner) {
                    return Err(error(expr.span, "cyclic type alias"));
                }
                let result = self.bare_nominal_identity(owner, expr.span);
                self.aliases.remove(&owner);
                result.map(CompletedType::Identity)
            }
            _ => Err(error(
                expr.span,
                match self.package.item(owner) {
                    Some(item) => format!(
                        "declaration `{}` does not produce a supported type",
                        item.ident.name
                    ),
                    None => "declaration does not produce a supported type".to_string(),
                },
            )),
        }
    }

    fn associated_type_data(
        &mut self,
        value: n::Expr,
        expr: &Expr<'_>,
    ) -> Result<CompletedType, Error> {
        if value.ty != p(P::Type) {
            return Err(error(
                expr.span,
                "associated value used as a type does not contain a completed Type",
            ));
        }
        let K::AssociatedValue {
            interface,
            subject,
            member,
        } = &value.kind
        else {
            return self.complete_checked_type(expr, value);
        };
        let open = nominal_fields::metered(&mut self.required_steps, |fuel| {
            for input in std::iter::once(subject).chain(&interface.arguments) {
                if nir::type_computations::has_rigid_parameters_bounded(input, fuel)? {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .map_err(|failure| error(expr.span, failure.to_string()))?;
        if open {
            let K::AssociatedValue {
                interface,
                subject,
                member,
            } = value.kind
            else {
                unreachable!()
            };
            return Ok(CompletedType::Identity(Term::AssociatedType {
                origin: Box::new(nir::AssociatedTypeOrigin {
                    interface: interface.declaration,
                    member,
                }),
                arguments: interface.arguments,
                subject: Box::new(subject),
            }));
        }
        if !self.interfaces_ready {
            return self.complete_checked_type(expr, value);
        }
        let mut budget = crate::ptc::Budget::default();
        for input in std::iter::once(subject).chain(&interface.arguments) {
            crate::associated::charge_projection_copy(input, &mut budget.steps)
                .map_err(|failure| error(expr.span, failure))?;
        }
        let key = Term::AssociatedType {
            origin: Box::new(nir::AssociatedTypeOrigin {
                interface: interface.declaration,
                member: *member,
            }),
            subject: Box::new(subject.clone()),
            arguments: interface.arguments.clone(),
        };
        let assumptions = self.capability_assumptions();
        let selected = crate::capabilities::World {
            index: &self.implementation_index,
            implementations: &self.checked_implementations,
            traits: &self.checked_traits,
            context: &self.context,
            assumptions: &assumptions,
        }
        .prepare_associated_type_metered(&key, &mut budget)
        .map_err(|failure| error(expr.span, failure))?;
        let data = self.complete_checked_type(expr, value)?;
        match (selected, data) {
            (crate::associated::TypeProjection::Initializer(work), CompletedType::Identity(ty)) => {
                let (result, fact) = work
                    .observed(ty, source(expr.span), &mut budget.steps)
                    .map_err(|failure| error(expr.span, failure))?;
                self.observed_associated_types
                    .publish(vec![(key, fact)], &mut budget.steps)
                    .map_err(|failure| error(expr.span, failure.to_string()))?;
                Ok(CompletedType::Identity(result.value))
            }
            (_, data) => Ok(data),
        }
    }

    fn bare_nominal_identity(&mut self, owner: OwnerId, span: Span) -> Result<Term, Error> {
        let mut arguments =
            self.type_clause_arguments(owner, &[], None, span)
                .map_err(|mut failure| {
                    if failure.message.contains("argument count mismatch") {
                        failure.message = "generic type requires explicit type arguments".into();
                    }
                    failure
                })?;
        self.check_type_application(owner, &arguments, span)?;
        arguments.extend(self.nominal_capture_arguments(owner, span)?);
        Ok(Term::Nominal {
            declaration: declaration(self.package, &self.package_identities, owner),
            arguments,
        })
    }

    fn applied_type_data<'h>(
        &mut self,
        expr: &Expr<'h>,
        head: &Expr<'h>,
        args: &[Arg<'h>],
    ) -> Result<CompletedType, Error> {
        if let H::Builtin(name) = &head.kind {
            if name.as_str() == "BitVec" {
                let [Arg::Positional(width)] = args else {
                    return Err(error(
                        expr.span,
                        "builtin BitVec requires exactly one positional comptime width",
                    ));
                };
                if matches!(
                    &width.kind,
                    H::Lit(hir::Lit {
                        kind: hir::LitKind::Float(_),
                        ..
                    })
                ) {
                    return Err(error(
                        width.span,
                        "BitVec width requires a nonnegative comptime integer",
                    ));
                }
                let exact = if let H::Lit(hir::Lit {
                    kind: hir::LitKind::Integer(spelling),
                    ..
                }) = &width.kind
                {
                    comptime_runtime::Integer::parse_literal(
                        spelling,
                        &mut comptime_runtime::Budget::default(),
                    )
                    .map_err(|e| error(width.span, e.to_string()))?
                } else {
                    let comptime_interpretor::Value::Integer(value) =
                        self.required_value(width, P::Integer)?
                    else {
                        return Err(error(
                            width.span,
                            "BitVec width is still an abstract comptime value; symbolic widths are not supported at this type formation boundary",
                        ));
                    };
                    value
                };
                if exact.is_negative() {
                    return Err(error(
                        width.span,
                        "BitVec width must be a nonnegative comptime integer",
                    ));
                }
                let width = exact
                    .to_u128()
                    .ok()
                    .and_then(|width| usize::try_from(width).ok())
                    .ok_or_else(|| {
                        error(
                            width.span,
                            "BitVec width exceeds the implementation size limit",
                        )
                    })?;
                return Ok(CompletedType::Identity(p(P::BitVec(width))));
            }
        }
        if let Some(result) = self.associated_type_call_data(expr, head, args)? {
            return Ok(result);
        }
        let H::ResolvedDef { def_id, .. } = head.kind else {
            if self.collecting_named_types() {
                return self.computed_annotation_type(expr);
            }
            return CompletedType::from_value(self.required_value(expr, P::Type)?, expr.span);
        };
        let owner = self
            .package
            .definition_owner(def_id)
            .ok_or_else(|| error(expr.span, "type definition has no HIR owner"))?;
        if let Some(application) = self.static_normal_application(owner, head.span)? {
            return self.normal_type_annotation(expr, application, args);
        }
        if let Some(ItemKind::TypeAlias(target, ..)) =
            self.package.item(owner).map(|item| &item.kind)
        {
            return self.completed_alias_application(owner, target, args, expr);
        }
        if !matches!(
            self.package.item(owner).map(|item| &item.kind),
            Some(ItemKind::Struct(_) | ItemKind::Enum(_) | ItemKind::Newtype(..))
        ) {
            return Err(error(
                expr.span,
                "this type application requires comptime elaboration not yet implemented",
            ));
        }
        if self.type_parameters[&owner].is_empty() {
            return Err(error(
                expr.span,
                "generic type type argument count mismatch",
            ));
        }
        let mut arguments = self.type_clause_arguments(owner, args, None, expr.span)?;
        self.check_type_application(owner, &arguments, expr.span)?;
        arguments.extend(self.nominal_capture_arguments(owner, expr.span)?);
        Ok(CompletedType::Identity(Term::Nominal {
            declaration: declaration(self.package, &self.package_identities, owner),
            arguments,
        }))
    }

    fn associated_type_call_data<'h>(
        &mut self,
        expr: &Expr<'h>,
        callee: &Expr<'h>,
        args: &[Arg<'h>],
    ) -> Result<Option<CompletedType>, Error> {
        let (interface, subject, member, callable_ty) = match &callee.kind {
            H::ResolvedDef { def_id, .. } => {
                let Some(owner) = self.package.definition_owner(*def_id) else {
                    return Ok(None);
                };
                match self.package.item(owner).map(|item| &item.kind) {
                    Some(ItemKind::Associated(_)) => {
                        let assoc_expr = self.lexical_associated_value(owner, callee.span)?;
                        let K::AssociatedValue {
                            interface,
                            subject,
                            member,
                        } = assoc_expr.kind
                        else {
                            return Ok(None);
                        };
                        (interface, subject, member, assoc_expr.ty)
                    }
                    Some(ItemKind::Fn(sig, _) | ItemKind::FnDeclaration(sig))
                        if sig.modifiers.is_comptime =>
                    {
                        let Some(found) =
                            self.lexical_trait_type_factory(owner, callee.span)?
                        else {
                            return Ok(None);
                        };
                        found
                    }
                    _ => return Ok(None),
                }
            }
            H::Projection(view, field) => {
                if let Some(assoc) = self.associated_projection(
                    view,
                    field.name.as_str(),
                    callee.span,
                    callee.hir_id,
                )? {
                    let K::AssociatedValue {
                        interface,
                        subject,
                        member,
                    } = assoc.kind
                    else {
                        return Ok(None);
                    };
                    (interface, subject, member, assoc.ty)
                } else {
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        };
        if !crate::associated::is_type_call_contract(&callable_ty, args.len())
            || matches!(expr.kind, H::NFApplication(..)) != callable_ty.is_normal_form_callable()
        {
            return Ok(None);
        }
        let Term::Function { parameters, .. } = callable_ty.callable_signature().clone() else {
            unreachable!()
        };
        let mut call_arguments = Vec::with_capacity(args.len());
        for (arg, param) in args.iter().zip(&parameters) {
            let Arg::Positional(value) = arg else {
                return Err(error(
                    expr.span,
                    "associated Type call arguments must be positional",
                ));
            };
            if let H::ResolvedFnParam(_, id) = value.kind
                && self.signature_owner == Some(id.owner)
                && (self.active_signatures.contains(&id.owner) || self.checking_contract)
                && let Some(item) = self.package.item(id.owner)
                && let (ItemKind::Fn(sig, _) | ItemKind::FnDeclaration(sig), Some(domains)) =
                    (&item.kind, self.signature_domains.get(&id.owner))
                && sig.modifiers.is_comptime
                && let Some((slot, (_, (bound_sort, Some(domain))))) = sig
                    .params
                    .iter()
                    .zip(domains)
                    .enumerate()
                    .find(|(_, (p, _))| p.hir_id == id)
            {
                let bound_sort = *bound_sort;
                let domain = domain.clone();
                self.require(&domain, &param.ty, value.span)?;
                call_arguments.push(nir::Term::Bound {
                    depth: 0,
                    index: slot,
                    sort: bound_sort,
                });
                continue;
            }
            call_arguments.push(self.normal_value_argument(value, &param.ty)?);
        }
        let term = Term::AssociatedTypeCall(Box::new(nir::AssociatedTypeCall {
            origin: nir::AssociatedTypeOrigin {
                interface: interface.declaration,
                member,
            },
            arguments: interface.arguments.clone(),
            subject: subject.clone(),
            call_arguments: call_arguments.clone(),
        }));
        let open = !self.interfaces_ready
            || nominal_fields::metered(&mut self.required_steps, |fuel| {
                for input in std::iter::once(&subject)
                    .chain(&interface.arguments)
                    .chain(&call_arguments)
                {
                    if input.check_scope(&[]).is_err()
                        || nir::type_computations::has_rigid_parameters_bounded(input, fuel)?
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .map_err(|failure| error(expr.span, failure.to_string()))?;
        if open {
            if let Term::AssociatedTypeCall(ref call) = term
                && let Some(resolved) = self.try_constant_associated_call_term(call, expr.span)?
            {
                return Ok(Some(CompletedType::Identity(resolved)));
            }
            return Ok(Some(CompletedType::Identity(term)));
        }
        self.observe_call_type(&term, expr)
            .map(CompletedType::Identity)
            .map(Some)
    }

    /// Recognize a `pure comptime fn` method on the enclosing (or inherited
    /// super-) trait returning `Type`, such as `CaptureLayout(pattern)` inside
    /// `PatternCompile.compile_pattern`'s return type, so it forms an open
    /// `Term::AssociatedTypeCall` instead of waiting for the implementation world.
    fn lexical_trait_type_factory(
        &mut self,
        method_owner: OwnerId,
        span: Span,
    ) -> Result<Option<(n::InterfaceInstance, Term, DeclarationId, Term)>, Error> {
        let Some(subject) = self.self_types.get(&method_owner).cloned() else {
            return Ok(None);
        };
        let Some(parent) = self
            .trait_memberships
            .get(&method_owner)
            .and_then(|parents| {
                parents.iter().copied().find(|&candidate| {
                    candidate != method_owner
                        && matches!(
                            self.package.item(candidate).map(|i| &i.kind),
                            Some(ItemKind::Trait(def)) if def.items.contains(&method_owner)
                        )
                })
            })
        else {
            return Ok(None);
        };
        let parent_decl = declaration(self.package, &self.package_identities, parent);
        let mut arguments: Vec<_> = self.type_parameters[&parent]
            .iter()
            .map(|parameter| Term::Rigid {
                declaration: *parameter,
                sort: self
                    .trait_input_domain(*parameter)
                    .as_ref()
                    .map_or(Sort::Type, Sort::of_comptime_domain),
            })
            .collect();
        let mut interface = n::InterfaceInstance {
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
        let target_subject = if current == subject {
            current
        } else if let Term::Rigid {
            declaration: current_trait_decl,
            sort: Sort::Type,
        } = &current
            && let Some(inherited) =
                self.inherited_trait_parent_instance(*current_trait_decl, parent_decl, span)?
        {
            arguments = inherited.arguments.clone();
            interface = inherited;
            current
        } else if self
            .symbolic_interface_evidence(&current, &interface)
            .map_err(|failure| error(span, failure.to_string()))?
        {
            current
        } else {
            return Ok(None);
        };
        let saved_owner = self.signature_owner;
        let saved_context = self.context.clone();
        self.ensure_signature(method_owner, span)?;
        self.signature_owner = saved_owner;
        self.context = saved_context;
        let Some(mut sig) = self
            .declared_signature(method_owner)
            .map(|s| s.into_owned())
        else {
            return Ok(None);
        };
        if let Some(ItemKind::Fn(fn_sig, _) | ItemKind::FnDeclaration(fn_sig)) =
            self.package.item(method_owner).map(|item| &item.kind)
            && fn_sig.modifiers.is_comptime
            && !sig.is_comptime_callable()
        {
            sig = Term::ComptimeFunction(Box::new(sig));
        }
        if target_subject != subject && !self.type_parameters[&parent].is_empty() {
            let parent_params = self.type_parameters[&parent].clone();
            if parent_params.len() == arguments.len() {
                sig = self.instantiate_input_types(&sig, &parent_params, &arguments, span)?;
            }
        }
        let member_decl = declaration(self.package, &self.package_identities, method_owner);
        Ok(Some((interface, target_subject, member_decl, sig)))
    }
}
