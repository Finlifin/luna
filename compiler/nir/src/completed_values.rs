//! Closed value reconstruction, not arbitrary initialization programs. Closure
//! bodies are immutable checked code; only their capture initializers execute
//! during reconstruction. Ordinary typing/phase checks still apply to that code.
use crate::normal_forms::NominalValueDeclaration;
use crate::program::{Expr, ExprKind as K, Literal, LocalId};
use crate::{Primitive, Term, value_admission::Error};
use std::collections::BTreeMap;

fn charge(fuel: &mut usize, amount: usize) -> Result<(), Error> {
    *fuel = fuel.checked_sub(amount).ok_or(Error::Budget)?;
    Ok(())
}

fn ty(ty: &Term, fuel: &mut usize) -> Result<(), Error> {
    let mut pending = vec![(ty, 0)];
    while let Some((ty, depth)) = pending.pop() {
        if depth >= 64 {
            return Err(Error::Budget);
        }
        charge(fuel, 1)?;
        let width = match ty {
            Term::MethodValue(method) => 1usize
                .saturating_add(method.interface.arguments.len())
                .saturating_add(method.method_arguments.len()),
            Term::ErrorResult { errors, .. } => errors.len().saturating_add(1),
            Term::DeferredErrorResult { .. } => 2,
            Term::FieldType { .. } => 2,
            Term::VariantFieldType { .. } => 3,
            Term::TupleAppend { .. } => 2,
            Term::Computation { effects, .. } => {
                charge(fuel, effects.len())?;
                effects.iter().fold(1usize, |width, operation| {
                    width.saturating_add(operation.arguments.len())
                })
            }
            Term::AssociatedType { arguments, .. } => arguments.len().saturating_add(1),
            Term::AssociatedValue(proj) => proj.arguments.len().saturating_add(1),
            Term::CodeExpr(code) => code.context.len().saturating_add(1),
            Term::CodePattern(code) => code.context.len().saturating_add(1),
            Term::AssociatedTypeCall(call) => call
                .arguments
                .len()
                .saturating_add(call.call_arguments.len())
                .saturating_add(1),
            Term::ComptimeCall(call) => call
                .type_arguments
                .len()
                .saturating_add(call.arguments.len())
                .saturating_add(1),
            Term::ClosureValue {
                ty: _, captures, ..
            } => captures.len().saturating_add(1),
            Term::Nominal { arguments, .. }
            | Term::TraitObject { arguments, .. }
            | Term::ClosureSnapshot { arguments, .. }
            | Term::FunctionValue { arguments, .. }
            | Term::NormalForm { arguments, .. }
            | Term::Tuple(arguments)
            | Term::ClosureContextValue(arguments)
            | Term::TupleValue(arguments) => arguments.len(),
            Term::ContextualClosure { .. } => 2,
            Term::Closure { environment, .. } => environment.len().saturating_add(1),
            Term::Function { parameters, .. } => parameters.len().saturating_add(1),
            Term::OptionalValue { value, .. } => 1 + usize::from(value.is_some()),
            Term::ErrorValue { .. } => 3,
            Term::ListConcat { parts: fields, .. } | Term::NominalValue { fields, .. } => {
                fields.len().saturating_add(1)
            }
            Term::Record(fields) | Term::RecordValue(fields) => fields.len(),
            Term::Optional(_)
            | Term::Pointer(_)
            | Term::Lift(_)
            | Term::ComptimeFunction(_)
            | Term::NormalFormFunction(..)
            | Term::UnsafeFunction(_)
            | Term::PureFunction(_) => 1,
            _ => 0,
        };
        charge(fuel, width)?;
        let mut children = Vec::new();
        match ty {
            Term::MethodValue(method) => children.extend(method.terms()),
            Term::ErrorResult { errors, result } => {
                children.push(result.as_ref());
                children.extend(errors);
            }
            Term::DeferredErrorResult { errors, result } => {
                children.push(errors.as_ref());
                children.push(result.as_ref());
            }
            Term::FieldType { subject, field } => {
                children.push(subject.as_ref());
                children.push(field.as_ref());
            }
            Term::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                children.push(subject.as_ref());
                children.push(variant.as_ref());
                children.push(field.as_ref());
            }
            Term::TupleAppend { tuple, element } => {
                children.push(tuple.as_ref());
                children.push(element.as_ref());
            }
            Term::Computation { effects, result } => {
                children.push(result.as_ref());
                for operation in effects {
                    children.extend(&operation.arguments);
                }
            }
            Term::AssociatedType {
                subject, arguments, ..
            } => {
                children.push(subject.as_ref());
                children.extend(arguments);
            }
            Term::AssociatedValue(proj) => {
                children.push(&proj.subject);
                children.extend(&proj.arguments);
            }
            Term::CodeExpr(code) => {
                children.push(&code.result);
                children.extend(code.context.iter().map(|(_, ty)| ty));
            }
            Term::CodePattern(code) => {
                children.push(&code.subject);
                children.extend(code.context.iter().map(|(_, ty)| ty));
            }
            Term::AssociatedTypeCall(call) => {
                children.push(&call.subject);
                children.extend(&call.arguments);
                children.extend(&call.call_arguments);
            }
            Term::ComptimeCall(call) => {
                children.push(&call.ty);
                children.extend(&call.type_arguments);
                children.extend(&call.arguments);
            }
            Term::ClosureValue {
                ty: inner,
                captures,
                ..
            } => {
                children.push(inner);
                children.extend(captures);
            }
            Term::Nominal { arguments, .. }
            | Term::TraitObject { arguments, .. }
            | Term::ClosureSnapshot { arguments, .. }
            | Term::FunctionValue { arguments, .. }
            | Term::NormalForm { arguments, .. }
            | Term::Tuple(arguments)
            | Term::ClosureContextValue(arguments)
            | Term::TupleValue(arguments) => children.extend(arguments),
            Term::ContextualClosure { context, signature } => {
                children.push(context);
                children.push(signature);
            }
            Term::Closure {
                environment,
                signature,
            } => {
                children.extend(environment);
                children.push(signature);
            }
            Term::Optional(inner)
            | Term::Pointer(inner)
            | Term::Lift(inner)
            | Term::ComptimeFunction(inner)
            | Term::NormalFormFunction(inner, _)
            | Term::UnsafeFunction(inner)
            | Term::PureFunction(inner) => children.push(inner),
            Term::Function { parameters, result } => {
                children.extend(parameters.iter().map(|p| &p.ty));
                children.push(result);
            }
            Term::OptionalValue { ty, value } => {
                children.push(ty);
                if let Some(value) = value {
                    children.push(value);
                }
            }

            Term::ErrorValue { ty, label, value } => {
                children.push(ty);
                if let Some(label) = label {
                    children.push(label);
                }
                children.push(value);
            }
            Term::ListConcat { ty, parts: fields } | Term::NominalValue { ty, fields, .. } => {
                children.push(ty);
                children.extend(fields);
            }
            Term::Record(fields) | Term::RecordValue(fields) => {
                for (name, field) in fields {
                    charge(fuel, name.len())?;
                    children.push(field);
                }
            }
            Term::String(value) | Term::Symbol(value) => charge(fuel, value.len())?,
            Term::Integer(value) => charge(fuel, value.bit_len().div_ceil(32))?,
            Term::Float(value) => charge(
                fuel,
                value
                    .digits()
                    .len()
                    .saturating_add(value.exponent().bit_len().div_ceil(32)),
            )?,
            Term::BitVec(value) => charge(fuel, value.words().len())?,
            _ => {}
        }
        pending.extend(children.into_iter().map(|t| (t, depth + 1)));
    }
    Ok(())
}

fn literal_payload(literal: &Literal, fuel: &mut usize) -> Result<(), Error> {
    use comptime_runtime::{Budget, Error, Integer};
    let mut budget = Budget {
        steps: *fuel,
        max_limbs: *fuel,
    };
    let checked = match literal {
        Literal::Integer(spelling) => {
            Integer::parse_literal(spelling.strip_prefix('-').unwrap_or(spelling), &mut budget)
                .map(|_| ())
        }
        Literal::Float(spelling) => {
            comptime_runtime::decimal::DecimalValue::parse_literal(spelling, &mut budget)
                .map(|_| ())
        }
        Literal::BitVec { width, words } => {
            comptime_runtime::bitvec::BitVec::from_words(*width, words, &mut budget)
                .map(|_| ())
                .map_err(|error| match error {
                    comptime_runtime::bitvec::Error::Resource(error) => error,
                    _ => Error::InvalidLiteral,
                })
        }
        _ => return Ok(()),
    };
    // Failed parsing consumes work too; never reset the caller's budget.
    *fuel = budget.steps;
    checked.map_err(|error| match error {
        Error::BudgetExhausted | Error::SizeLimit => crate::value_admission::Error::Budget,
        _ => "invalid completed literal payload".into(),
    })
}

/// Closed reconstruction code validated against the selected declaration layouts.
/// Its expression can be consumed, but cannot be edited while retaining this evidence.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct CompletedValue(Expr);

impl CompletedValue {
    pub fn new<'w>(
        value: Expr,
        layouts: &crate::program::Package,
        lookup_head: &impl Fn(crate::DeclarationId) -> Option<&'w crate::normal_forms::Head>,
        fuel: &mut usize,
    ) -> Result<Self, Error> {
        validate_in_layouts(&value, layouts, lookup_head, fuel)?;
        if !crate::free_bindings::collect(&value, fuel)?.is_empty() {
            return Err("completed value cannot capture caller locals".into());
        }
        Ok(Self(value))
    }

    pub fn expression(&self) -> &Expr {
        &self.0
    }

    pub fn into_expression(self) -> Expr {
        self.0
    }

    /// Extract a symbolic `Term` for a closed completed expression when representable.
    pub fn as_term(&self, remaining: &mut usize) -> Result<Option<Term>, String> {
        use crate::program::{ExprKind, Literal as L};
        *remaining = remaining
            .checked_sub(1)
            .ok_or_else(|| "completed value term conversion budget exhausted".to_string())?;
        Ok(match &self.0.kind {
            ExprKind::ComptimeValue(term)
            | ExprKind::TypeValue(term)
            | ExprKind::StagedValue(term) => {
                crate::type_computations::charge_term(term, remaining)
                    .map_err(|e| e.to_string())?;
                Some(term.clone())
            }
            ExprKind::Unit => Some(Term::Unit),
            ExprKind::Literal(lit) => match lit {
                L::Bool(v) => Some(Term::Bool(*v)),
                L::Char(v) => Some(Term::Char(*v)),
                L::Float32(v) => Some(Term::Float32(*v)),
                L::Float64(v) => Some(Term::Float64(*v)),
                L::String(s) => {
                    *remaining = remaining
                        .checked_sub(s.len())
                        .ok_or_else(|| "completed value term conversion budget exhausted".to_string())?;
                    Some(Term::String(s.as_str().into()))
                }
                L::Symbol(s) => {
                    *remaining = remaining
                        .checked_sub(s.len())
                        .ok_or_else(|| "completed value term conversion budget exhausted".to_string())?;
                    Some(Term::Symbol(s.as_str().into()))
                }
                L::SignedInteger(v) => {
                    Some(Term::Integer(comptime_runtime::Integer::from_i128(*v)))
                }
                L::UnsignedInteger(v) => {
                    Some(Term::Integer(comptime_runtime::Integer::from_u128(*v)))
                }
                L::Integer(raw) => {
                    let mut budget = comptime_runtime::Budget {
                        steps: *remaining,
                        max_limbs: 4096,
                    };
                    let (digits, negative) = raw
                        .strip_prefix('-')
                        .map_or((raw.as_str(), false), |d| (d, true));
                    let parsed = comptime_runtime::Integer::parse_literal(digits, &mut budget)
                        .map_err(|e| e.to_string())?;
                    let val = if negative {
                        parsed.negate(&mut budget).map_err(|e| e.to_string())?
                    } else {
                        parsed
                    };
                    *remaining = budget.steps;
                    Some(Term::Integer(val))
                }
                _ => None,
            },
            _ => None,
        })
    }
}

pub fn validate_in_layouts<'w>(
    value: &Expr,
    layouts: &crate::program::Package,
    lookup_head: &impl Fn(crate::DeclarationId) -> Option<&'w crate::normal_forms::Head>,
    fuel: &mut usize,
) -> Result<(), Error> {
    validate_with_collection_evidence_in(
        value,
        layouts.newtypes.iter(),
        &|ty| crate::normal_forms::registered_tuple_fields(ty, lookup_head),
        &|ty, fuel| crate::normal_forms::list_element_budgeted(layouts, ty, fuel),
        &|id, fuel| lookup_nominal(layouts, id, fuel),
        layouts.target,
        fuel,
    )
}

/// Validate and bound the serialized value graph before copying/substitution.
/// The only permitted call reconstructs a private graph through a zero-input,
/// captureless comptime closure. Its body must itself be a completed value graph.
pub fn validate(value: &Expr, fuel: &mut usize) -> Result<(), Error> {
    validate_with_newtypes(value, std::iter::empty(), fuel)
}

pub fn validate_in(
    value: &Expr,
    target: crate::target::TargetData,
    fuel: &mut usize,
) -> Result<(), Error> {
    validate_with_declarations_in(
        value,
        std::iter::empty(),
        &|_| None,
        &|_, _| Ok(None),
        Some(target),
        fuel,
    )
}

/// Validate frozen nominal wrappers using declaration-owned representation
/// evidence. No representation is guessed from nominal arguments or names.
pub fn validate_with_newtypes<'d>(
    value: &Expr,
    definitions: impl Iterator<Item = &'d crate::newtypes::Newtype> + Clone,
    fuel: &mut usize,
) -> Result<(), Error> {
    validate_with_layouts(value, definitions, &|_| None, fuel)
}

/// Tuple views must come from the registered protocol, never a head's shape.
pub fn validate_with_layouts<'d>(
    value: &Expr,
    definitions: impl Iterator<Item = &'d crate::newtypes::Newtype> + Clone,
    tuple_fields: &impl for<'t> Fn(&'t Term) -> Option<&'t [Term]>,
    fuel: &mut usize,
) -> Result<(), Error> {
    validate_with_declarations(value, definitions, tuple_fields, &|_, _| Ok(None), fuel)
}

pub fn lookup_nominal<'a>(
    package: &'a crate::program::Package,
    id: crate::DeclarationId,
    fuel: &mut usize,
) -> Result<Option<NominalValueDeclaration<'a>>, Error> {
    let mut found = None;
    for definition in &package.structs {
        charge(fuel, 1)?;
        if definition.declaration == id {
            if found.is_some() {
                return Err("duplicate completed nominal declaration".into());
            }
            found = Some(NominalValueDeclaration::Struct(definition));
        }
    }
    for definition in &package.enums {
        charge(fuel, 1)?;
        if definition.declaration == id {
            if found.is_some() {
                return Err("duplicate completed nominal declaration".into());
            }
            found = Some(NominalValueDeclaration::Enum(definition));
        }
    }
    Ok(found)
}

/// Declaration layouts validate constructors without unfolding opaque heads.
/// Generic template arguments remain symbolic; invocation checks their domains.
pub fn validate_with_declarations<'d>(
    value: &Expr,
    definitions: impl Iterator<Item = &'d crate::newtypes::Newtype> + Clone,
    tuple_fields: &impl for<'t> Fn(&'t Term) -> Option<&'t [Term]>,
    lookup: &impl Fn(
        crate::DeclarationId,
        &mut usize,
    ) -> Result<Option<NominalValueDeclaration<'d>>, Error>,
    fuel: &mut usize,
) -> Result<(), Error> {
    validate_with_declarations_in(value, definitions, tuple_fields, lookup, None, fuel)
}

/// Target facts apply to every reconstructed child, including closure captures.
/// No target means platform integers remain unadmitted.
pub fn validate_with_declarations_in<'d>(
    value: &Expr,
    definitions: impl Iterator<Item = &'d crate::newtypes::Newtype> + Clone,
    tuple_fields: &impl for<'t> Fn(&'t Term) -> Option<&'t [Term]>,
    lookup: &impl Fn(
        crate::DeclarationId,
        &mut usize,
    ) -> Result<Option<NominalValueDeclaration<'d>>, Error>,
    target: Option<crate::target::TargetData>,
    fuel: &mut usize,
) -> Result<(), Error> {
    validate_with_layout_evidence_in(value, definitions, tuple_fields, lookup, target, fuel)
}

/// Reconstruct using borrowed declaration-owned tuple layouts. Callers supply
/// the exact head's metadata; neither names nor payload shape confer authority.
pub fn validate_with_layout_evidence_in<'d>(
    value: &Expr,
    definitions: impl Iterator<Item = &'d crate::newtypes::Newtype> + Clone,
    tuple_fields: &impl for<'t> Fn(&'t Term) -> Option<&'t [Term]>,
    lookup: &impl Fn(
        crate::DeclarationId,
        &mut usize,
    ) -> Result<Option<NominalValueDeclaration<'d>>, Error>,
    target: Option<crate::target::TargetData>,
    fuel: &mut usize,
) -> Result<(), Error> {
    validate_with_collection_evidence_in(
        value,
        definitions,
        tuple_fields,
        &|_, _| Ok(None),
        lookup,
        target,
        fuel,
    )
}

/// Collection reconstruction requires declaration-owned element-domain evidence.
/// The lookup and every child validation share the caller's budget.
pub fn validate_with_collection_evidence_in<'d>(
    value: &Expr,
    definitions: impl Iterator<Item = &'d crate::newtypes::Newtype> + Clone,
    tuple_fields: &impl for<'t> Fn(&'t Term) -> Option<&'t [Term]>,
    list_element: &impl Fn(&Term, &mut usize) -> Result<Option<Term>, Error>,
    lookup: &impl Fn(
        crate::DeclarationId,
        &mut usize,
    ) -> Result<Option<NominalValueDeclaration<'d>>, Error>,
    target: Option<crate::target::TargetData>,
    fuel: &mut usize,
) -> Result<(), Error> {
    value_in(
        value,
        fuel,
        &mut BTreeMap::new(),
        0,
        &definitions,
        tuple_fields,
        list_element,
        lookup,
        target,
    )
}

fn value_in<'a, 'd>(
    value: &'a Expr,
    fuel: &mut usize,
    scope: &mut BTreeMap<LocalId, &'a Term>,
    depth: usize,
    definitions: &(impl Iterator<Item = &'d crate::newtypes::Newtype> + Clone),
    tuple_fields: &impl for<'t> Fn(&'t Term) -> Option<&'t [Term]>,
    list_element: &impl Fn(&Term, &mut usize) -> Result<Option<Term>, Error>,
    lookup: &impl Fn(
        crate::DeclarationId,
        &mut usize,
    ) -> Result<Option<NominalValueDeclaration<'d>>, Error>,
    target: Option<crate::target::TargetData>,
) -> Result<(), Error> {
    if depth >= 64 {
        return Err(Error::Budget);
    }
    charge(fuel, 1)?;
    ty(&value.ty, fuel)?;
    if let K::Literal(literal) = &value.kind {
        if !literal.has_primitive_type_in(&value.ty, target) {
            return Err("completed literal disagrees with its declared type".into());
        }
    }
    match &value.kind {
        K::TypeList(elements) => {
            let element = list_element(&value.ty, fuel)?
                .ok_or("completed collection lacks declared layout evidence")?;
            charge(fuel, elements.len())?;
            for item in elements {
                if item.ty != element {
                    return Err("completed collection element type mismatch".into());
                }
                value_in(
                    item,
                    fuel,
                    scope,
                    depth + 1,
                    definitions,
                    tuple_fields,
                    list_element,
                    lookup,
                    target,
                )?;
            }
            Ok(())
        }
        K::OptionalAbsent if matches!(value.ty, Term::Optional(_)) => Ok(()),
        K::OptionalPresent(payload) => {
            let Term::Optional(inner) = &value.ty else {
                return Err("optional value requires optional type".into());
            };
            if payload.ty != **inner {
                return Err("optional payload type mismatch".into());
            }
            value_in(
                payload,
                fuel,
                scope,
                depth + 1,
                definitions,
                tuple_fields,
                list_element,
                lookup,
                target,
            )
        }
        K::Literal(Literal::Symbol(s) | Literal::String(s)) => charge(fuel, s.len()),
        K::Literal(
            literal @ (Literal::Integer(_) | Literal::Float(_) | Literal::BitVec { .. }),
        ) => literal_payload(literal, fuel),
        K::Literal(_) | K::Function(_) => Ok(()),
        K::Unit if matches!(value.ty, Term::Primitive(Primitive::Unit | Primitive::Void)) => Ok(()),
        K::TypeValue(t)
            if value.ty == Term::Primitive(Primitive::Type) && t.sort() == crate::Sort::Type =>
        {
            ty(t, fuel)
        }
        // A captured data parameter is already a value, not a deferred program.
        // Specialization supplies its domain-checked concrete representation.
        K::ComptimeValue(t) => {
            crate::comptime_values::validate_in(t, &value.ty, target, fuel).map_err(Error::from)
        }
        K::FunctionInstance { arguments, .. } => {
            for t in arguments {
                ty(t, fuel)?;
            }
            Ok(())
        }
        K::TraitMethod {
            subject,
            interface_arguments,
            method_arguments,
            ..
        } => {
            ty(subject, fuel)?;
            for t in interface_arguments.iter().chain(method_arguments) {
                ty(t, fuel)?;
            }
            Ok(())
        }
        K::Tuple(fields) => {
            let expected = match &value.ty {
                Term::Tuple(types) => types.as_slice(),
                Term::NormalForm { .. } => tuple_fields(&value.ty)
                    .ok_or("completed tuple lacks registered layout evidence")?,
                _ => return Err("completed tuple lacks registered layout evidence".into()),
            };
            if fields.len() != expected.len() {
                return Err("completed tuple field count mismatch".into());
            }
            for (field, expected) in fields.iter().zip(expected) {
                if &field.ty != expected {
                    return Err("completed tuple field type mismatch".into());
                }
                value_in(
                    field,
                    fuel,
                    scope,
                    depth + 1,
                    definitions,
                    tuple_fields,
                    list_element,
                    lookup,
                    target,
                )?;
            }
            Ok(())
        }
        K::Array(elements) => {
            let Term::NormalForm {
                sort: crate::Sort::Type,
                arguments,
                ..
            } = &value.ty
            else {
                return Err("completed array requires Array<T, N> normal-form type".into());
            };
            let [elem_ty, Term::Integer(len_val)] = arguments.as_slice() else {
                return Err("completed array requires (T, N) arguments".into());
            };
            let len_u64 = len_val
                .to_unsigned(64)
                .map_err(|_| Error::Invalid("completed array length out of range".to_string()))?;
            let len = usize::try_from(len_u64)
                .map_err(|_| Error::Invalid("completed array length out of range".to_string()))?;
            if elem_ty.sort() != crate::Sort::Type || elements.len() != len {
                return Err("completed array element count or sort mismatch".into());
            }
            charge(fuel, elements.len())?;
            for item in elements {
                if &item.ty != elem_ty {
                    return Err("completed array element type mismatch".into());
                }
                value_in(
                    item,
                    fuel,
                    scope,
                    depth + 1,
                    definitions,
                    tuple_fields,
                    list_element,
                    lookup,
                    target,
                )?;
            }
            Ok(())
        }
        K::Object { names, fields } => {
            if value.ty != Term::Primitive(Primitive::Object) || names.len() != fields.len() {
                return Err("completed Object shape or domain mismatch".into());
            }
            charge(fuel, fields.len())?;
            for (name, field) in names.iter().zip(fields) {
                charge(fuel, name.as_ref().map_or(0, String::len))?;
                // Object entries are independently typed. Repeated names and
                // positional entries preserve order rather than merging fields.
                value_in(
                    field,
                    fuel,
                    scope,
                    depth + 1,
                    definitions,
                    tuple_fields,
                    list_element,
                    lookup,
                    target,
                )?;
            }
            Ok(())
        }
        K::AnonymousRecord { fields } => {
            let Term::Record(expected) = &value.ty else {
                return Err("completed record lacks a structural record type".into());
            };
            if fields.len() != expected.len() {
                return Err("completed record field count mismatch".into());
            }
            let mut names = std::collections::BTreeSet::new();
            for (field, (name, expected)) in fields.iter().zip(expected) {
                charge(fuel, 1)?;
                if !names.insert(name) || &field.ty != expected {
                    return Err("completed record field identity or type mismatch".into());
                }
                value_in(
                    field,
                    fuel,
                    scope,
                    depth + 1,
                    definitions,
                    tuple_fields,
                    list_element,
                    lookup,
                    target,
                )?;
            }
            Ok(())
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
                declaration: owner,
                arguments,
            } = &value.ty
            else {
                return Err("completed nominal constructor lacks a nominal type".into());
            };
            if declaration != owner {
                return Err("completed nominal constructor identity mismatch".into());
            }
            let definition = lookup(*owner, fuel)?.ok_or("completed nominal layout unavailable")?;
            let (parameters, domains, expected): (_, _, Vec<&Term>) =
                match (definition, &value.kind) {
                    (NominalValueDeclaration::Struct(definition), K::Record { .. })
                        if definition.declaration == *owner =>
                    {
                        charge(
                            fuel,
                            definition.type_parameters.len() + definition.fields.len(),
                        )?;
                        (
                            &definition.type_parameters,
                            &definition.parameter_types,
                            definition.fields.iter().map(|(_, ty)| ty).collect(),
                        )
                    }
                    (NominalValueDeclaration::Enum(definition), K::Variant { index, .. })
                        if definition.declaration == *owner =>
                    {
                        charge(fuel, definition.type_parameters.len() + 1)?;
                        let variant = definition
                            .variants
                            .get(*index)
                            .ok_or("completed enum variant out of bounds")?;
                        charge(fuel, variant.fields.len())?;
                        (
                            &definition.type_parameters,
                            &definition.parameter_types,
                            variant.fields.iter().collect(),
                        )
                    }
                    _ => return Err("completed nominal constructor kind mismatch".into()),
                };
            if fields.len() != expected.len() || arguments.len() != parameters.len() {
                return Err("completed nominal field or argument count mismatch".into());
            }
            let expected = crate::normal_forms::instantiate_value_fields_checked(
                parameters,
                domains,
                arguments,
                expected.into_iter(),
                fuel,
            )?;
            for (field, expected) in fields.iter().zip(expected) {
                if field.ty != expected {
                    return Err("completed nominal field type mismatch".into());
                }
                value_in(
                    field,
                    fuel,
                    scope,
                    depth + 1,
                    definitions,
                    tuple_fields,
                    list_element,
                    lookup,
                    target,
                )?;
            }
            Ok(())
        }
        K::ErrorConvert {
            conversion,
            value: payload,
        } => {
            // Completed payloads can undergo checked row and product layout
            // transport. No call or other deferred computation is introduced.
            crate::error_results::validate_conversion_with_layouts(
                *conversion,
                &payload.ty,
                &value.ty,
                fuel,
                &mut |_, _| false,
                tuple_fields,
            )
            .map_err(|error| match error {
                crate::error_results::Error::Budget => Error::Budget,
                _ => "completed error payload type mismatch".into(),
            })?;
            value_in(
                payload,
                fuel,
                scope,
                depth + 1,
                definitions,
                tuple_fields,
                list_element,
                lookup,
                target,
            )
        }
        K::NewtypeConvert(payload) => {
            let conversion = crate::newtypes::conversion_from(
                definitions.clone(),
                &payload.ty,
                &value.ty,
                &[],
                fuel,
            )
            .map_err(|error| match error {
                crate::newtypes::ConversionError::Budget => Error::Budget,
                error => Error::Invalid(error.to_string()),
            })?;
            if !conversion.is_some_and(|edge| edge.direction() == crate::newtypes::Direction::Wrap)
            {
                return Err("completed newtype requires a declared wrapping edge".into());
            }
            value_in(
                payload,
                fuel,
                scope,
                depth + 1,
                definitions,
                tuple_fields,
                list_element,
                lookup,
                target,
            )
        }
        K::Local(binding) => {
            if scope.get(binding).is_some_and(|ty| *ty == &value.ty) {
                Ok(())
            } else {
                Err("completed value references an unbound or mistyped local".into())
            }
        }
        K::Closure {
            parameters,
            captures,
            body,
        } => {
            charge(fuel, parameters.len() + captures.len())?;
            let environment: &[Term] = match &value.ty {
                Term::Closure { environment, .. } => environment,
                _ => &[],
            };
            let Term::Function {
                parameters: inputs,
                result,
            } = value.ty.callable_signature()
            else {
                return Err("completed closure lacks a callable signature".into());
            };
            if environment.len() != captures.len()
                || parameters.len() != inputs.len()
                || result.as_ref() != &body.ty
            {
                return Err("completed closure shape mismatch".into());
            }
            let mut bindings = std::collections::BTreeSet::new();
            for binding in parameters {
                if !bindings.insert(*binding) {
                    return Err("duplicate completed closure binding".into());
                }
            }
            for (capture, expected) in captures.iter().zip(environment) {
                if !bindings.insert(capture.binding) || &capture.ty != expected {
                    return Err("completed closure capture mismatch".into());
                }
                let captured = capture
                    .value
                    .as_deref()
                    .ok_or("completed closure has an implicit capture")?;
                if captured.ty != capture.ty {
                    return Err("completed closure capture type mismatch".into());
                }
                value_in(
                    captured,
                    fuel,
                    scope,
                    depth + 1,
                    definitions,
                    tuple_fields,
                    list_element,
                    lookup,
                    target,
                )?;
            }
            Ok(())
        }
        K::Call {
            callee,
            arguments,
            parameter_bindings,
            env_arguments,
        } => {
            let K::Closure {
                parameters,
                captures,
                body,
            } = &callee.kind
            else {
                return Err("completed value cannot invoke a declaration".into());
            };
            if !arguments.is_empty()
                || !env_arguments.is_empty()
                || !parameter_bindings.is_empty()
                || !parameters.is_empty()
                || !captures.is_empty()
                || !callee.ty.is_comptime_callable()
                || claims_implicit_environment(&callee.ty, fuel)?
            {
                return Err("invalid completed value reconstruction call".into());
            }
            let Term::Function {
                parameters: inputs,
                result,
            } = callee.ty.callable_signature()
            else {
                return Err("invalid reconstruction signature".into());
            };
            if !inputs.is_empty() || result.as_ref() != &value.ty || body.ty != value.ty {
                return Err("reconstruction result mismatch".into());
            }
            ty(&callee.ty, fuel)?;
            value_in(
                body,
                fuel,
                &mut BTreeMap::new(),
                depth + 1,
                definitions,
                tuple_fields,
                list_element,
                lookup,
                target,
            )
        }
        K::Block { statements, result } => {
            let mut introduced = Vec::new();
            let checked = (|| {
                for statement in statements {
                    charge(fuel, 1)?;
                    let K::Let { binding, value } = &statement.kind else {
                        return Err("completed graph contains an executable statement".into());
                    };
                    if statement.ty != Term::Primitive(Primitive::Void)
                        || scope.contains_key(binding)
                    {
                        return Err("invalid completed graph binding".into());
                    }
                    value_in(
                        value,
                        fuel,
                        scope,
                        depth + 1,
                        definitions,
                        tuple_fields,
                        list_element,
                        lookup,
                        target,
                    )?;
                    scope.insert(*binding, &value.ty);
                    introduced.push(*binding);
                }
                let result = result.as_deref().ok_or("completed graph lacks a result")?;
                if result.ty != value.ty {
                    return Err("completed graph result type mismatch".into());
                }
                value_in(
                    result,
                    fuel,
                    scope,
                    depth + 1,
                    definitions,
                    tuple_fields,
                    list_element,
                    lookup,
                    target,
                )
            })();
            for binding in introduced {
                scope.remove(&binding);
            }
            checked
        }
        _ => Err("associated value requires a completed constant representation".into()),
    }
}

fn claims_implicit_environment(term: &Term, fuel: &mut usize) -> Result<bool, Error> {
    charge(fuel, 1)?;
    match term {
        Term::Closure {
            environment,
            signature,
        } => {
            if !environment.is_empty() {
                return Ok(true);
            }
            claims_implicit_environment(signature, fuel)
        }
        Term::ContextualClosure { .. } => Ok(true),
        Term::ComptimeFunction(inner)
        | Term::NormalFormFunction(inner, _)
        | Term::UnsafeFunction(inner)
        | Term::PureFunction(inner) => claims_implicit_environment(inner, fuel),
        _ => Ok(false),
    }
}
