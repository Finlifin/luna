//! Value references, dereferencing and assignment.
use super::*;

impl Checker<'_, '_> {
    pub(in crate::program) fn pointer_targets_packed_field(&self, expr: &n::Expr) -> bool {
        let mut cursor = expr;
        loop {
            match &cursor.kind {
                K::AddressOf(place) => cursor = place,
                K::Field {
                    value, declaration, ..
                }
                | K::PointerField {
                    pointer: value,
                    declaration,
                    ..
                } => {
                    if self
                        .structs
                        .get(declaration)
                        .is_some_and(|def| def.packed.is_packed())
                    {
                        return true;
                    }
                    cursor = value;
                }
                K::AnonymousField { value, .. }
                | K::PointerAnonymousField { pointer: value, .. } => {
                    cursor = value;
                }
                _ => return false,
            }
        }
    }

    pub(in crate::program) fn try_const_address(
        &mut self,
        inner: &Expr<'_>,
        ref_span: Span,
        expected: Option<&Term>,
    ) -> Result<Option<n::Expr>, Error> {
        if !self.runtime_value_context() {
            return Ok(None);
        }
        let (owner, value) = match inner.kind {
            H::ResolvedDef { def_id, .. } => {
                let Some(owner) = self.package.definition_owner(def_id) else {
                    return Ok(None);
                };
                if !self
                    .package
                    .item(owner)
                    .is_some_and(|item| matches!(item.kind, ItemKind::Const(..)))
                    || self.is_build_context(owner)
                {
                    return Ok(None);
                }
                (owner, self.splice_constant(inner, owner, None)?)
            }
            H::Projection(..) => {
                let Some(owner) = self.projected_constant_owner(inner)? else {
                    return Ok(None);
                };
                if self.is_build_context(owner) {
                    return Ok(None);
                }
                (owner, self.expr(inner, None)?)
            }
            _ => return Ok(None),
        };
        let mut work = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let before = work;
        let free = nir::free_bindings::collect(&value, &mut work);
        self.required_steps = self.required_steps.saturating_sub((before - work) as u64);
        let free = free.map_err(|reason| error(ref_span, reason.to_string()))?;
        if !free.is_empty() {
            return Err(error(
                ref_span,
                "cannot take the address of a constant expression with local dependencies",
            ));
        }
        let decl = declaration(self.package, &self.package_identities, owner);
        let result = n::Expr {
            ty: Term::Pointer(Box::new(value.ty.clone())),
            source: source(ref_span),
            kind: K::ConstAddress {
                declaration: decl,
                value: Box::new(value),
            },
        };
        if let Some(message) = n::pointer_operation_error_in(&result, self.target) {
            return Err(error(ref_span, message));
        }
        if let Some(expected) = expected {
            self.require(&result.ty, expected, ref_span)?;
        }
        Ok(Some(result))
    }

    #[inline(never)]
    pub(super) fn places_value_expression(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        stacker::maybe_grow(512 * 1024, 4 * 1024 * 1024, || {
            self.places_value_expression_inner(expr, expected, partial)
        })
    }

    fn places_value_expression_inner(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        _partial: Option<&crate::calls::CallableContext>,
    ) -> Result<n::Expr, Error> {
        let (ty, kind) = match &expr.kind {
            H::Ref(inner) => {
                self.require_runtime_pointer_context(expr.span, "reference (`.ref`)")?;
                if self.checking_code_generator {
                    self.forget_generator_schema_evidence(expr.span)?;
                }
                let base_pointer = if let Some(pointer) = self.dereferenced_place_for_ref(inner)? {
                    if self.pointer_targets_packed_field(&pointer) {
                        return Err(error(
                            expr.span,
                            "cannot take an aligned pointer to a field of a packed struct",
                        ));
                    }
                    pointer
                } else if let Some(const_address) =
                    self.try_const_address(inner, expr.span, expected)?
                {
                    const_address
                } else {
                    let place = self.expr(inner, None)?;
                    let result = n::Expr {
                        ty: Term::Pointer(Box::new(place.ty.clone())),
                        source: source(expr.span),
                        kind: K::AddressOf(Box::new(place)),
                    };
                    if self.pointer_targets_packed_field(&result) {
                        return Err(error(
                            expr.span,
                            "cannot take an aligned pointer to a field of a packed struct",
                        ));
                    }
                    if let Some(message) = n::pointer_operation_error_in(&result, self.target) {
                        return Err(error(expr.span, message));
                    }
                    result
                };
                if let Some(Term::Pointer(target_inner)) = expected
                    && let Term::Pointer(base_inner) = &base_pointer.ty
                    && self.require(base_inner, target_inner, expr.span).is_err()
                    && let Some(ref_step) = self.query_reference_step(base_inner, expr.span)?
                {
                    self.require(&ref_step.target, target_inner, expr.span)?;
                    let adapted = self.emit_reference_call(expr, base_pointer, &ref_step)?;
                    if let Some(expected) = expected {
                        self.require(&adapted.ty, expected, expr.span)?;
                    }
                    return Ok(adapted);
                }
                if let Some(expected) = expected {
                    self.require(&base_pointer.ty, expected, expr.span)?;
                }
                return Ok(base_pointer);
            }
            H::Deref(inner) => {
                self.require_runtime_pointer_context(expr.span, "dereference (`.*`)")?;
                let prev_allow = std::mem::replace(&mut self.allow_packed_pointer_projection, true);
                let operand = self.expr(inner, None);
                self.allow_packed_pointer_projection = prev_allow;
                let operand = operand?;
                if let Term::Pointer(ty) = &operand.ty {
                    if self.in_spec_context == 0
                        && !self.intrinsic_pointer_input(ty)
                        && !self.copy_read_input(ty, expr.span)
                    {
                        return Err(error(
                            expr.span,
                            "pointer reads of non-intrinsic values require Copy evidence or a memory transfer contract; this read is not yet supported",
                        ));
                    }
                    ((**ty).clone(), K::ReadPointer(Box::new(operand)))
                } else if let Some(step) = self.query_deref_step(&operand.ty, false, expr.span)? {
                    let addr = self.ensure_address_of_value(operand, inner.span)?;
                    let target_ptr = self.emit_deref_call(expr, addr, &step)?;
                    let read = self.emit_place_read_with_copy_check(
                        target_ptr,
                        expr.span,
                        "cannot move non-Copy target out of `Deref`",
                    )?;
                    (read.ty, read.kind)
                } else {
                    return Err(error(
                        expr.span,
                        "dereference requires a pointer or `Deref` implementation",
                    ));
                }
            }
            H::AssignOp(op, target, value) => {
                return self.compound_assignment(expr, op, target, value, expected);
            }
            H::Assign(target, value) => {
                if let Some(mut pointer) = self.dereferenced_place_for_write(target)? {
                    if is_never(&pointer.ty) {
                        if let Some(expected) = expected {
                            self.require_expression(&pointer.ty, expected, expr.span)?;
                        }
                        return Ok(pointer);
                    }
                    let Term::Pointer(ty) = &pointer.ty else {
                        return Err(error(target.span, "pointer assignment requires a pointer"));
                    };
                    if !self.intrinsic_pointer_input(ty) && !self.copy_read_input(ty, expr.span) {
                        return Err(error(
                            target.span,
                            "non-Copy pointer writes require memory transfer contracts",
                        ));
                    }
                    let value = self.expr(value, Some(ty))?;
                    // Expected-type checking has established equality with the
                    // stored type. Express that identity view on the pointer so
                    // the operation keeps matching operand annotations.
                    let ty = if is_never(&value.ty) {
                        p(P::Never)
                    } else {
                        pointer.ty = Term::Pointer(Box::new(value.ty.clone()));
                        p(P::Void)
                    };
                    if let Some(expected) = expected {
                        self.require_expression(&ty, expected, expr.span)?;
                    }
                    return Ok(n::Expr {
                        ty,
                        source: source(expr.span),
                        kind: K::WritePointer {
                            pointer: Box::new(pointer),
                            value: Box::new(value),
                        },
                    });
                }

                let mut storage = *target;
                let mut selections = Vec::new();
                let mut bit_base_pointer = None;
                while let H::Index(base, args) = &storage.kind {
                    let [hir::common::Arg::Positional(index)] = args else {
                        return Err(error(target.span, "assignment requires a writable place"));
                    };
                    selections.push(*index);
                    storage = base;
                    if matches!(storage.kind, H::TakeBitVec(_)) {
                        break;
                    }
                    if let Some(ptr) = self.dereferenced_place_for_write(storage)? {
                        bit_base_pointer = Some(ptr);
                        break;
                    }
                }
                selections.reverse();
                let take_bits = if let H::TakeBitVec(base) = &storage.kind {
                    storage = base;
                    true
                } else {
                    false
                };
                let bit_assignment = take_bits || !selections.is_empty();
                if bit_assignment {
                    let resolved_ptr = if let Some(ptr) = bit_base_pointer {
                        Some(ptr)
                    } else {
                        self.dereferenced_place_for_write(storage)?
                    };
                    if let Some(mut pointer) = resolved_ptr {
                        if is_never(&pointer.ty) {
                            if let Some(expected) = expected {
                                self.require_expression(&pointer.ty, expected, expr.span)?;
                            }
                            return Ok(pointer);
                        }
                        let Term::Pointer(ty) = &pointer.ty else {
                            unreachable!()
                        };
                        let storage_type = self.structural_type(ty, target.span)?;
                        let width = self.bit_writeback_storage_width(
                            &storage_type,
                            take_bits,
                            target.span,
                        )?;
                        pointer.ty = Term::Pointer(Box::new(storage_type));
                        return self.bit_pointer_writeback(
                            expr,
                            pointer,
                            width,
                            &selections,
                            value,
                            expected,
                        );
                    }
                }
                let mut base = storage;
                let mut fields = Vec::new();
                while let H::Projection(inner, name) = &base.kind {
                    fields.push(*name);
                    base = inner;
                }
                fields.reverse();
                let binding = match base.kind {
                    H::ResolvedLocal(_, id) | H::ResolvedFnParam(_, id) => local(id),
                    H::SelfValue => {
                        let Some(
                            ItemKind::Fn(sig, _)
                            | ItemKind::Case(sig, _)
                            | ItemKind::FnDeclaration(sig),
                        ) = self.package.item(base.hir_id.owner).map(|item| &item.kind)
                        else {
                            return Err(error(base.span, "self requires a method receiver"));
                        };
                        let param = sig
                            .params
                            .first()
                            .filter(|p| matches!(p.ty.kind, TyParamKind::Itself { .. }))
                            .ok_or_else(|| error(base.span, "self requires a method receiver"))?;
                        local(param.hir_id)
                    }
                    H::TacticParameter(index) => local(self.tactic_parameter(base, index)?),
                    _ => {
                        return Err(error(
                            target.span,
                            "assignment place elaboration is not implemented for this target",
                        ));
                    }
                };
                if fields.is_empty() && self.immutable.contains(&binding) {
                    return Err(error(
                        target.span,
                        "cannot reassign a let binding; use var for whole-value assignment",
                    ));
                }
                if self
                    .captures
                    .iter()
                    .any(|frame| frame.outer.contains(&binding))
                {
                    // Assignment-only use still captures the old slot: replacing
                    // it must retire the value held by this closure environment.
                    let ty = self.locals[&binding].clone();
                    for frame in &mut self.captures {
                        if frame.outer.contains(&binding)
                            && !frame
                                .values
                                .iter()
                                .any(|capture| capture.binding == binding)
                        {
                            frame.values.push(n::Capture {
                                binding,
                                ty: ty.clone(),
                                value: None,
                            });
                        }
                    }
                }
                let mut ty =
                    self.locals.get(&binding).cloned().ok_or_else(|| {
                        error(target.span, "assignment target is outside its scope")
                    })?;
                let mut path = Vec::new();
                for field in fields {
                    let shape = self.structural_type(&ty, field.span)?;
                    self.ensure_nominal_type(&shape, field.span)?;
                    if let Term::Record(fields) = &shape {
                        let index = fields
                            .iter()
                            .position(|(name, _)| name == field.name.as_str())
                            .ok_or_else(|| {
                                error(field.span, format!("unknown record field {}", field.name))
                            })?;
                        path.push((n::FieldOwner::Anonymous, index));
                        ty = fields[index].1.clone();
                        continue;
                    }
                    let Term::Nominal {
                        declaration,
                        arguments,
                    } = &shape
                    else {
                        return Err(error(
                            field.span,
                            "field assignment requires a struct place",
                        ));
                    };
                    let def = self
                        .structs
                        .get(declaration)
                        .ok_or_else(|| error(field.span, "missing struct descriptor"))?;
                    let index = def
                        .fields
                        .iter()
                        .position(|(name, _)| name == field.name.as_str())
                        .ok_or_else(|| {
                            error(field.span, format!("unknown struct field {}", field.name))
                        })?;
                    path.push((n::FieldOwner::Nominal(*declaration), index));
                    ty = self.instantiate_declaration_type(
                        &def.fields[index].1,
                        &def.type_parameters,
                        &def.parameter_types,
                        arguments,
                        field.span,
                    )?;
                }
                let version = self.local_write_versions.entry(binding).or_insert(0);
                *version = version.saturating_add(1);
                if bit_assignment {
                    let storage_type = self.structural_type(&ty, target.span)?;
                    let width =
                        self.bit_writeback_storage_width(&storage_type, take_bits, target.span)?;
                    return self.bit_writeback(
                        expr,
                        n::Place {
                            root: binding,
                            fields: path,
                        },
                        storage_type,
                        width,
                        &selections,
                        value,
                        expected,
                    );
                }
                let value = self.expr(value, Some(&ty))?;
                let result = if is_never(&value.ty) {
                    p(P::Never)
                } else {
                    p(P::Void)
                };
                (
                    result,
                    K::Assign {
                        place: n::Place {
                            root: binding,
                            fields: path,
                        },
                        value: Box::new(value),
                    },
                )
            }
            _ => unreachable!("value expression category was checked by the dispatcher"),
        };
        self.finish_value_expression(expr, expected, ty, kind)
    }
}
