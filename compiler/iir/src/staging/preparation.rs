//! Select the once-only preparation producers needed by staged call inputs.
use super::*;
use std::collections::BTreeMap;

pub struct Preparation {
    pub indices: BTreeSet<usize>,
    pub expression: Expr,
    bindings: Vec<(usize, LocalId, Term)>,
}

pub fn preparation(expr: &Expr, fuel: &mut usize) -> Result<Option<Preparation>, String> {
    preparation_with_layouts(&[], expr, fuel)
}

pub fn preparation_with_layouts<'layout>(
    heads: impl Into<Layouts<'layout>>,
    expr: &Expr,
    fuel: &mut usize,
) -> Result<Option<Preparation>, String> {
    let heads = heads.into();
    let Some((indices, bindings)) = nir::preparation::inputs_with_layouts(heads.heads, expr, fuel)?
    else {
        return Ok(None);
    };
    let K::CallPreparation { statements, .. } = &expr.kind else {
        unreachable!()
    };
    let mut values = Vec::new();
    let mut types = Vec::new();
    for (_, binding, ty) in &bindings {
        types.push(nir::copy_budget::clone_term(ty, fuel).map_err(|error| {
            format!(
                "preparation type copy budget exhausted: {}",
                crate::fmt_copy_budget(error)
            )
        })?);
        values.push(Expr {
            source: expr.source,
            ty: nir::copy_budget::clone_term(ty, fuel).map_err(|error| {
                format!(
                    "preparation type copy budget exhausted: {}",
                    crate::fmt_copy_budget(error)
                )
            })?,
            kind: K::Local(*binding),
        });
    }
    let ty = Term::Tuple(types);
    let result_ty = nir::copy_budget::clone_term(&ty, fuel).map_err(|error| {
        format!(
            "preparation type copy budget exhausted: {}",
            crate::fmt_copy_budget(error)
        )
    })?;
    let mut selected = Vec::new();
    for &index in &indices {
        selected.push(copy_expression(&statements[index], fuel)?);
    }
    let expression = Expr {
        source: expr.source,
        ty,
        kind: K::Block {
            statements: selected,
            result: Some(Box::new(Expr {
                source: expr.source,
                ty: result_ty,
                kind: K::Tuple(values),
            })),
        },
    };
    Ok(Some(Preparation {
        indices,
        expression,
        bindings,
    }))
}

impl Preparation {
    pub fn apply(self, expr: &mut Expr, completed: Expr, fuel: &mut usize) -> Result<(), String> {
        self.apply_with_layouts(&[], expr, completed, fuel)
    }

    pub fn apply_with_layouts<'layout>(
        self,
        heads: impl Into<Layouts<'layout>>,
        expr: &mut Expr,
        completed: Expr,
        fuel: &mut usize,
    ) -> Result<(), String> {
        let heads = heads.into();
        let K::CallPreparation {
            statements,
            result: Some(call),
        } = &mut expr.kind
        else {
            return Err("preparation changed before application".into());
        };
        if self.indices.iter().any(|index| *index >= statements.len()) {
            return Err("preparation statement index out of range".into());
        }
        if completed.ty != self.expression.ty {
            return Err("completed preparation type mismatch".into());
        }
        let K::Tuple(values) = completed.kind else {
            return Err("completed preparation must be a tuple".into());
        };
        if values.len() != self.bindings.len() {
            return Err("completed preparation arity mismatch".into());
        }
        let mut replacements = BTreeMap::new();
        let mut groups: BTreeMap<usize, Vec<Expr>> = BTreeMap::new();
        for ((index, binding, ty), value) in self.bindings.into_iter().zip(values) {
            if value.ty != ty {
                return Err("completed preparation binding type mismatch".into());
            }
            delivery_constant(heads, &value, fuel)?;
            replacements.insert(binding, copy_expression(&value, fuel)?);
            groups.entry(index).or_default().push(Expr {
                source: value.source,
                ty: Term::Primitive(Primitive::Void),
                kind: K::Let {
                    binding,
                    value: Box::new(value),
                },
            });
        }
        // No caller-owned IR changes until substitution and liveness complete.
        // Copy only the result call, not the enclosing preparation statements.
        let mut replacement_call = copy_expression(call, fuel)?;
        let K::Call {
            callee, arguments, ..
        } = &mut replacement_call.kind
        else {
            return Err("preparation call changed before application".into());
        };
        let Term::Function { parameters, .. } = callee.ty.callable_signature() else {
            return Err("preparation callee is not callable".into());
        };
        for argument in arguments {
            let parameter = parameters
                .get(argument.parameter)
                .ok_or("preparation argument index out of range")?;
            if parameter.sort != Sort::Runtime && !argument.is_default {
                argument.value =
                    prepare_input_with_layouts(heads, &argument.value, &replacements, fuel)?;
            }
        }
        // Completed inputs needed only for instance selection must not leave
        // Type/Integer-only bindings in runtime storage. Reconstruct only data
        // still referenced by the runtime preparation and result call.
        let mut live = nir::preparation::references(&replacement_call, fuel)?;
        for (index, statement) in statements.iter().enumerate() {
            if !self.indices.contains(&index) {
                live.extend(nir::preparation::references(statement, fuel)?);
            }
        }
        for group in groups.values_mut() {
            group.retain(|expr| matches!(&expr.kind,K::Let {binding,..} if live.contains(binding)));
        }
        let mut result = Vec::new();
        for (index, statement) in std::mem::take(statements).into_iter().enumerate() {
            if self.indices.contains(&index) {
                result.extend(groups.remove(&index).unwrap_or_default());
            } else {
                result.push(statement);
            }
        }
        *statements = result;
        **call = replacement_call;
        Ok(())
    }
}

fn copy_expression(expression: &Expr, fuel: &mut usize) -> Result<Expr, String> {
    let mut remaining = *fuel as u64;
    let copied = nir::copy_budget::charge_expression(expression, &mut remaining);
    *fuel = usize::try_from(remaining).unwrap_or(usize::MAX);
    copied.map_err(|error| {
        format!(
            "preparation expression copy budget exhausted: {}",
            crate::fmt_copy_budget(error)
        )
    })?;
    Ok(expression.clone())
}

// Delivery can include function identity without requiring a symbolic Term for
// the whole aggregate. Inspect every field; executable expressions are never
// accepted as if required invocation had already completed them.
fn delivery_constant<'layout>(
    heads: impl Into<Layouts<'layout>>,
    value: &Expr,
    fuel: &mut usize,
) -> Result<(), String> {
    delivery_constant_with_locals(heads.into(), value, &BTreeSet::new(), fuel, 0)
}

fn delivery_constant_with_locals<'layout>(
    heads: Layouts<'layout>,
    value: &Expr,
    locals: &BTreeSet<LocalId>,
    fuel: &mut usize,
    depth: usize,
) -> Result<(), String> {
    if depth >= 128 {
        return Err("staged constant depth exceeded".into());
    }
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        charge(fuel, 1)?;
        match &value.kind {
            K::Local(id) if locals.contains(id) => {}
            K::Block { .. } | K::Closure { .. } => {
                super::closures::validate_closed_closure_delivery(
                    heads,
                    value,
                    locals,
                    fuel,
                    depth,
                    &mut delivery_constant_with_locals,
                )?;
            }
            K::Call { .. } if super::closures::unwrap_initializer_closure_call(value).is_some() => {
                super::closures::validate_closed_closure_delivery(
                    heads,
                    value,
                    locals,
                    fuel,
                    depth,
                    &mut delivery_constant_with_locals,
                )?;
            }
            K::Function(_) | K::FunctionInstance { .. } | K::TraitMethod { .. }
                if matches!(value.ty.callable_signature(), Term::Function { .. }) =>
            {
                crate::completed_type(&value.ty, &BTreeSet::new(), fuel)?;
                if let K::FunctionInstance { arguments, .. } = &value.kind {
                    for argument in arguments {
                        crate::completed_type(argument, &BTreeSet::new(), fuel)?;
                    }
                }
                if let K::TraitMethod {
                    subject,
                    interface_arguments,
                    method_arguments,
                    ..
                } = &value.kind
                {
                    // The origin is fixed by elaboration. Validate all parts of
                    // its instance without redoing member lookup or erasing the
                    // interface/implementation selection at delivery.
                    crate::completed_type(subject, &BTreeSet::new(), fuel)?;
                    for argument in interface_arguments.iter().chain(method_arguments) {
                        crate::completed_type(argument, &BTreeSet::new(), fuel)?;
                    }
                }
            }
            K::Tuple(fields) => {
                let types = if let Term::Tuple(types) = &value.ty {
                    types.as_slice()
                } else {
                    charge(fuel, heads.len())?;
                    heads
                        .iter()
                        .find_map(|head| head.tuple_elements(&value.ty))
                        .ok_or("completed tuple delivery requires trusted Tuple metadata")?
                };
                if fields.len() != types.len() {
                    return Err("completed tuple delivery arity mismatch".into());
                }
                for (field, ty) in fields.iter().zip(types) {
                    if field.ty != *ty {
                        return Err("completed tuple delivery field type mismatch".into());
                    }
                    pending.push(field);
                }
            }
            K::Record {
                declaration,
                fields,
            }
            | K::Variant {
                declaration,
                fields,
                ..
            } => {
                let Term::Nominal {
                    declaration: expected,
                    ..
                } = &value.ty
                else {
                    return Err("completed nominal delivery requires a nominal type".into());
                };
                if declaration != expected {
                    return Err("completed nominal delivery identity mismatch".into());
                }
                // Nominal layouts are checked when invocation values are
                // materialized. Preserve the same identity boundary as
                // nominal_constant, but recursively validate delivery fields
                // without forcing their function identities into Term values.
                nir::type_computations::charge_term(&value.ty, fuel).map_err(|e| e.to_string())?;
                if let K::Variant { index, .. } = &value.kind {
                    u32::try_from(*index)
                        .map_err(|_| "enum variant index exceeds frozen representation")?;
                }
                pending.extend(fields);
            }
            K::AnonymousRecord { fields } => {
                let Term::Record(types) = &value.ty else {
                    return Err("completed record delivery requires a record type".into());
                };
                if fields.len() != types.len() {
                    return Err("completed record delivery arity mismatch".into());
                }
                let mut names = BTreeSet::new();
                for (field, (name, ty)) in fields.iter().zip(types) {
                    charge(fuel, name.len())?;
                    if !names.insert(name) || field.ty != *ty {
                        return Err("completed record delivery field mismatch".into());
                    }
                    pending.push(field);
                }
            }
            K::OptionalAbsent => {
                crate::completed_type(&value.ty, &BTreeSet::new(), fuel)?;
            }
            K::OptionalPresent(inner) | K::NewtypeConvert(inner) => {
                crate::completed_type(&value.ty, &BTreeSet::new(), fuel)?;
                pending.push(inner);
            }
            _ => {
                constant(heads, value, fuel, 0)?;
            }
        }
    }
    Ok(())
}

// Snapshot the declaration-frame locals this default can actually reference.
pub(super) fn captured_slots(
    input: &Expr,
    prepared: &BTreeMap<LocalId, Expr>,
    fuel: &mut usize,
) -> Result<Vec<(LocalId, Expr)>, String> {
    if prepared.is_empty() {
        return Ok(Vec::new());
    }
    let mut bindings = Vec::new();
    for id in nir::free_bindings::collect(input, fuel)? {
        if let Some(value) = prepared.get(&id) {
            bindings.push((id, copy_expression(value, fuel)?));
        }
    }
    Ok(bindings)
}

pub(super) fn evaluate_default<C>(
    mut input: Expr,
    prepared: &mut BTreeMap<LocalId, Expr>,
    fuel: &mut usize,
    context: &mut C,
    layouts: impl Fn(&C) -> Layouts<'_>,
    mut evaluate: impl FnMut(&mut C, &Expr, &mut usize) -> Result<Expr, String>,
) -> Result<Expr, String> {
    let heads = layouts(context);
    let access = nir::free_bindings::access(&input, |id| prepared.contains_key(&id), fuel)?;
    if access.writable.is_empty() {
        if !access.readonly.is_empty() {
            prepare_local_input_in_place(heads, &mut input, prepared, fuel, 0)?;
        }
        let value = evaluate(context, &input, fuel)?;
        if value.ty != input.ty {
            return Err("staged evaluator result type mismatch".into());
        }
        return Ok(value);
    }
    // Bind mutable storage around both the producer and its trailing reads.
    // Each default runs once. Only its result becomes a body argument.
    let source = input.source;
    let mut fields = vec![input];
    fields.extend(access.writable.iter().map(|id| Expr {
        source,
        ty: prepared[id].ty.clone(),
        kind: K::Local(*id),
    }));
    let types: Vec<_> = fields.iter().map(|v| v.ty.clone()).collect();
    let mut packet = Expr {
        source,
        ty: Term::Tuple(types),
        kind: K::Tuple(fields),
    };
    let mut bindings = Vec::new();
    for id in access.readonly.union(&access.writable) {
        bindings.push((*id, copy_expression(&prepared[id], fuel)?));
    }
    wrap(heads, &mut packet, &bindings, fuel)?;
    let completed = evaluate(context, &packet, fuel)?;
    if completed.ty != packet.ty {
        return Err("staged default frame result type mismatch".into());
    }
    let (K::Tuple(fields), Term::Tuple(types)) = (completed.kind, packet.ty) else {
        return Err("staged default frame requires completed slot values".into());
    };
    if fields.len() != types.len() || fields.iter().zip(types).any(|(value, ty)| value.ty != ty) {
        return Err("invalid staged default frame outputs".into());
    }
    let mut fields = fields.into_iter();
    let result = fields.next().ok_or("missing staged default result value")?;
    for (id, value) in access.writable.into_iter().zip(fields) {
        constant(layouts(context), &value, fuel, 0)?;
        prepared.insert(id, value);
    }
    Ok(result)
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    fn value(kind: K, ty: Term) -> Expr {
        Expr {
            kind,
            ty,
            source: nir::program::SourceRange { start: 0, end: 1 },
        }
    }

    #[test]
    fn aggregate_delivery_rejects_forged_fields_calls_and_missing_layouts() {
        let boolean = Term::Primitive(Primitive::Bool);
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(boolean.clone()),
        };
        let identity = value(
            K::Function(nir::DeclarationId {
                package: 1,
                local: 1,
            }),
            signature.clone(),
        );
        let tuple_type = Term::Tuple(vec![signature.clone()]);
        let tuple = value(K::Tuple(vec![identity.clone()]), tuple_type.clone());
        let record_type = Term::Record(vec![("callback".into(), tuple_type.clone())]);
        let record = value(
            K::AnonymousRecord {
                fields: vec![tuple.clone()],
            },
            record_type,
        );
        delivery_constant(&[], &record, &mut 1000).unwrap();
        assert!(delivery_constant(&[], &record, &mut 0).is_err());
        let mut wrong = tuple.clone();
        let K::Tuple(fields) = &mut wrong.kind else {
            unreachable!()
        };
        fields[0].ty = boolean.clone();
        assert!(delivery_constant(&[], &wrong, &mut 1000).is_err());
        let unevaluated = value(
            K::Call {
                callee: Box::new(identity),
                arguments: vec![],
                parameter_bindings: vec![],
                env_arguments: vec![],
            },
            signature.clone(),
        );
        let unfinished = value(K::Tuple(vec![unevaluated]), tuple_type.clone());
        assert!(delivery_constant(&[], &unfinished, &mut 1000).is_err());
        let duplicates = value(
            K::AnonymousRecord {
                fields: vec![tuple.clone(), tuple.clone()],
            },
            Term::Record(vec![
                ("same".into(), tuple_type.clone()),
                ("same".into(), tuple_type),
            ]),
        );
        assert!(delivery_constant(&[], &duplicates, &mut 1000).is_err());
        let mut opaque = tuple;
        opaque.ty = boolean;
        assert!(delivery_constant(&[], &opaque, &mut 1000).is_err());
    }

    #[test]
    fn nominal_delivery_rejects_mismatched_identity_and_unevaluated_fields() {
        let declaration = nir::DeclarationId {
            package: 1,
            local: 10,
        };
        let ty = Term::Nominal {
            declaration,
            arguments: vec![],
        };
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(Term::Primitive(Primitive::Bool)),
        };
        let callback = value(
            K::Function(nir::DeclarationId {
                package: 1,
                local: 11,
            }),
            signature.clone(),
        );
        let valid = value(
            K::Record {
                declaration,
                fields: vec![callback.clone()],
            },
            ty.clone(),
        );
        delivery_constant(&[], &valid, &mut 1000).unwrap();
        let wrong = value(
            K::Record {
                declaration: nir::DeclarationId {
                    package: 1,
                    local: 12,
                },
                fields: vec![callback.clone()],
            },
            ty.clone(),
        );
        assert!(delivery_constant(&[], &wrong, &mut 1000).is_err());
        let pending = value(
            K::Call {
                callee: Box::new(callback),
                arguments: vec![],
                parameter_bindings: vec![],
                env_arguments: vec![],
            },
            signature,
        );
        let wrong = value(
            K::Variant {
                declaration,
                index: 0,
                fields: vec![pending],
            },
            ty,
        );
        assert!(delivery_constant(&[], &wrong, &mut 1000).is_err());
    }

    #[test]
    fn trait_method_delivery_requires_completed_instance_types() {
        let id = nir::DeclarationId {
            package: 1,
            local: 1,
        };
        let boolean = Term::Primitive(Primitive::Bool);
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(boolean.clone()),
        };
        let method = value(
            K::TraitMethod {
                interface: id,
                member: id,
                subject: boolean.clone(),
                interface_arguments: vec![boolean.clone()],
                method_arguments: vec![boolean.clone()],
            },
            signature,
        );
        delivery_constant(&[], &method, &mut 1000).unwrap();
        for component in 0..3 {
            let mut invalid = method.clone();
            let K::TraitMethod {
                subject,
                interface_arguments,
                method_arguments,
                ..
            } = &mut invalid.kind
            else {
                unreachable!()
            };
            let pending = Term::Bound {
                depth: 0,
                index: 0,
                sort: Sort::Type,
            };
            match component {
                0 => *subject = pending,
                1 => interface_arguments[0] = pending,
                _ => method_arguments[0] = pending,
            }
            assert!(delivery_constant(&[], &invalid, &mut 1000).is_err());
        }
    }

    #[test]
    fn closed_capturing_closure_delivery_validates_captures_and_rejects_leaks() {
        use std::sync::Arc;
        let bool_ty = Term::Primitive(Primitive::Bool);
        let sig = Term::Function {
            parameters: vec![],
            result: Box::new(bool_ty.clone()),
        };
        let closure_ty = Term::Closure {
            environment: vec![bool_ty.clone()],
            signature: Box::new(sig),
        };
        let cap_id = LocalId { owner: 3, index: 0 };
        let body = Arc::new(value(K::Local(cap_id), bool_ty.clone()));
        let capture = nir::program::Capture {
            binding: cap_id,
            ty: bool_ty.clone(),
            value: None,
        };
        let closed = value(
            K::Block {
                statements: vec![value(
                    K::Let {
                        binding: cap_id,
                        value: Box::new(value(K::Literal(Literal::Bool(true)), bool_ty.clone())),
                    },
                    Term::Primitive(Primitive::Void),
                )],
                result: Some(Box::new(value(
                    K::Closure {
                        captures: vec![capture.clone()],
                        parameters: vec![],
                        body: body.clone(),
                    },
                    closure_ty.clone(),
                ))),
            },
            closure_ty.clone(),
        );
        delivery_constant(&[], &closed, &mut 1000).unwrap();

        let leaking = value(
            K::Closure {
                captures: vec![capture],
                parameters: vec![],
                body,
            },
            closure_ty,
        );
        assert!(delivery_constant(&[], &leaking, &mut 1000).is_err());
    }
}
