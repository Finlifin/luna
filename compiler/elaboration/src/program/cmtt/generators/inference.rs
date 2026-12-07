//! Bounded type evidence for staged calls. This pass reads existing types and
//! static syntax; it never prepares argument values or invokes producers.
//! Actual calls still validate constraints, phases, contracts and evaluation.
use super::*;

mod result_evidence;

impl Checker<'_, '_> {
    // Keep incomplete aggregate evidence private to the call candidate. A
    // numeric literal with no completed target contributes no default type.
    pub(in crate::program::cmtt) fn generator_partial_input_hint(
        &mut self,
        value: &Expr<'_>,
        expected: Option<&Term>,
        parameters: &[DeclarationId],
        packets: &spreads::SpreadPlan<'_>,
        depth: usize,
    ) -> Result<crate::calls::InputContext, Error> {
        use crate::calls::InputContext as C;
        self.required_steps = self
            .required_steps
            .checked_sub(1)
            .ok_or_else(|| error(value.span, "generator aggregate evidence budget exhausted"))?;
        if depth >= 64 {
            return Ok(C::Unknown);
        }
        if let H::ResolvedLocal(_, id) = value.kind {
            if let Some(ty) = packets.field_type(local(id)) {
                return self.copy_alias_type(ty, value.span).map(C::Known);
            }
        }
        if let Some(ty) = self.generator_expression_type_hint(value, depth)? {
            return Ok(C::Known(ty));
        }
        let expected = expected
            .map(|ty| self.structural_type(ty, value.span))
            .transpose()?;
        match &value.kind {
            H::Tuple(fields) => {
                let targets = match &expected {Some(Term::Tuple(fields))=>Some(fields), _=>None};
                let mut contexts=Vec::with_capacity(fields.len());
                for (index,field) in fields.iter().enumerate() {
                    contexts.push(self.generator_partial_input_hint(field,targets.and_then(|fields|fields.get(index)),parameters,packets,depth+1)?);
                }
                Ok(match self.protocols.tuple {Some(head)=>C::NormalTuple{head,fields:contexts,list_domain:self.bound_tuple_list_domain()},None=>C::Tuple(contexts)})
            }
            H::CollectedProperties(fields) => {
                let targets = match &expected {Some(Term::Record(fields))=>Some(fields), _=>None};
                let mut contexts=Vec::with_capacity(fields.len());
                for field in *fields {
                    let target=targets.and_then(|fields|fields.iter().find(|(name,_)|name==field.ident.name.as_str()).map(|(_,ty)|ty));
                    contexts.push((field.ident.name.to_string(),self.generator_partial_input_hint(field.expr,target,parameters,packets,depth+1)?));
                }
                Ok(C::Record(contexts))
            }
            H::Lit(_) if expected.as_ref().is_none_or(|ty| matches!(ty,Term::Rigid{declaration,sort:Sort::Type} if parameters.contains(declaration))) => {
                Ok(self.generator_intrinsic_input_hint(value,depth)?.map_or(C::Unknown,C::Known))
            }
            _=>Ok(C::Unknown),
        }
    }

    // Use only established caller-local layouts or closed declaration results.
    // A packet is still evaluated and checked at its source position later.
    pub(in crate::program) fn generator_expression_type_hint(
        &mut self,
        value: &Expr<'_>,
        depth: usize,
    ) -> Result<Option<Term>, Error> {
        self.required_steps = self.required_steps.checked_sub(1).ok_or_else(|| {
            error(
                value.span,
                "generator packet type evidence budget exhausted",
            )
        })?;
        if depth >= 64 {
            return Ok(None);
        }
        if let Some(owner) = self.data_consumer_call(value)? {
            self.ensure_data_consumer(owner, value.span)?;
            let definition = &self.data_consumers[&owner];
            let output = &definition.output;
            // Reading a closed result is safe evidence. Do not instantiate
            // clause defaults or execute contextual arguments during probing.
            if output.check_scope(&[]).is_err()
                || input_observation::uses_any(
                    output,
                    definition.types.iter().map(|(id, _)| *id),
                    &mut self.required_steps,
                    value.span,
                )?
            {
                return Ok(None);
            }
            let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
            let charged = nir::type_computations::charge_term(output, &mut fuel);
            self.required_steps = fuel as u64;
            charged.map_err(|failure| error(value.span, failure.to_string()))?;
            return Ok(Some(output.clone()));
        }
        if let Some(ty) = self.qualified_variant_type_hint(value, depth)? {
            return Ok(Some(ty));
        }
        let ty = match &value.kind {
            H::Block(block) | H::ComptimeBlock(block) => {
                return self.generator_block_type_hint(block, depth + 1);
            }
            H::InlineControl(inner) => {
                return self.generator_expression_type_hint(inner, depth + 1);
            }
            H::If(_, yes, Some(no)) => {
                let Some(yes) = yes.expr else { return Ok(None) };
                return self.generator_branch_type_hint([yes, *no], depth + 1);
            }
            H::Match(subject, arms) => {
                return self.generator_match_type_hint(subject, arms, depth + 1);
            }
            H::When(arms) => {
                if !arms.iter().any(|arm| arm.cond.is_none()) {
                    return Ok(None);
                }
                return self.generator_branch_type_hint(arms.iter().map(|arm| arm.body), depth + 1);
            }
            H::Ref(inner) => {
                let Some(pointee) = self.generator_expression_type_hint(inner, depth + 1)? else {
                    return Ok(None);
                };
                return Ok(Some(if is_never(&pointee) {
                    pointee
                } else {
                    Term::Pointer(Box::new(pointee))
                }));
            }
            H::Deref(inner) => {
                let Some(pointer) = self.generator_expression_type_hint(inner, depth + 1)? else {
                    return Ok(None);
                };
                let Ok(shape) = self.structural_type(&pointer, value.span) else {
                    return Ok(None);
                };
                return Ok(match shape {
                    Term::Pointer(pointee) => Some(*pointee),
                    _ => None,
                });
            }
            H::Projection(base, field) => {
                return self.generator_field_type_hint(
                    base,
                    field.name.as_str(),
                    value.span,
                    depth + 1,
                );
            }
            H::ResolvedDef { .. } => {
                return self.generator_explicit_signature_hint(value, &[], depth + 1, false);
            }
            H::NFApplication(head, arguments) => {
                return self.generator_explicit_signature_hint(head, arguments, depth + 1, false);
            }
            H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id) => self.locals.get(&local(*id)),
            H::SelfValue => {
                let Some(item) = self.package.item(value.hir_id.owner) else {
                    return Ok(None);
                };
                let (ItemKind::Fn(signature, _) | ItemKind::FnDeclaration(signature)) = &item.kind
                else {
                    return Ok(None);
                };
                let Some(parameter) = signature
                    .params
                    .first()
                    .filter(|parameter| matches!(parameter.ty.kind, TyParamKind::Itself { .. }))
                else {
                    return Ok(None);
                };
                self.locals.get(&local(parameter.hir_id))
            }
            H::ExtendedApplication(callee, arguments) => {
                return self.generator_property_result_hint(value, callee, arguments, depth + 1);
            }
            H::Application(callee, arguments) => {
                if let H::Projection(base, name) = callee.kind {
                    if let Some(result) = self.generator_method_result_hint(
                        base,
                        name.name.as_str(),
                        arguments,
                        None,
                        value,
                        depth + 1,
                    )? {
                        return Ok(Some(result));
                    }
                }
                if let H::NFApplication(head, clauses) = callee.kind {
                    if let H::Projection(base, name) = head.kind {
                        return self.generator_method_result_hint(
                            base,
                            name.name.as_str(),
                            arguments,
                            Some(clauses),
                            value,
                            depth + 1,
                        );
                    }
                    return self.generator_explicit_signature_hint(head, clauses, depth + 1, true);
                }
                let (signature, generic, definition) = match callee.kind {
                    H::ResolvedDef { def_id, .. } => {
                        let Some(owner) = self.package.definition_owner(def_id) else {
                            return Ok(None);
                        };
                        if !matches!(
                            self.package.item(owner).map(|item| &item.kind),
                            Some(ItemKind::Fn(..))
                        ) {
                            return Ok(None);
                        }
                        self.ensure_signature(owner, value.span)?;
                        let Some(signature) = self.signatures.get(&owner) else {
                            return Ok(None);
                        };
                        (signature, self.type_parameters.get(&owner), Some(owner))
                    }
                    H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id) => {
                        let Some(signature) = self.locals.get(&local(id)) else {
                            return Ok(None);
                        };
                        (signature, None, None)
                    }
                    _ => {
                        let Some(signature) =
                            self.generator_expression_type_hint(callee, depth + 1)?
                        else {
                            return Ok(None);
                        };
                        let Term::Function { result, .. } = signature.callable_signature() else {
                            return Ok(None);
                        };
                        // The result is evidence only when it does not depend
                        // on this invocation's ordinary argument values.
                        if result.check_scope(&[]).is_err() {
                            return Ok(None);
                        }
                        return self.copy_alias_type(result, value.span).map(Some);
                    }
                };
                let signature = match signature {
                    Term::Closure { signature, .. } => signature.as_ref(),
                    _ => signature,
                };
                let Term::Function { result, .. } = signature.callable_signature() else {
                    return Ok(None);
                };
                // Callee-bound dependent inputs and uninstantiated generic
                // parameters are not caller type evidence. A generic producer
                // may still have a fixed result independent of those inputs.
                if result.check_scope(&[]).is_err() {
                    return Ok(None);
                }
                if let Some(ids) = generic
                    && input_observation::uses_any(
                        result,
                        ids.iter().copied(),
                        &mut self.required_steps,
                        value.span,
                    )?
                {
                    let def = definition.ok_or_else(|| {
                        error(value.span, "missing generator definition for result hint")
                    })?;
                    return self.generator_inferred_result_hint(
                        def,
                        arguments,
                        value,
                        depth + 1,
                        &[],
                    );
                }
                Some(result.as_ref())
            }
            _ => None,
        };
        let Some(ty) = ty else { return Ok(None) };
        let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let bounded = nir::type_computations::charge_term(ty, &mut fuel);
        self.required_steps = fuel as u64;
        bounded.map_err(|e| error(value.span, e.to_string()))?;
        Ok(Some(ty.clone()))
    }

    // Read the selected inherent declaration's signature without preparing the
    // receiver or arguments. Normal invocation still checks access, contracts,
    // phases and method-local inputs at the original source position.
    fn generator_method_result_hint(
        &mut self,
        base: &Expr<'_>,
        name: &str,
        inputs: &[Arg<'_>],
        clauses: Option<&[Arg<'_>]>,
        site: &Expr<'_>,
        depth: usize,
    ) -> Result<Option<Term>, Error> {
        let span = site.span;
        if !self.interfaces_ready || depth >= 64 {
            return Ok(None);
        }
        let Some(subject) = self.generator_expression_type_hint(base, depth)? else {
            return Ok(None);
        };
        // A callable data field follows ordinary projection rules; a method
        // with the same spelling must not supply its result instead.
        if self
            .generator_layout_field_type_hint(&subject, name, span)?
            .is_some()
        {
            return Ok(None);
        }
        let Some((implementation, arguments)) =
            self.select_inherent_method_implementation(&subject, name, span)?
        else {
            return Ok(None);
        };
        let Some(body) = self
            .checked_implementations
            .iter()
            .find(|item| item.declaration == implementation)
            .and_then(|item| item.methods.iter().find(|(member, _)| member == name))
            .map(|(_, body)| *body)
        else {
            return Ok(None);
        };
        let Some(owner) = self.source_declarations.owner(body) else {
            return Ok(None);
        };
        if let Some(clauses) = clauses {
            return self.generator_explicit_owner_signature_hint(
                owner,
                site,
                clauses,
                depth + 1,
                true,
                &arguments,
            );
        }
        let Some(signature) = self.signatures.get(&owner) else {
            return Ok(None);
        };
        let parameters = &self.type_parameters[&owner];
        if arguments.len() > parameters.len() {
            return Ok(None);
        }
        let Term::Function { result, .. } = signature.callable_signature() else {
            return Ok(None);
        };
        if result.check_scope(&[]).is_err() {
            return Ok(None);
        }
        if input_observation::uses_any(
            result,
            parameters[arguments.len()..].iter().copied(),
            &mut self.required_steps,
            span,
        )? {
            let mut supplied = Vec::with_capacity(inputs.len() + 1);
            supplied.push(Arg::Positional(base));
            supplied.extend(inputs.iter().cloned());
            return self.generator_inferred_result_hint(
                owner,
                &supplied,
                site,
                depth + 1,
                &arguments,
            );
        }
        let result =
            self.instantiate_input_types(result, &parameters[..arguments.len()], &arguments, span)?;
        self.copy_alias_type(&result, span).map(Some)
    }

    fn generator_match_type_hint(
        &mut self,
        subject: &Expr<'_>,
        arms: &[hir::pattern::PatternArm<'_>],
        depth: usize,
    ) -> Result<Option<Term>, Error> {
        if depth >= 64 {
            return Ok(None);
        }
        let Some(subject_type) = self.generator_intrinsic_input_hint(subject, depth + 1)? else {
            return self.generator_branch_type_hint(arms.iter().map(|arm| arm.body), depth + 1);
        };
        let mut common = None;
        for arm in arms {
            let saved = self.locals.clone();
            let result = (|| {
                self.generator_pattern_type_hints(&arm.pat, &subject_type, depth + 1)?;
                self.generator_expression_type_hint(arm.body, depth + 1)
            })();
            self.locals = saved;
            let Some(ty) = result? else {
                return Ok(None);
            };
            if common.as_ref().is_some_and(|previous| previous != &ty) {
                return Ok(None);
            }
            common = Some(ty);
        }
        Ok(common)
    }

    fn generator_block_type_hint(
        &mut self,
        block: &hir::expr::Block<'_>,
        depth: usize,
    ) -> Result<Option<Term>, Error> {
        if depth >= 64 {
            return Ok(None);
        }
        let saved = self.locals.clone();
        let result = (|| {
            for statement in block.stmts {
                self.required_steps = self.required_steps.checked_sub(1).ok_or_else(|| {
                    error(statement.span, "generator block evidence budget exhausted")
                })?;
                let H::Let(declaration) = &statement.kind else {
                    continue;
                };
                let ty = if let Some(annotation) = declaration.ty {
                    self.generator_static_type_hint(annotation, depth + 1, None)?
                } else if let Some(value) = declaration.init {
                    self.generator_intrinsic_input_hint(value, depth + 1)?
                } else {
                    None
                };
                if let Some(ty) = ty {
                    self.generator_pattern_type_hints(&declaration.pattern, &ty, depth + 1)?;
                }
            }
            match block.expr {
                Some(tail) => self.generator_expression_type_hint(tail, depth + 1),
                None => Ok(None),
            }
        })();
        self.locals = saved;
        result
    }

    fn generator_pattern_type_hints(
        &mut self,
        pattern: &hir::pattern::Pattern<'_>,
        ty: &Term,
        depth: usize,
    ) -> Result<(), Error> {
        self.required_steps = self
            .required_steps
            .checked_sub(1)
            .ok_or_else(|| error(pattern.span, "generator binding evidence budget exhausted"))?;
        if depth >= 64 {
            return Ok(());
        }
        match &pattern.kind {
            hir::pattern::PatternKind::Binding(hir::common::BindingMode::ByValue, _, inner) => {
                if let Some(inner) = inner {
                    self.generator_pattern_type_hints(inner, ty, depth + 1)?;
                }
                let ty = self.copy_alias_type(ty, pattern.span)?;
                let binding = local(pattern.hir_id);
                self.locals.insert(binding, ty);
            }
            hir::pattern::PatternKind::Guard(inner, _) => {
                self.generator_pattern_type_hints(inner, ty, depth + 1)?;
            }
            hir::pattern::PatternKind::Or(alternatives) => {
                // Only export evidence agreed by every alternative. Each probe
                // has its own scope; the first alternative owns canonical IDs,
                // as in normal pattern elaboration.
                let mut common: Option<BTreeMap<String, (n::LocalId, Term)>> = None;
                for alternative in *alternatives {
                    let outer = self.locals.clone();
                    let result = (|| {
                        self.generator_pattern_type_hints(alternative, ty, depth + 1)?;
                        let mut evidence = BTreeMap::new();
                        for (name, binding) in pattern_bindings(alternative)? {
                            if let Some(ty) = self.locals.shared(&binding).cloned() {
                                let copied = self.copy_alias_type(&ty, alternative.span);
                                evidence.insert(name, (binding, copied?));
                            }
                        }
                        Ok::<_, Error>(evidence)
                    })();
                    self.locals = outer;
                    let evidence = result?;
                    if let Some(common) = &mut common {
                        common.retain(|name, (_, ty)| {
                            evidence.get(name).is_some_and(|(_, other)| other == ty)
                        });
                    } else {
                        common = Some(evidence);
                    }
                }
                for (_, (binding, ty)) in common.into_iter().flatten() {
                    self.locals.insert(binding, ty);
                }
            }
            hir::pattern::PatternKind::Tuple(patterns) => {
                if let Term::Tuple(fields) = self.structural_type(ty, pattern.span)? {
                    if patterns.len() == fields.len() {
                        for (pattern, ty) in patterns.iter().zip(&fields) {
                            self.generator_pattern_type_hints(pattern, ty, depth + 1)?;
                        }
                    }
                }
            }
            hir::pattern::PatternKind::Struct(head, fields, false)
                if matches!(head.kind, hir::pattern::PatternKind::Wild) =>
            {
                for field in *fields {
                    self.required_steps = self.required_steps.checked_sub(1).ok_or_else(|| {
                        error(
                            field.span,
                            "generator field binding evidence budget exhausted",
                        )
                    })?;

                    if let Some(ty) = self.generator_layout_field_type_hint(
                        ty,
                        field.ident.name.as_str(),
                        field.span,
                    )? {
                        self.generator_pattern_type_hints(&field.pat, &ty, depth + 1)?;
                    }
                }
            }
            hir::pattern::PatternKind::AppTuple(head, patterns) => {
                if let Some((n::VariantShape::Tuple, fields)) =
                    self.generator_variant_field_hints(head, ty, pattern.span)?
                {
                    if patterns.len() == fields.len() {
                        for (pattern, ty) in patterns.iter().zip(&fields) {
                            self.generator_pattern_type_hints(pattern, ty, depth + 1)?;
                        }
                    }
                }
            }
            hir::pattern::PatternKind::Struct(head, patterns, false) => {
                if let Some((n::VariantShape::Named(names), fields)) =
                    self.generator_variant_field_hints(head, ty, pattern.span)?
                {
                    for field in *patterns {
                        self.required_steps =
                            self.required_steps.checked_sub(1).ok_or_else(|| {
                                error(field.span, "generator variant evidence budget exhausted")
                            })?;
                        if let Some(index) = names
                            .iter()
                            .position(|name| name == field.ident.name.as_str())
                        {
                            self.generator_pattern_type_hints(
                                &field.pat,
                                &fields[index],
                                depth + 1,
                            )?;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn generator_variant_field_hints(
        &mut self,
        head: &hir::pattern::Pattern<'_>,
        ty: &Term,
        span: Span,
    ) -> Result<Option<(n::VariantShape, Vec<Term>)>, Error> {
        let hir::pattern::PatternKind::Const(expression) = &head.kind else {
            return Ok(None);
        };
        let Some(name) = enum_groups::symbol_path(expression) else {
            return Ok(None);
        };
        let Term::Nominal {
            declaration,
            arguments,
        } = self.structural_type(ty, span)?
        else {
            return Ok(None);
        };
        let Some(definition) = self.enums.get(&declaration) else {
            return Ok(None);
        };
        let Some(variant) = definition
            .variants
            .iter()
            .find(|variant| variant.name == name)
        else {
            return Ok(None);
        };
        let shape_work = match &variant.shape {
            n::VariantShape::Named(names) => names
                .iter()
                .try_fold(0u64, |work, name| work.checked_add(name.len() as u64 + 1)),
            _ => Some(1),
        };
        self.required_steps = shape_work
            .and_then(|work| self.required_steps.checked_sub(work))
            .ok_or_else(|| error(span, "generator variant evidence budget exhausted"))?;
        let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let before = fuel;
        let fields = nir::normal_forms::instantiate_value_fields(
            &definition.type_parameters,
            &definition.parameter_types,
            &arguments,
            variant.fields.iter(),
            &mut fuel,
        );
        self.required_steps -= (before - fuel) as u64;
        Ok(fields.map(|fields| (variant.shape.clone(), fields)))
    }

    // The declared leaf fixes the outer type. Source checking still owns the
    // payload and any required computation of the qualified type arguments.
    fn qualified_variant_type_hint(
        &mut self,
        value: &Expr<'_>,
        depth: usize,
    ) -> Result<Option<Term>, Error> {
        let mut root = match value.kind {
            H::Projection(..) => value,
            H::Application(head, _) | H::ExtendedApplication(head, _) => head,
            _ => return Ok(None),
        };
        let mut names = Vec::new();
        while let H::Projection(parent, field) = &root.kind {
            if names.len() >= 64 {
                return Ok(None);
            }
            names.push(field.name.as_str());
            root = parent;
        }
        if names.is_empty() || !matches!(root.kind, H::ResolvedDef { .. } | H::NFApplication(..)) {
            return Ok(None);
        }
        let Some(ty @ Term::Nominal { declaration, .. }) =
            self.generator_static_type_hint(root, depth + 1, None)?
        else {
            return Ok(None);
        };
        // Forming a layout can invoke enum encodings or payload type producers.
        // Only an already available namespace is evidence at this point.
        let Some(definition) = self.enums.get(&declaration) else {
            return Ok(None);
        };
        self.required_steps = self
            .required_steps
            .checked_sub(definition.variants.len() as u64 + names.len() as u64)
            .ok_or_else(|| error(value.span, "enum variant evidence budget exhausted"))?;
        names.reverse();
        let name = names.join(".");
        Ok(definition
            .variants
            .iter()
            .any(|variant| {
                variant.name == name
                    && matches!(
                        (&variant.shape, &value.kind),
                        (n::VariantShape::Unit, H::Projection(..))
                            | (n::VariantShape::Tuple, H::Application(..))
                            | (n::VariantShape::Named(_), H::ExtendedApplication(..))
                    )
            })
            .then_some(ty))
    }

    // Built-in owned fields have a layout-derived type. Reading that layout
    // does not read the object, invoke its producer, or select a method/getter.
    fn generator_field_type_hint(
        &mut self,
        base: &Expr<'_>,
        name: &str,
        span: Span,
        depth: usize,
    ) -> Result<Option<Term>, Error> {
        let Some(ty) = self.generator_expression_type_hint(base, depth)? else {
            return Ok(None);
        };
        self.generator_layout_field_type_hint(&ty, name, span)
    }

    fn generator_layout_field_type_hint(
        &mut self,
        ty: &Term,
        name: &str,
        span: Span,
    ) -> Result<Option<Term>, Error> {
        let shape = self.structural_type(ty, span)?;
        match shape {
            Term::Record(fields) => Ok(fields
                .into_iter()
                .find(|(field, _)| field == name)
                .map(|(_, ty)| ty)),
            Term::Nominal {
                declaration,
                arguments,
            } => {
                let Some(definition) = self.structs.get(&declaration) else {
                    return Ok(None);
                };
                let Some((_, field)) = definition.fields.iter().find(|(field, _)| field == name)
                else {
                    return Ok(None);
                };
                let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                let before = fuel;
                let fields = nir::normal_forms::instantiate_value_fields(
                    &definition.type_parameters,
                    &definition.parameter_types,
                    &arguments,
                    std::iter::once(field),
                    &mut fuel,
                );
                self.required_steps -= (before - fuel) as u64;
                Ok(fields.and_then(|mut fields| fields.pop()))
            }
            _ => Ok(None),
        }
    }

    fn generator_property_result_hint(
        &mut self,
        site: &Expr<'_>,
        callee: &Expr<'_>,
        arguments: &[Arg<'_>],
        depth: usize,
    ) -> Result<Option<Term>, Error> {
        if depth >= 64 {
            return Ok(None);
        }
        let head = match callee.kind {
            H::NFApplication(head, _) => head,
            _ => callee,
        };
        let H::ResolvedDef { def_id, .. } = head.kind else {
            return Ok(None);
        };
        let Some(owner) = self.package.definition_owner(def_id) else {
            return Ok(None);
        };
        if self
            .package
            .item(owner)
            .is_some_and(|item| matches!(item.kind, ItemKind::Struct(_) | ItemKind::Enum(_)))
        {
            return self.generator_static_type_hint(callee, depth + 1, None);
        }
        let Some(ItemKind::Fn(signature, _)) = self.package.item(owner).map(|item| &item.kind)
        else {
            return Ok(None);
        };
        if signature.modifiers.is_normal_form_head {
            return Ok(None);
        }
        if !arguments
            .iter()
            .any(|argument| matches!(argument, Arg::Named(..)))
        {
            let call = Expr {
                kind: H::Application(callee, arguments),
                ..site.clone()
            };
            return self.generator_expression_type_hint(&call, depth + 1);
        }
        self.required_steps = self
            .required_steps
            .checked_sub(arguments.len() as u64 + signature.params.len() as u64)
            .ok_or_else(|| error(site.span, "generator property evidence budget exhausted"))?;
        let collectors: Vec<_> = signature
            .params
            .iter()
            .filter(|param| matches!(param.ty.kind, TyParamKind::Varadic(..)))
            .map(|param| (param.name, param.index as usize))
            .collect();
        let Ok((collector, _)) =
            self.property_collector(owner, &collectors, None, None, None, site.span)
        else {
            return Ok(None);
        };
        let fields: Vec<_> = arguments
            .iter()
            .filter_map(|argument| match argument {
                Arg::Named(name, value) => Some(hir::expr::FieldExpr {
                    ident: *name,
                    expr: value,
                    span: value.span,
                }),
                _ => None,
            })
            .collect();
        let packet = Expr {
            kind: H::CollectedProperties(&fields),
            ..site.clone()
        };
        let mut inserted = false;
        let inputs: Vec<_> = arguments
            .iter()
            .filter_map(|argument| match argument {
                Arg::Named(..) if !inserted => {
                    inserted = true;
                    Some(Arg::Named(collector, &packet))
                }
                Arg::Named(..) => None,
                other => Some(other.clone()),
            })
            .collect();
        let call = Expr {
            kind: H::Application(callee, &inputs),
            ..site.clone()
        };
        self.generator_expression_type_hint(&call, depth + 1)
    }

    fn generator_inferred_result_hint(
        &mut self,
        owner: OwnerId,
        arguments: &[Arg<'_>],
        site: &Expr<'_>,
        depth: usize,
        established: &[Term],
    ) -> Result<Option<Term>, Error> {
        let Some(ItemKind::Fn(declaration, _)) = self.package.item(owner).map(|item| &item.kind)
        else {
            return Ok(None);
        };
        self.required_steps = self
            .required_steps
            .checked_sub(arguments.len() as u64)
            .ok_or_else(|| error(site.span, "generator input evidence budget exhausted"))?;
        let mut flat = Vec::new();
        let mut packet_types = BTreeMap::new();
        for argument in arguments {
            match argument {
                Arg::Expand(packet) => {
                    if let H::Tuple(fields) = packet.kind {
                        self.required_steps = self
                            .required_steps
                            .checked_sub(fields.len() as u64)
                            .ok_or_else(|| {
                                error(packet.span, "generator input evidence budget exhausted")
                            })?;
                        flat.extend(fields.iter().map(|field| (None, field.clone(), false)));
                    } else if !matches!(packet.kind, H::Unit) {
                        let Some(fields) = self.generator_packet_type_hint(packet, depth + 1)?
                        else {
                            return Ok(None);
                        };
                        for ty in fields {
                            let binding = self.spread_binding(packet.span)?;
                            let id = hir::HirId::new(
                                hir::OwnerId::INVALID,
                                hir::ItemLocalId::new(binding.index),
                            );
                            packet_types.insert(local(id), ty);
                            flat.push((
                                None,
                                Expr {
                                    hir_id: id,
                                    span: packet.span,
                                    kind: H::ResolvedLocal(
                                        hir::Symbol::intern("$generator-type-evidence"),
                                        id,
                                    ),
                                },
                                false,
                            ));
                        }
                    }
                }
                Arg::Positional(value) => flat.push((None, (**value).clone(), false)),
                Arg::PostLambda(value) => flat.push((None, (**value).clone(), true)),
                Arg::Named(name, value) => flat.push((Some(*name), (**value).clone(), false)),
                _ => return Ok(None),
            }
        }
        let arguments: Vec<_> = flat
            .iter()
            .map(|(name, value, post)| {
                if *post {
                    Arg::PostLambda(value)
                } else if let Some(name) = name {
                    Arg::Named(*name, value)
                } else {
                    Arg::Positional(value)
                }
            })
            .collect();
        let signature = &self.signatures[&owner];
        let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let bounded = nir::type_computations::charge_term(signature, &mut fuel);
        self.required_steps = fuel as u64;
        bounded.map_err(|e| error(site.span, e.to_string()))?;
        let signature = signature.callable_signature().clone();
        let all_parameters = self.type_parameters[&owner].clone();
        if declaration.clause_params.len() + established.len() != all_parameters.len() {
            return Ok(None);
        }
        let binders = self.input_binders(&all_parameters);
        let mut parameters = Vec::new();
        let mut assigned = established.to_vec();
        for (local_index, clause) in declaration.clause_params.iter().enumerate() {
            let index = established.len() + local_index;
            let ty = match clause.kind {
                hir::clause::ClauseParamKind::Optional(_, _, default) => {
                    let bindings = Some((all_parameters.as_slice(), assigned.as_slice()));
                    let hint = if binders[index].sort == Sort::Type {
                        self.generator_static_type_hint(default, depth + 1, bindings)?
                    } else {
                        let Some(domain) = self.trait_input_domain(all_parameters[index]) else {
                            return Ok(None);
                        };
                        let domain = self.instantiate_generator_type(
                            &domain,
                            &binders[..index],
                            &assigned,
                            default.span,
                        )?;
                        self.generator_static_value_hint(default, &domain, depth + 1, bindings)?
                    };
                    let Some(ty) = hint else { return Ok(None) };
                    ty
                }
                _ => {
                    parameters.push(all_parameters[index]);
                    Term::Rigid {
                        declaration: all_parameters[index],
                        sort: binders[index].sort,
                    }
                }
            };
            assigned.push(ty);
        }
        // Fix static defaults before inference. A dependent default can retain
        // an earlier mandatory parameter, but never becomes a fresh variable.
        let signature =
            self.instantiate_generator_type(&signature, &binders, &assigned, site.span)?;
        let Term::Function {
            parameters: inputs, ..
        } = &signature
        else {
            return Ok(None);
        };
        let (routes, _) = route_arguments(
            &arguments,
            Some(declaration.params),
            inputs.len(),
            site.span,
        )?;
        let mut evidence = vec![None; inputs.len()];
        for route in routes {
            let expression = route.expression(site);
            let unconstrained = matches!(&inputs[route.parameter].ty,
                Term::Rigid { declaration, sort: Sort::Type } if parameters.contains(declaration));
            let input_hint = |this: &mut Self, value: &Expr<'_>| {
                if let H::ResolvedLocal(_, id) = value.kind
                    && let Some(ty) = packet_types.get(&local(id))
                {
                    return this.copy_alias_type(ty, value.span).map(Some);
                }
                if unconstrained {
                    this.generator_intrinsic_input_hint(value, depth + 1)
                } else {
                    this.generator_expression_type_hint(value, depth + 1)
                }
            };
            evidence[route.parameter] = if route.is_collected() {
                let mut fields = Vec::new();
                let mut complete = true;
                for (_, input) in route.source_inputs() {
                    let Some(ty) = input_hint(self, input)? else {
                        complete = false;
                        break;
                    };
                    fields.push(ty);
                }
                if complete {
                    Some(self.tuple_value_type(fields, site.span)?)
                } else {
                    None
                }
            } else {
                input_hint(self, &expression)?
            };
        }
        let scheme = crate::calls::Scheme {
            parameter_sorts: self
                .input_binders(&parameters)
                .iter()
                .map(|p| p.sort)
                .collect(),
            type_parameters: parameters.len(),
            signature: signature
                .abstract_parameters(&self.input_binders(&parameters))
                .map_err(|e| error(site.span, e.to_string()))?,
        };
        // Incomplete or conflicting provisional evidence must not replace the
        // actual call's contextual checking and diagnostics.
        let input_domains = parameters
            .iter()
            .map(|id| self.trait_input_domain(*id).unwrap_or_else(|| p(P::Type)))
            .collect::<Vec<_>>();
        let Ok(candidate) = scheme.infer_declared_sparse_types_mode(
            &parameters,
            &input_domains,
            &evidence,
            None,
            None,
            &self.context,
            crate::ptc::Budget::default(),
            false,
            &[],
        ) else {
            return Ok(None);
        };
        Ok(candidate.result_type().ok().flatten())
    }

    // Only use intrinsic literal types when the producer's parameter itself
    // is unconstrained. Concrete destination types must keep contextual literal
    // checking, and numeric defaults are never chosen by evidence discovery.
    pub(super) fn generator_intrinsic_input_hint(
        &mut self,
        value: &Expr<'_>,
        depth: usize,
    ) -> Result<Option<Term>, Error> {
        if let Some(ty) = self.generator_expression_type_hint(value, depth)? {
            return Ok(Some(ty));
        }
        if depth >= 64 {
            return Ok(None);
        }
        match &value.kind {
            H::Lit(_) => Ok(self
                .checking_attempt(value.span, false, CheckingDisposition::Probe, |this| {
                    this.expr(value, None)
                })?
                .map(|checked| checked.ty)),
            H::Tuple(fields) => {
                let mut types = Vec::with_capacity(fields.len());
                for field in *fields {
                    let Some(ty) = self.generator_intrinsic_input_hint(field, depth + 1)? else {
                        return Ok(None);
                    };
                    types.push(ty);
                }
                self.tuple_value_type(types, value.span).map(Some)
            }
            H::CollectedProperties(fields) => {
                let mut names = BTreeSet::new();
                let mut types = Vec::with_capacity(fields.len());
                for field in *fields {
                    if !names.insert(field.ident.name.to_string()) {
                        return Ok(None);
                    }
                    let Some(ty) = self.generator_intrinsic_input_hint(field.expr, depth + 1)?
                    else {
                        return Ok(None);
                    };
                    types.push((field.ident.name.to_string(), ty));
                }
                Ok(Some(Term::Record(types)))
            }
            _ => Ok(None),
        }
    }

    /// Static hints are observations, not mandatory argument checking. A
    /// conflicting or incomplete routing shape yields no hint; an unknown
    /// named entry remains the same source error as before this observation.
    fn generator_routing_hint<T>(
        result: Result<T, input_routing::FailureKind>,
        span: Span,
    ) -> Result<Option<T>, Error> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(kind @ input_routing::FailureKind::UnknownName) => {
                Err(Self::type_input_routing_error(kind, span))
            }
            Err(_) => Ok(None),
        }
    }

    fn generator_explicit_signature_hint(
        &mut self,
        head: &Expr<'_>,
        arguments: &[Arg<'_>],
        depth: usize,
        result_only: bool,
    ) -> Result<Option<Term>, Error> {
        let H::ResolvedDef { def_id, .. } = head.kind else {
            return Ok(None);
        };
        let Some(owner) = self.package.definition_owner(def_id) else {
            return Ok(None);
        };
        self.generator_explicit_owner_signature_hint(
            owner,
            head,
            arguments,
            depth,
            result_only,
            &[],
        )
    }

    fn generator_explicit_owner_signature_hint(
        &mut self,
        owner: hir::OwnerId,
        head: &Expr<'_>,
        arguments: &[Arg<'_>],
        depth: usize,
        result_only: bool,
        established: &[Term],
    ) -> Result<Option<Term>, Error> {
        let Some(ItemKind::Fn(signature, _)) = self.package.item(owner).map(|item| &item.kind)
        else {
            return Ok(None);
        };
        if !result_only && signature.modifiers.is_normal_form_head {
            return Ok(None);
        }
        let comptime = signature.modifiers.is_comptime;
        let clauses = signature.clause_params;
        self.ensure_signature(owner, head.span)?;
        let Some(signature) = self.signatures.get(&owner) else {
            return Ok(None);
        };
        let observed = if result_only {
            let Term::Function { result, .. } = signature.callable_signature() else {
                return Ok(None);
            };
            result.as_ref()
        } else {
            signature
        };
        if observed.check_scope(&[]).is_err() {
            return Ok(None);
        }
        let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let bounded = nir::type_computations::charge_term(observed, &mut fuel);
        self.required_steps = fuel as u64;
        bounded.map_err(|e| error(head.span, e.to_string()))?;
        let result = if !result_only && comptime {
            Term::ComptimeFunction(Box::new(observed.clone()))
        } else {
            observed.clone()
        };
        let parameters = self
            .type_parameters
            .get(&owner)
            .cloned()
            .unwrap_or_default();
        if clauses.len() + established.len() != parameters.len() {
            return Ok(None);
        }
        let Some(mut routing) = Self::generator_routing_hint(
            clause_inputs::routing_cursor(clauses, arguments).map_err(|failure| failure.kind),
            head.span,
        )?
        else {
            return Ok(None);
        };
        let mut supplied = vec![None; clauses.len()];
        for argument in arguments {
            let (input, value) = match argument {
                Arg::Positional(value) => (input_routing::Input::Positional, *value),
                Arg::Named(name, value) => (input_routing::Input::Named(name.name), *value),
                _ => return Ok(None),
            };
            let Some(selection) = Self::generator_routing_hint(routing.select(&input), head.span)?
            else {
                return Ok(None);
            };
            // A signature hint needs one complete value for each input. A
            // repeated collector element must go through collection checking.
            if supplied[selection.parameter].replace(value).is_some() {
                return Ok(None);
            }
        }
        // Route first, then complete the declaration telescope. Later value
        // domains and defaults can depend on earlier Type or value clauses.
        let binders = self.input_binders(&parameters);
        let mut completed = established.to_vec();
        for (clause_index, supplied) in supplied.into_iter().enumerate() {
            let index = established.len() + clause_index;
            let (value, bindings) = match supplied {
                Some(value) => (value, None),
                None => {
                    let hir::clause::ClauseParamKind::Optional(_, _, default) =
                        clauses[clause_index].kind
                    else {
                        return Ok(None);
                    };
                    (default, Some((parameters.as_slice(), completed.as_slice())))
                }
            };
            let hint = if binders[index].sort == Sort::Type {
                self.generator_static_type_hint(value, depth + 1, bindings)?
            } else {
                let Some(domain) = self.trait_input_domain(parameters[index]) else {
                    return Ok(None);
                };
                let domain = self.instantiate_generator_type(
                    &domain,
                    &binders[..index],
                    &completed,
                    value.span,
                )?;
                self.generator_static_value_hint(value, &domain, depth + 1, bindings)?
            };
            let Some(hint) = hint else { return Ok(None) };
            completed.push(hint);
        }
        self.instantiate_generator_type(
            &result,
            &self.input_binders(&parameters),
            &completed,
            head.span,
        )
        .map(Some)
    }

    /// Read stable value evidence without invoking a producer or guessing an
    /// unresolved clause. Call checking still validates the full input domain.
    fn generator_static_value_hint(
        &mut self,
        argument: &Expr<'_>,
        domain: &Term,
        depth: usize,
        bindings: Option<(&[DeclarationId], &[Term])>,
    ) -> Result<Option<Term>, Error> {
        if *domain == p(P::Type) {
            return self.generator_static_type_hint(argument, depth, bindings);
        }
        self.required_steps = self
            .required_steps
            .checked_sub(1)
            .ok_or_else(|| error(argument.span, "generator value evidence budget exhausted"))?;
        if depth >= 64 {
            return Ok(None);
        }
        if let H::ResolvedClauseParam(_, id) = argument.kind {
            let id = self.visible_clause_input(id, argument.span)?;
            let supplied = bindings.and_then(|(parameters, values)| {
                parameters
                    .iter()
                    .position(|parameter| *parameter == id)
                    .and_then(|slot| values.get(slot))
            });
            let value = if let Some(value) = supplied {
                self.copy_alias_type(value, argument.span)?
            } else if bindings.is_some_and(|(parameters, _)| parameters.contains(&id)) {
                // A later default cannot borrow evidence from an unrelated
                // surrounding instantiation of the same declaration.
                return Ok(None);
            } else if let Some(value) = self.alias_substitution.shared(&id).cloned() {
                self.copy_alias_type(&value, argument.span)?
            } else {
                if self.input_binders(&[id])[0].sort != Sort::ComptimeValue {
                    return Ok(None);
                }
                self.copy_alias_type(
                    &Term::Rigid {
                        declaration: id,
                        sort: Sort::ComptimeValue,
                    },
                    argument.span,
                )?
            };
            return Ok((value.sort() == Sort::ComptimeValue).then_some(value));
        }
        match &argument.kind {
            H::List(items) => {
                let inputs: Vec<_> = items.iter().map(|item| (item, false)).collect();
                return self.generator_static_collection_hint(
                    &inputs,
                    domain,
                    depth,
                    bindings,
                    argument.span,
                );
            }
            H::Block(block) | H::ComptimeBlock(block) if block.stmts.is_empty() => {
                return match block.expr {
                    Some(value) => {
                        self.generator_static_value_hint(value, domain, depth + 1, bindings)
                    }
                    None => Ok(None),
                };
            }
            H::If(guard, yes, Some(no)) => {
                return self.static_conditional_result(guard, yes, no, domain, depth, bindings);
            }
            H::Application(callee, args) => {
                return self.static_call_result(callee, args, domain, depth, bindings);
            }
            H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id)
                if self.immutable.contains(&local(*id)) =>
            {
                let binding = local(*id);
                return self.with_observation_budget(argument.span, |this, budget| {
                    if let Some((_, value)) = this
                        .observed_generator_input(binding)
                        .filter(|(actual, _)| *actual == domain)
                    {
                        return Ok(Some(nir::copy_budget::clone_term(
                            value,
                            &mut budget.steps,
                        )?));
                    }
                    match this
                        .generator_data
                        .get(&binding)
                        .and_then(Option::as_ref)
                        .filter(|value| &value.ty == domain)
                    {
                        Some(value) => this.normal_input_hint(value, budget),
                        None => Ok(None),
                    }
                });
            }
            H::ResolvedDef { def_id, .. } => {
                let value =
                    self.with_observation_budget(argument.span, |this, budget| {
                        match this
                            .package
                            .definition_owner(*def_id)
                            .and_then(|owner| this.constants.get(&owner))
                            .filter(|value| &value.ty == domain)
                        {
                            Some(value) => this.normal_input_hint(value, budget),
                            None => Ok(None),
                        }
                    })?;
                if value.is_some() {
                    return Ok(value);
                }
                // Observe constant syntax without scheduling its invocation.
                // Calls and unresolved inputs remain unknown; cycles are bounded
                // by the same depth limit as aliases and collection evidence.
                let Some(ItemKind::Const(_, initializer)) = self
                    .package
                    .definition_owner(*def_id)
                    .and_then(|owner| self.package.item(owner))
                    .map(|item| &item.kind)
                else {
                    return Ok(None);
                };
                return self.generator_static_value_hint(initializer, domain, depth + 1, None);
            }
            _ => {}
        }
        if !matches!(argument.kind, H::Lit(_)) {
            return Ok(None);
        }
        let checked =
            self.checking_attempt(argument.span, false, CheckingDisposition::Probe, |this| {
                this.expr(argument, Some(domain))
            })?;
        match checked {
            Some(checked) => self.with_observation_budget(argument.span, |this, budget| {
                this.normal_input_hint(&checked, budget)
            }),
            None => Ok(None),
        }
    }

    fn generator_static_collection_hint(
        &mut self,
        inputs: &[(&Expr<'_>, bool)],
        domain: &Term,
        depth: usize,
        bindings: Option<(&[DeclarationId], &[Term])>,
        span: Span,
    ) -> Result<Option<Term>, Error> {
        let element = self.with_observation_budget(span, |this, budget| {
            this.list_element_type(domain)
                .map(|ty| nir::copy_budget::clone_term(ty, &mut budget.steps))
                .transpose()
                .map_err(Into::into)
        })?;
        let Some(element) = element else {
            return Ok(None);
        };
        let mut values = Vec::new();
        for &(input, spread) in inputs {
            let ty = if spread { domain } else { &element };
            let Some(value) = self.generator_static_value_hint(input, ty, depth + 1, bindings)?
            else {
                return Ok(None);
            };
            values.push((value, spread));
        }
        self.with_observation_budget(span, |_, budget| {
            normal::observation::optional(normal::collect_list_inputs(
                domain,
                &element,
                values.into_iter(),
                budget,
                |part, _| Ok(part),
            ))
        })
    }

    pub(in crate::program) fn generator_static_type_hint(
        &mut self,
        value: &Expr<'_>,
        depth: usize,
        bindings: Option<(&[DeclarationId], &[Term])>,
    ) -> Result<Option<Term>, Error> {
        self.required_steps = self
            .required_steps
            .checked_sub(1)
            .ok_or_else(|| error(value.span, "generator type evidence budget exhausted"))?;
        if depth >= 64 {
            return Ok(None);
        }
        match &value.kind {
            H::Block(block) | H::ComptimeBlock(block) if block.stmts.is_empty() => match block.expr
            {
                Some(value) => self.generator_static_type_hint(value, depth + 1, bindings),
                None => Ok(None),
            },
            H::If(guard, yes, Some(no)) => {
                self.static_conditional_result(guard, yes, no, &p(P::Type), depth, bindings)
            }
            H::Application(callee, args) => {
                self.static_call_result(callee, args, &p(P::Type), depth, bindings)
            }
            H::TyOptional(inner) => Ok(self
                .generator_static_type_hint(inner, depth + 1, bindings)?
                .map(|ty| Term::Optional(Box::new(ty)))),
            H::TyTraitObject(trait_expr) => {
                self.dyn_trait_type_term(trait_expr, value.span).map(Some)
            }
            H::Builtin(_) | H::TyType | H::TyVoid | H::TyNoReturn => {
                self.type_expr(value).map(Some)
            }
            H::NFApplication(head, arguments) => {
                let H::ResolvedDef { def_id, .. } = head.kind else {
                    return Ok(None);
                };
                let Some(owner) = self.package.definition_owner(def_id) else {
                    return Ok(None);
                };
                if self.package.item(owner).is_some_and(|item| {
                    matches!(item.kind, ItemKind::Struct(_) | ItemKind::Enum(_))
                }) {
                    if self.type_parameters[&owner].len() != arguments.len() {
                        return Ok(None);
                    }
                    let binders = self.input_binders(&self.type_parameters[&owner]);
                    let mut types = Vec::new();
                    for (argument, binder) in arguments.iter().zip(&binders) {
                        let Arg::Positional(argument) = argument else {
                            return Ok(None);
                        };
                        let value = if binder.sort == Sort::Type {
                            self.generator_static_type_hint(argument, depth + 1, bindings)?
                        } else {
                            let Some(domain) = self.trait_input_domain(binder.declaration) else {
                                return Ok(None);
                            };
                            let domain = self.instantiate_generator_type(
                                &domain,
                                &binders[..types.len()],
                                &types,
                                argument.span,
                            )?;
                            self.generator_static_value_hint(
                                argument,
                                &domain,
                                depth + 1,
                                bindings,
                            )?
                        };
                        let Some(value) = value else { return Ok(None) };
                        types.push(value);
                    }
                    if !self.nominal_capture_ids(owner).is_empty() {
                        return Ok(None);
                    }
                    return Ok(Some(Term::Nominal {
                        declaration: declaration(self.package, &self.package_identities, owner),
                        arguments: types,
                    }));
                }
                let Some(ItemKind::Fn(signature, _)) =
                    self.package.item(owner).map(|item| &item.kind)
                else {
                    return Ok(None);
                };
                if !signature.modifiers.is_normal_form_head {
                    return Ok(None);
                }
                if !self.normal_parameters.contains_key(&owner) {
                    return Ok(None);
                }
                self.generator_static_normal_form_hint(
                    owner, arguments, depth, bindings, value.span,
                )
            }
            H::ResolvedDef { def_id, .. } => {
                let Some(owner) = self.package.definition_owner(*def_id) else {
                    return Ok(None);
                };
                if self.package.item(owner).is_some_and(|item| {
                    matches!(item.kind, ItemKind::Struct(_) | ItemKind::Enum(_))
                }) && self.type_parameters[&owner].is_empty()
                    && self.nominal_capture_ids(owner).is_empty()
                {
                    return Ok(Some(self.nominal_self_type(owner)));
                }
                let Some(ItemKind::TypeAlias(target, clauses, constraints)) =
                    self.package.item(owner).map(|item| &item.kind)
                else {
                    return Ok(None);
                };
                // Only transparent, non-generic syntax aliases participate.
                // Do not invoke an alias RHS or discharge alias contracts here.
                if !clauses.is_empty() || !constraints.is_empty() {
                    return Ok(None);
                }
                self.generator_static_type_hint(target, depth + 1, bindings)
            }
            H::ResolvedClauseParam(_, id) => {
                if let Some((parameters, assigned)) = bindings {
                    let declaration = self.visible_clause_input(*id, value.span)?;
                    let Some(index) = parameters
                        .iter()
                        .position(|parameter| *parameter == declaration)
                    else {
                        return Ok(None);
                    };
                    return assigned
                        .get(index)
                        .map(|ty| self.copy_alias_type(ty, value.span))
                        .transpose();
                }
                self.type_expr(value).map(Some)
            }
            H::TyPtr(inner) => Ok(self
                .generator_static_type_hint(inner, depth + 1, bindings)?
                .map(|ty| Term::Pointer(Box::new(ty)))),
            H::TyFn(inputs) | H::TyComptimeFn(inputs) => {
                let mut parameters = Vec::with_capacity(inputs.len());
                for input in *inputs {
                    if input.flags != 0 {
                        return Ok(None);
                    }
                    let TyParamKind::Positional(ty) = input.kind else {
                        return Ok(None);
                    };
                    let Some(ty) = self.generator_static_type_hint(ty, depth + 1, bindings)? else {
                        return Ok(None);
                    };
                    parameters.push(Parameter {
                        sort: Sort::Runtime,
                        ty: ty
                            .abstract_parameters(&[])
                            .map_err(|e| error(input.span, e.to_string()))?,
                    });
                }
                Ok(Some(
                    Term::Function {
                        parameters,
                        result: Box::new(p(P::Void)),
                    }
                    .with_comptime_phase(matches!(value.kind, H::TyComptimeFn(_))),
                ))
            }
            H::TyFnArrow(input, output) => {
                let Some(input) = self.generator_static_type_hint(input, depth + 1, bindings)?
                else {
                    return Ok(None);
                };
                if !matches!(input.callable_signature(), Term::Function { .. }) {
                    return Ok(None);
                }
                let Some(result) = self.generator_static_type_hint(output, depth + 1, bindings)?
                else {
                    return Ok(None);
                };
                let result = result
                    .abstract_parameters(&[])
                    .map_err(|e| error(output.span, e.to_string()))?;
                Ok(input.with_callable_result(result))
            }
            H::TyClosure(context, body) => {
                let H::TyClosureEnvironment(inputs) = context.kind else {
                    return Ok(None);
                };
                let mut names = std::collections::HashSet::new();
                let mut environment = Vec::with_capacity(inputs.len());
                for input in inputs {
                    if input.value.is_some() || !names.insert(input.name.name) {
                        return Ok(None);
                    }
                    let Some(ty) =
                        self.generator_static_type_hint(input.ty, depth + 1, bindings)?
                    else {
                        return Ok(None);
                    };
                    environment.push(ty);
                }
                let Some(signature) = self.generator_static_type_hint(body, depth + 1, bindings)?
                else {
                    return Ok(None);
                };
                if environment.is_empty() {
                    return Ok(Some(signature));
                }
                if !matches!(
                    signature,
                    Term::Function { .. }
                        | Term::ComptimeFunction(_)
                        | Term::UnsafeFunction(_)
                        | Term::PureFunction(_)
                        | Term::TraitObject { .. }
                ) {
                    return Ok(None);
                }
                Ok(Some(Term::Closure {
                    environment,
                    signature: Box::new(signature),
                }))
            }
            H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id)
                if self.immutable.contains(&local(*id)) =>
            {
                if let Some(ty) = self.observed_local_type(local(*id), value.span)? {
                    return Ok(Some(ty));
                }
                let Some(Some(n::Expr {
                    kind: K::TypeValue(ty),
                    ..
                })) = self.generator_data.get(&local(*id))
                else {
                    return Ok(None);
                };
                let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                let bounded = nir::type_computations::charge_term(ty, &mut fuel);
                self.required_steps = fuel as u64;
                bounded.map_err(|e| error(value.span, e.to_string()))?;
                Ok(Some(ty.clone()))
            }
            _ => Ok(None),
        }
    }

    fn generator_static_normal_form_hint(
        &mut self,
        owner: OwnerId,
        arguments: &[Arg<'_>],
        depth: usize,
        outer_bindings: Option<(&[DeclarationId], &[Term])>,
        span: Span,
    ) -> Result<Option<Term>, Error> {
        self.required_steps = self
            .required_steps
            .checked_sub(
                arguments
                    .len()
                    .saturating_add(self.normal_parameters[&owner].len()) as u64,
            )
            .ok_or_else(|| error(span, "generator normal-form evidence budget exhausted"))?;
        let clauses = self.type_clause_params(owner);
        let parameters: Vec<_> = self.normal_parameters[&owner]
            .iter()
            .map(|(id, _, _)| *id)
            .collect();
        if clauses.len() != parameters.len() {
            return Ok(None);
        }
        let collector = clauses.last().and_then(|clause| {
            matches!(clause.kind, hir::clause::ClauseParamKind::Varadic(..))
                .then_some(clauses.len() - 1)
        });
        let Some(mut routing) = Self::generator_routing_hint(
            clause_inputs::routing_cursor(&clauses, arguments).map_err(|failure| failure.kind),
            span,
        )?
        else {
            return Ok(None);
        };
        let mut collected = Vec::new();
        let mut supplied = vec![None; parameters.len()];
        for argument in arguments {
            let (input, value, spread) = match argument {
                Arg::Positional(value) => (input_routing::Input::Positional, *value, false),
                Arg::Named(name, value) => (input_routing::Input::Named(name.name), *value, false),
                Arg::Expand(value) => (input_routing::Input::Positional, *value, true),
                _ => return Ok(None),
            };
            let Some(selection) = Self::generator_routing_hint(routing.select(&input), value.span)?
            else {
                return Ok(None);
            };
            if selection.collected {
                collected.push((value, spread));
                continue;
            }
            if spread {
                return Ok(None);
            }
            supplied[selection.parameter] = Some(value);
        }
        let binders = self.input_binders(&parameters);
        let mut completed = Vec::with_capacity(parameters.len());
        for (index, supplied) in supplied.into_iter().enumerate() {
            let declared = &self.normal_parameters[&owner][index].2;
            let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
            let bounded = nir::type_computations::charge_term(declared, &mut fuel);
            self.required_steps = fuel as u64;
            bounded.map_err(|e| error(span, e.to_string()))?;
            let declared = declared.clone();
            let domain =
                self.instantiate_generator_type(&declared, &binders[..index], &completed, span)?;
            if collector == Some(index) && supplied.is_none() {
                let Some(value) = self.generator_static_collection_hint(
                    &collected,
                    &domain,
                    depth + 1,
                    outer_bindings,
                    span,
                )?
                else {
                    return Ok(None);
                };
                completed.push(value);
                continue;
            }
            let (value, bindings) = match supplied {
                Some(value) => (value, outer_bindings),
                None => {
                    let hir::clause::ClauseParamKind::Optional(_, _, default) = clauses[index].kind
                    else {
                        return Ok(None);
                    };
                    (default, Some((parameters.as_slice(), completed.as_slice())))
                }
            };
            let hint = if domain == p(P::Type) {
                self.generator_static_type_hint(value, depth + 1, bindings)?
            } else {
                self.generator_static_value_hint(value, &domain, depth + 1, bindings)?
            };
            let Some(hint) = hint else { return Ok(None) };
            completed.push(hint);
        }
        // Form identity only. Never evaluate the head to obtain its body type.
        Ok(Some(Term::NormalForm {
            head: declaration(self.package, &self.package_identities, owner),
            sort: Sort::Type,
            arguments: completed,
        }))
    }

    // A common established type is only a hint. The ordinary checker still
    // validates selectors, exhaustiveness, patterns, guards and every branch.
    // Do not select a branch, coerce it, or invent types for unknown bodies.
    fn generator_branch_type_hint<'h>(
        &mut self,
        branches: impl IntoIterator<Item = &'h Expr<'h>>,
        depth: usize,
    ) -> Result<Option<Term>, Error> {
        let mut common = None;
        for branch in branches {
            let Some(ty) = self.generator_expression_type_hint(branch, depth)? else {
                return Ok(None);
            };
            if common.as_ref().is_some_and(|previous| previous != &ty) {
                return Ok(None);
            }
            common = Some(ty);
        }
        Ok(common)
    }
}
