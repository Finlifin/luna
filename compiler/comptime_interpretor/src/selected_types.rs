//! Passive type views use compiler-selected values. Invocation-owned views may
//! demand missing selections through the frozen compiler world; normal-form
//! heads remain opaque and initialized Type observations stay query-local.
use super::*;

#[cfg(test)]
mod observation_tests;

type Values<'a> = associated_catalog::Catalog<'a>;

type Key = (InterfaceInstance, Term, DeclarationId);

mod projection;

use projection::{Lookup, Observation};

impl Interpreter<'_> {
    /// Invocation-owned identity comparison may demand associated Type views.
    /// Passive catalogue lookup cannot turn a missing view into inequality.
    /// This observes projections only; opaque normal-form heads are retained.
    pub(super) fn observe_same_type(
        &mut self,
        left: &Term,
        right: &Term,
        source: SourceRange,
    ) -> Result<bool, Error> {
        self.charge_copy_work(Some(source), |fuel| {
            for ty in [left, right] {
                nir::copy_budget::charge_type_substitution(ty, &[], &[], fuel)?;
            }
            Ok(())
        })?;
        if left == right {
            return Ok(true);
        }
        let left = self.selected_type_view(left, Some(source))?;
        let right = self.selected_type_view(right, Some(source))?;
        Ok(left == right)
    }

    pub(super) fn selected_type_view(
        &mut self,
        ty: &Term,
        source: Option<SourceRange>,
    ) -> Result<Term, Error> {
        if self.comptime_only && self.graph.is_none() {
            Observation::run(self, ty, source)
        } else {
            self.query_descriptions(source, |vm, fuel| view(ty, &vm.associated_values, fuel))
        }
    }
}

pub(super) fn same(
    a: &Term,
    b: &Term,
    values: &Values<'_>,
    fuel: &mut usize,
) -> Result<bool, ErrorKind> {
    if identical(a, b, fuel)? {
        return Ok(true);
    }
    Ok(view(a, values, fuel)? == view(b, values, fuel)?)
}

/// Structural identity before selection, including the cost of traversing both terms.
pub(super) fn identical(a: &Term, b: &Term, fuel: &mut usize) -> Result<bool, ErrorKind> {
    charge_copy(a, fuel)?;
    charge_copy(b, fuel)?;
    Ok(a == b)
}

pub(super) fn view(ty: &Term, values: &Values<'_>, fuel: &mut usize) -> Result<Term, ErrorKind> {
    normalize(ty, values, fuel, 0)
}

fn charge_copy(ty: &Term, fuel: &mut usize) -> Result<(), ErrorKind> {
    nir::copy_budget::charge_type_substitution(ty, &[], &[], fuel).map_err(|error| match error {
        nir::copy_budget::CopyBudgetExhausted::Steps => ErrorKind::StepsExhausted,
        nir::copy_budget::CopyBudgetExhausted::Depth => ErrorKind::DepthExhausted,
    })
}

pub(super) fn predicate(
    input: &nir::program::TypePredicate,
    values: &Values<'_>,
    fuel: &mut usize,
    depth: usize,
) -> Result<nir::program::TypePredicate, ErrorKind> {
    use nir::program::TypePredicate as P;
    if depth >= 64 {
        return Err(ErrorKind::DepthExhausted);
    }
    *fuel = fuel.checked_sub(1).ok_or(ErrorKind::StepsExhausted)?;
    Ok(match input {
        P::Bool(value) => P::Bool(*value),
        P::Trait(requirement) => {
            if requirement.interface_arguments.len() > *fuel {
                return Err(ErrorKind::StepsExhausted);
            }
            P::Trait(nir::program::TraitRequirement {
                interface: requirement.interface,
                subject: normalize(&requirement.subject, values, fuel, depth + 1)?,
                interface_arguments: requirement
                    .interface_arguments
                    .iter()
                    .map(|term| normalize(term, values, fuel, depth + 1))
                    .collect::<Result<_, _>>()?,
            })
        }
        P::Equal(a, b) => P::Equal(
            normalize(a, values, fuel, depth + 1)?,
            normalize(b, values, fuel, depth + 1)?,
        ),
        P::IntLe(a, b) => P::IntLe(a.clone(), b.clone()),
        P::Kind(ty, kind) => P::Kind(normalize(ty, values, fuel, depth + 1)?, *kind),
        P::NotSized(ty) => P::NotSized(normalize(ty, values, fuel, depth + 1)?),
        P::HasField { subject, field } => P::HasField {
            subject: normalize(subject, values, fuel, depth + 1)?,
            field: normalize(field, values, fuel, depth + 1)?,
        },
        P::InUniverse(ty, universe) => {
            P::InUniverse(normalize(ty, values, fuel, depth + 1)?, *universe)
        }
        P::Qualified(ty, qualifier) => {
            P::Qualified(normalize(ty, values, fuel, depth + 1)?, *qualifier)
        }
        P::HasSlot { subject, slot } => P::HasSlot {
            subject: normalize(subject, values, fuel, depth + 1)?,
            slot: slot.clone(),
        },
        P::Matches {
            domain,
            subject,
            pattern,
        } => {
            fn normalize_pattern(
                pattern: &nir::MatchPattern,
                values: &Values<'_>,
                fuel: &mut usize,
                depth: usize,
            ) -> Result<nir::MatchPattern, ErrorKind> {
                if depth >= 64 {
                    return Err(ErrorKind::DepthExhausted);
                }
                *fuel = fuel.checked_sub(1).ok_or(ErrorKind::StepsExhausted)?;
                Ok(match pattern {
                    nir::MatchPattern::Wild => nir::MatchPattern::Wild,
                    nir::MatchPattern::Head(head) => nir::MatchPattern::Head(*head),
                    nir::MatchPattern::Exact(term) => {
                        nir::MatchPattern::Exact(normalize(term, values, fuel, depth + 1)?)
                    }
                    nir::MatchPattern::Tuple(items) => {
                        if items.len() > *fuel {
                            return Err(ErrorKind::StepsExhausted);
                        }
                        nir::MatchPattern::Tuple(
                            items
                                .iter()
                                .map(|item| normalize_pattern(item, values, fuel, depth + 1))
                                .collect::<Result<_, _>>()?,
                        )
                    }
                    nir::MatchPattern::Or(items) => {
                        if items.len() > *fuel {
                            return Err(ErrorKind::StepsExhausted);
                        }
                        nir::MatchPattern::Or(
                            items
                                .iter()
                                .map(|item| normalize_pattern(item, values, fuel, depth + 1))
                                .collect::<Result<_, _>>()?,
                        )
                    }
                })
            }
            P::Matches {
                domain: *domain,
                subject: normalize(subject, values, fuel, depth + 1)?,
                pattern: normalize_pattern(pattern, values, fuel, depth + 1)?,
            }
        }
        P::Compatible {
            domain,
            left,
            right,
        } => P::Compatible {
            domain: *domain,
            left: normalize(left, values, fuel, depth + 1)?,
            right: normalize(right, values, fuel, depth + 1)?,
        },
        P::Subtype { sub, sup } => P::Subtype {
            sub: normalize(sub, values, fuel, depth + 1)?,
            sup: normalize(sup, values, fuel, depth + 1)?,
        },
        P::BvUnsignedLe { left, right, width } => P::BvUnsignedLe {
            left: normalize(left, values, fuel, depth + 1)?,
            right: normalize(right, values, fuel, depth + 1)?,
            width: *width,
        },
        P::BvSignedLe { left, right, width } => P::BvSignedLe {
            left: normalize(left, values, fuel, depth + 1)?,
            right: normalize(right, values, fuel, depth + 1)?,
            width: *width,
        },
        P::HasHeadShape { subject, head } => P::HasHeadShape {
            subject: normalize(subject, values, fuel, depth + 1)?,
            head: *head,
        },
        P::IntCongruent {
            term,
            remainder,
            modulus,
        } => P::IntCongruent {
            term: term.clone(),
            remainder: *remainder,
            modulus: *modulus,
        },
        P::RowContains { kind, row, label } => {
            let label = match label {
                nir::RowLabel::Error(ty) => {
                    nir::RowLabel::Error(normalize(ty, values, fuel, depth + 1)?)
                }
                nir::RowLabel::Effect(op) => {
                    if op.arguments.len() > *fuel {
                        return Err(ErrorKind::StepsExhausted);
                    }
                    nir::RowLabel::Effect(nir::effects::Operation {
                        declaration: op.declaration,
                        arguments: op
                            .arguments
                            .iter()
                            .map(|term| normalize(term, values, fuel, depth + 1))
                            .collect::<Result<_, _>>()?,
                    })
                }
            };
            P::RowContains {
                kind: *kind,
                row: normalize(row, values, fuel, depth + 1)?,
                label,
            }
        }
        P::RowSubset { kind, left, right } => P::RowSubset {
            kind: *kind,
            left: normalize(left, values, fuel, depth + 1)?,
            right: normalize(right, values, fuel, depth + 1)?,
        },
        P::RowDisjoint { kind, left, right } => P::RowDisjoint {
            kind: *kind,
            left: normalize(left, values, fuel, depth + 1)?,
            right: normalize(right, values, fuel, depth + 1)?,
        },
        P::PredicateCall {
            definition,
            arguments,
        } => {
            if arguments.len() > *fuel {
                return Err(ErrorKind::StepsExhausted);
            }
            P::PredicateCall {
                definition: *definition,
                arguments: arguments
                    .iter()
                    .map(|term| normalize(term, values, fuel, depth + 1))
                    .collect::<Result<_, _>>()?,
            }
        }
        P::Not(inner) => P::Not(Box::new(predicate(inner, values, fuel, depth + 1)?)),
        P::And(items) | P::Or(items) => {
            if items.len() > *fuel {
                return Err(ErrorKind::StepsExhausted);
            }
            let output = items
                .iter()
                .map(|item| predicate(item, values, fuel, depth + 1))
                .collect::<Result<_, _>>()?;
            if matches!(input, P::And(_)) {
                P::And(output)
            } else {
                P::Or(output)
            }
        }
    })
}

fn normalize(
    ty: &Term,
    mut values: &Values<'_>,
    fuel: &mut usize,
    depth: usize,
) -> Result<Term, ErrorKind> {
    walk(ty, &mut values, fuel, depth)
}

#[inline(never)]
fn walk_many<'p, L: Lookup<'p>>(
    items: &[Term],
    values: &mut L,
    fuel: &mut usize,
    depth: usize,
) -> Result<Vec<Term>, L::Failure> {
    if items.len() > *fuel {
        return Err(ErrorKind::StepsExhausted.into());
    }
    items
        .iter()
        .map(|ty| walk(ty, values, fuel, depth))
        .collect()
}

#[inline(never)]
fn walk_associated<'p, L: Lookup<'p>>(
    origin: &nir::AssociatedTypeOrigin,
    arguments: &[Term],
    subject: &Term,
    values: &mut L,
    fuel: &mut usize,
    depth: usize,
) -> Result<Term, L::Failure> {
    let interface = InterfaceInstance {
        declaration: origin.interface,
        arguments: walk_many(arguments, values, fuel, depth + 1)?,
    };
    let subject = walk(subject, values, fuel, depth + 1)?;
    let body = values.resolve((interface, subject, origin.member), fuel)?;
    let value = body.expression();
    if value.ty != Term::Primitive(Primitive::Type) {
        return Err(ErrorKind::Type.into());
    }
    let K::TypeValue(ty) = &value.kind else {
        return Err(ErrorKind::Type.into());
    };
    charge_copy(ty, fuel)?;
    walk(ty, values, fuel, depth + 1)
}

#[inline(never)]
fn walk_compound<'p, L: Lookup<'p>>(
    ty: &Term,
    values: &mut L,
    fuel: &mut usize,
    depth: usize,
) -> Result<Term, L::Failure> {
    Ok(match ty {
        Term::ErrorResult { errors, result } => {
            let observed_errors = walk_many(errors, values, fuel, depth + 1)?;
            let observed_result = walk(result, values, fuel, depth + 1)?;
            // An already selected row may carry an explicit physical order.
            // Observation must not silently retag its existing payload.
            charge_copy(ty, fuel)?;
            if observed_errors == *errors && observed_result == **result {
                Term::ErrorResult {
                    errors: observed_errors,
                    result: Box::new(observed_result),
                }
            } else {
                Term::error_result(observed_errors, observed_result)
            }
        }
        Term::Computation { effects, result } => {
            *fuel = fuel
                .checked_sub(effects.len())
                .ok_or(ErrorKind::StepsExhausted)?;
            let operations = effects
                .iter()
                .map(|operation| {
                    Ok(nir::effects::Operation {
                        declaration: operation.declaration,
                        arguments: walk_many(&operation.arguments, values, fuel, depth + 1)?,
                    })
                })
                .collect::<Result<Vec<_>, L::Failure>>()?;
            Term::computation(operations, walk(result, values, fuel, depth + 1)?)
        }
        Term::AssociatedTypeCall(call) => {
            Term::AssociatedTypeCall(Box::new(nir::AssociatedTypeCall {
                origin: call.origin.clone(),
                arguments: walk_many(&call.arguments, values, fuel, depth + 1)?,
                subject: walk(&call.subject, values, fuel, depth + 1)?,
                call_arguments: walk_many(&call.call_arguments, values, fuel, depth + 1)?,
            }))
        }
        Term::AssociatedValue(proj) => {
            Term::AssociatedValue(Box::new(nir::AssociatedValueProjection {
                origin: proj.origin.clone(),
                arguments: walk_many(&proj.arguments, values, fuel, depth + 1)?,
                subject: walk(&proj.subject, values, fuel, depth + 1)?,
            }))
        }
        Term::CodeExpr(code) => {
            *fuel = fuel
                .checked_sub(code.context.len())
                .ok_or(ErrorKind::StepsExhausted)?;
            let context = code
                .context
                .iter()
                .map(|(name, ty)| Ok((name.clone(), walk(ty, values, fuel, depth + 1)?)))
                .collect::<Result<Vec<_>, L::Failure>>()?;
            Term::CodeExpr(Box::new(nir::CodeExprType {
                context,
                result: walk(&code.result, values, fuel, depth + 1)?,
            }))
        }
        Term::CodePattern(code) => {
            *fuel = fuel
                .checked_sub(code.context.len())
                .ok_or(ErrorKind::StepsExhausted)?;
            let subject = walk(&code.subject, values, fuel, depth + 1)?;
            let context = code
                .context
                .iter()
                .map(|(name, ty)| Ok((name.clone(), walk(ty, values, fuel, depth + 1)?)))
                .collect::<Result<Vec<_>, L::Failure>>()?;
            Term::CodePattern(Box::new(nir::CodePatternType { subject, context }))
        }
        Term::ComptimeCall(call) => Term::ComptimeCall(Box::new(nir::ComptimeCall {
            declaration: call.declaration,
            type_arguments: walk_many(&call.type_arguments, values, fuel, depth + 1)?,
            arguments: walk_many(&call.arguments, values, fuel, depth + 1)?,
            ty: walk(&call.ty, values, fuel, depth + 1)?,
        })),
        Term::DeferredErrorResult { errors, result } => Term::deferred_error_result(
            walk(errors, values, fuel, depth + 1)?,
            walk(result, values, fuel, depth + 1)?,
        ),
        Term::FieldType { subject, field } => Term::field_type(
            walk(subject, values, fuel, depth + 1)?,
            walk(field, values, fuel, depth + 1)?,
        ),
        Term::VariantFieldType {
            subject,
            variant,
            field,
        } => Term::variant_field_type(
            walk(subject, values, fuel, depth + 1)?,
            walk(variant, values, fuel, depth + 1)?,
            walk(field, values, fuel, depth + 1)?,
        ),
        Term::TupleAppend { tuple, element } => Term::tuple_append(
            walk(tuple, values, fuel, depth + 1)?,
            walk(element, values, fuel, depth + 1)?,
        ),
        Term::MethodValue(method) => Term::MethodValue(Box::new(TraitMethodIdentity {
            interface: InterfaceInstance {
                declaration: method.interface.declaration,
                arguments: walk_many(&method.interface.arguments, values, fuel, depth + 1)?,
            },
            subject: walk(&method.subject, values, fuel, depth + 1)?,
            member: method.member,
            method_arguments: walk_many(&method.method_arguments, values, fuel, depth + 1)?,
        })),
        Term::ClosureValue { ty, body, captures } => Term::ClosureValue {
            ty: Box::new(walk(ty, values, fuel, depth + 1)?),
            body: body.clone(),
            captures: walk_many(captures, values, fuel, depth + 1)?,
        },
        Term::ContextualClosure { context, signature } => Term::contextual_closure(
            walk(context, values, fuel, depth + 1)?,
            walk(signature, values, fuel, depth + 1)?,
        )
        .map_err(|_| ErrorKind::Type)?,
        Term::ListConcat { ty, parts } => Term::list_concat(
            walk(ty, values, fuel, depth + 1)?,
            walk_many(parts, values, fuel, depth + 1)?,
        )
        .map_err(|_| ErrorKind::Type)?,
        Term::Record(fields) => {
            if fields.len() > *fuel {
                return Err(ErrorKind::StepsExhausted.into());
            }
            Term::Record(
                fields
                    .iter()
                    .map(|(name, ty)| {
                        *fuel = fuel
                            .checked_sub(name.len())
                            .ok_or(ErrorKind::StepsExhausted)?;
                        Ok((name.clone(), walk(ty, values, fuel, depth + 1)?))
                    })
                    .collect::<Result<_, L::Failure>>()?,
            )
        }
        Term::OptionalValue { ty, value } => Term::OptionalValue {
            ty: Box::new(walk(ty, values, fuel, depth + 1)?),
            value: value
                .as_ref()
                .map(|value| walk(value, values, fuel, depth + 1).map(Box::new))
                .transpose()?,
        },
        Term::ErrorValue { ty, label, value } => {
            let Term::ErrorResult { errors, result } = ty.as_ref() else {
                return Err(ErrorKind::Type.into());
            };
            Term::error_value(
                walk_many(errors, values, fuel, depth + 1)?,
                walk(result, values, fuel, depth + 1)?,
                match label {
                    Some(label) => Some(Box::new(walk(label, values, fuel, depth + 1)?)),
                    None => None,
                },
                walk(value, values, fuel, depth + 1)?,
            )
            .map_err(|_| ErrorKind::Type)?
        }
        Term::NominalValue {
            ty,
            variant,
            fields,
        } => Term::NominalValue {
            ty: Box::new(walk(ty, values, fuel, depth + 1)?),
            variant: *variant,
            fields: walk_many(fields, values, fuel, depth + 1)?,
        },
        Term::RecordValue(fields) => {
            if fields.len() > *fuel {
                return Err(ErrorKind::StepsExhausted.into());
            }
            Term::RecordValue(
                fields
                    .iter()
                    .map(|(name, ty)| {
                        *fuel = fuel
                            .checked_sub(name.len())
                            .ok_or(ErrorKind::StepsExhausted)?;
                        Ok((name.clone(), walk(ty, values, fuel, depth + 1)?))
                    })
                    .collect::<Result<_, L::Failure>>()?,
            )
        }
        Term::Closure {
            environment,
            signature,
        } => Term::Closure {
            environment: walk_many(environment, values, fuel, depth + 1)?,
            signature: Box::new(walk(signature, values, fuel, depth + 1)?),
        },
        Term::Function { parameters, result } => {
            if parameters.len() > *fuel {
                return Err(ErrorKind::StepsExhausted.into());
            }
            Term::Function {
                parameters: parameters
                    .iter()
                    .map(|p| {
                        Ok(nir::Parameter {
                            sort: p.sort,
                            ty: walk(&p.ty, values, fuel, depth + 1)?,
                        })
                    })
                    .collect::<Result<_, L::Failure>>()?,
                result: Box::new(walk(result, values, fuel, depth + 1)?),
            }
        }
        _ => unreachable!(),
    })
}

#[inline(never)]
fn walk<'p, L: Lookup<'p>>(
    ty: &Term,
    values: &mut L,
    fuel: &mut usize,
    depth: usize,
) -> Result<Term, L::Failure> {
    if depth >= 64 {
        return Err(ErrorKind::DepthExhausted.into());
    }
    *fuel = fuel.checked_sub(1).ok_or(ErrorKind::StepsExhausted)?;
    Ok(match ty {
        Term::AssociatedType {
            origin,
            arguments,
            subject,
        } => return walk_associated(origin, arguments, subject, values, fuel, depth),
        Term::ErrorResult { .. }
        | Term::Computation { .. }
        | Term::AssociatedTypeCall(_)
        | Term::AssociatedValue(_)
        | Term::CodeExpr(_)
        | Term::CodePattern(_)
        | Term::ComptimeCall(_)
        | Term::DeferredErrorResult { .. }
        | Term::FieldType { .. }
        | Term::VariantFieldType { .. }
        | Term::TupleAppend { .. }
        | Term::MethodValue(_)
        | Term::ClosureValue { .. }
        | Term::ContextualClosure { .. }
        | Term::ListConcat { .. }
        | Term::Record(_)
        | Term::OptionalValue { .. }
        | Term::ErrorValue { .. }
        | Term::NominalValue { .. }
        | Term::RecordValue(_)
        | Term::Closure { .. }
        | Term::Function { .. } => return walk_compound(ty, values, fuel, depth),
        Term::Nominal {
            declaration,
            arguments,
        } => Term::Nominal {
            declaration: *declaration,
            arguments: walk_many(arguments, values, fuel, depth + 1)?,
        },
        Term::TraitObject {
            interface,
            arguments,
        } => Term::TraitObject {
            interface: *interface,
            arguments: walk_many(arguments, values, fuel, depth + 1)?,
        },
        Term::NormalForm {
            head,
            sort,
            arguments,
        } => Term::NormalForm {
            head: *head,
            sort: *sort,
            arguments: walk_many(arguments, values, fuel, depth + 1)?,
        },
        Term::FunctionValue {
            declaration,
            arguments,
        } => Term::FunctionValue {
            declaration: *declaration,
            arguments: walk_many(arguments, values, fuel, depth + 1)?,
        },
        Term::ClosureSnapshot { factory, arguments } => Term::ClosureSnapshot {
            factory: *factory,
            arguments: walk_many(arguments, values, fuel, depth + 1)?,
        },
        Term::Tuple(items) => Term::Tuple(walk_many(items, values, fuel, depth + 1)?),
        Term::TupleValue(items) => Term::TupleValue(walk_many(items, values, fuel, depth + 1)?),
        Term::ClosureContextValue(items) => {
            Term::ClosureContextValue(walk_many(items, values, fuel, depth + 1)?)
        }
        Term::Optional(inner) => Term::Optional(Box::new(walk(inner, values, fuel, depth + 1)?)),
        Term::RuntimeField { base, index } => Term::RuntimeField {
            base: Box::new(walk(base, values, fuel, depth + 1)?),
            index: *index,
        },
        Term::Pointer(inner) => Term::Pointer(Box::new(walk(inner, values, fuel, depth + 1)?)),
        Term::Lift(inner) => Term::Lift(Box::new(walk(inner, values, fuel, depth + 1)?)),
        Term::NormalFormFunction(inner, collector) => {
            Term::NormalFormFunction(Box::new(walk(inner, values, fuel, depth + 1)?), *collector)
        }
        Term::ComptimeFunction(inner) => {
            Term::ComptimeFunction(Box::new(walk(inner, values, fuel, depth + 1)?))
        }
        Term::UnsafeFunction(inner) => {
            Term::UnsafeFunction(Box::new(walk(inner, values, fuel, depth + 1)?))
        }
        Term::PureFunction(inner) => {
            Term::PureFunction(Box::new(walk(inner, values, fuel, depth + 1)?))
        }
        Term::Primitive(_)
        | Term::ClosureContextType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType
        | Term::AnyType
        | Term::Hole { .. }
        | Term::Bound { .. }
        | Term::Rigid { .. }
        | Term::Runtime(_)
        | Term::Unit
        | Term::Bool(_)
        | Term::Char(_)
        | Term::BitVec(_)
        | Term::Float16(_)
        | Term::BFloat16(_)
        | Term::Float32(_)
        | Term::Float64(_)
        | Term::String(_)
        | Term::Symbol(_)
        | Term::Integer(_)
        | Term::Float(_)
        | Term::Value { .. } => {
            let work = match ty {
                Term::String(s) | Term::Symbol(s) => s.len(),
                Term::Integer(i) => i.bit_len().div_ceil(32),
                Term::Float(value) => value
                    .digits()
                    .len()
                    .saturating_add(value.exponent().bit_len().div_ceil(32)),
                Term::BitVec(v) => v.words().len(),
                _ => 0,
            };
            *fuel = fuel.checked_sub(work).ok_or(ErrorKind::StepsExhausted)?;
            ty.clone()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Small fixtures supply explicit local observation allowances.
    fn view(ty: &Term, values: &Values<'_>) -> Result<Term, ErrorKind> {
        super::view(ty, values, &mut 100_000)
    }

    fn same(a: &Term, b: &Term, values: &Values<'_>) -> bool {
        super::same(a, b, values, &mut 100_000).unwrap()
    }

    #[test]
    fn passive_comparison_keeps_missing_evidence_and_limits_distinct() {
        let boolean = Term::Primitive(Primitive::Bool);
        let values = Values::default();
        assert_eq!(
            super::same(&boolean, &boolean, &values, &mut 0),
            Err(ErrorKind::StepsExhausted)
        );
        assert_eq!(
            super::same(&projection(2), &boolean, &values, &mut 1000),
            Err(ErrorKind::UnmaterializedDispatch)
        );
        assert_eq!(
            super::same(
                &boolean,
                &Term::Primitive(Primitive::Char),
                &values,
                &mut 1000
            ),
            Ok(false)
        );
        let selected = value(boolean.clone());
        let values = Values::from([(key(2), &selected)]);
        let mut fuel = 1000;
        assert_eq!(
            super::same(&projection(2), &boolean, &values, &mut fuel),
            Ok(true)
        );
        let cost = 1000 - fuel;
        let mut shared = cost;
        assert_eq!(
            super::same(&projection(2), &boolean, &values, &mut shared),
            Ok(true)
        );
        assert_eq!(
            super::same(&projection(2), &boolean, &values, &mut shared),
            Err(ErrorKind::StepsExhausted)
        );
        assert_eq!(
            super::same(&projection(2), &boolean, &values, &mut { cost }),
            Ok(true)
        );
    }

    #[test]
    fn passive_views_use_supplied_allowance_without_a_private_ceiling() {
        let input = Term::Record(vec![(
            "x".repeat(100_001),
            Term::Primitive(Primitive::Bool),
        )]);
        let mut short = 100_000;
        assert_eq!(
            super::view(&input, &Values::default(), &mut short),
            Err(ErrorKind::StepsExhausted)
        );
        assert!(
            short > 0,
            "failed width reservations retain a positive balance"
        );
        assert_eq!(
            super::view(&input, &Values::default(), &mut 200_000).unwrap(),
            input
        );
    }

    #[test]
    fn evaluating_selected_type_chains_consumes_invocation_budget() {
        let package = Package::default();
        let selections: Vec<_> = (2..22)
            .map(|member| {
                value(if member == 21 {
                    Term::Primitive(Primitive::Bool)
                } else {
                    projection(member + 1)
                })
            })
            .collect();
        let expression = value(projection(2));
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        for (offset, selection) in selections.iter().enumerate() {
            vm.associated_values
                .insert(key(2 + offset as u32), selection);
        }
        vm.budget.steps = 30;
        let result = vm.eval(&expression, &mut Environment::new());
        let Err(error) = result else {
            panic!("selection work escaped the invocation budget")
        };
        assert_eq!(error.kind, ErrorKind::StepsExhausted);
        assert_eq!(error.source, Some(expression.source));
        assert!(vm.remaining_steps() < 30);
        vm.budget.steps = 10_000;
        assert!(matches!(
            vm.eval(&expression, &mut Environment::new()).unwrap(),
            Flow::Value(Value::Type(Term::Primitive(Primitive::Bool)))
        ));
        assert!(vm.events().is_empty());
    }

    #[test]
    fn evaluating_selected_type_reports_missing_evidence_at_source() {
        let package = Package::default();
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let expression = value(projection(2));
        let Err(error) = vm.eval(&expression, &mut Environment::new()) else {
            panic!("missing selection accepted")
        };
        assert_eq!(error.kind, ErrorKind::UnmaterializedDispatch);
        assert_eq!(error.source, Some(expression.source));
    }

    #[test]
    fn callable_value_inputs_resolve_selected_types_without_changing_identity() {
        let selected = value(Term::Primitive(Primitive::Bool));
        let values = Values::from([(key(2), &selected)]);
        for input in [
            Term::FunctionValue {
                declaration: id(10),
                arguments: vec![projection(2)],
            },
            Term::ClosureSnapshot {
                factory: id(11),
                arguments: vec![projection(2)],
            },
        ] {
            let expected = match &input {
                Term::FunctionValue { declaration, .. } => Term::FunctionValue {
                    declaration: *declaration,
                    arguments: vec![Term::Primitive(Primitive::Bool)],
                },
                Term::ClosureSnapshot { factory, .. } => Term::ClosureSnapshot {
                    factory: *factory,
                    arguments: vec![Term::Primitive(Primitive::Bool)],
                },
                _ => unreachable!(),
            };
            assert_eq!(view(&input, &values).unwrap(), expected);
            assert_eq!(
                view(&input, &Values::default()).unwrap_err(),
                ErrorKind::UnmaterializedDispatch
            );
        }
    }

    #[test]
    fn callable_value_inputs_cannot_hide_work_from_view_budget() {
        for input in [
            Term::FunctionValue {
                declaration: id(10),
                arguments: vec![Term::Bool(true); 100],
            },
            Term::ClosureSnapshot {
                factory: id(11),
                arguments: vec![Term::Bool(true); 100],
            },
        ] {
            assert_eq!(
                normalize(&input, &Values::default(), &mut 3, 0).unwrap_err(),
                ErrorKind::StepsExhausted
            );
            assert_eq!(
                normalize(&input, &Values::default(), &mut 200, 0).unwrap(),
                input
            );
        }
    }

    fn id(local: u32) -> DeclarationId {
        DeclarationId { package: 1, local }
    }

    fn projection(member: u32) -> Term {
        Term::AssociatedType {
            origin: Box::new(nir::AssociatedTypeOrigin {
                interface: id(1),
                member: id(member),
            }),
            arguments: vec![],
            subject: Box::new(Term::Primitive(Primitive::Bool)),
        }
    }

    fn value(ty: Term) -> Expr {
        Expr {
            source: SourceRange { start: 0, end: 1 },
            ty: Term::Primitive(Primitive::Type),
            kind: K::TypeValue(ty),
        }
    }

    fn key(member: u32) -> (InterfaceInstance, Term, DeclarationId) {
        (
            InterfaceInstance {
                declaration: id(1),
                arguments: vec![],
            },
            Term::Primitive(Primitive::Bool),
            id(member),
        )
    }

    #[test]
    fn nested_selected_views_keep_opaque_heads_and_function_sorts() {
        let bool_type = Term::Primitive(Primitive::Bool);
        let selected = value(bool_type.clone());
        let values = Values::from([(key(2), &selected)]);
        let signature = Term::Function {
            parameters: vec![nir::Parameter {
                sort: nir::Sort::Runtime,
                ty: Term::Tuple(vec![projection(2)]),
            }],
            result: Box::new(projection(2)),
        };
        let expected = Term::Function {
            parameters: vec![nir::Parameter {
                sort: nir::Sort::Runtime,
                ty: Term::Tuple(vec![bool_type.clone()]),
            }],
            result: Box::new(bool_type.clone()),
        };
        assert_eq!(view(&signature, &values).unwrap(), expected);
        let opaque = Term::NormalForm {
            head: id(10),
            sort: nir::Sort::Type,
            arguments: vec![projection(2)],
        };
        assert!(!same(&opaque, &bool_type, &values));
        assert!(
            matches!(view(&opaque,&values).unwrap(),Term::NormalForm {head,..} if head==id(10))
        );
        assert!(!same(
            &signature,
            &Term::ComptimeFunction(Box::new(expected)),
            &values
        ));
    }

    #[test]
    fn selected_views_reject_missing_wrong_sort_and_cyclic_entries() {
        assert_eq!(
            view(&projection(2), &Values::default()).unwrap_err(),
            ErrorKind::UnmaterializedDispatch
        );
        let mut invalid = value(Term::Primitive(Primitive::Bool));
        invalid.ty = Term::Primitive(Primitive::Bool);
        assert_eq!(
            view(&projection(2), &Values::from([(key(2), &invalid)])).unwrap_err(),
            ErrorKind::Type
        );
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let a = value(projection(3));
                let b = value(projection(2));
                assert_eq!(
                    view(&projection(2), &Values::from([(key(2), &a), (key(3), &b)])).unwrap_err(),
                    ErrorKind::DepthExhausted
                );
                let good = value(Term::Primitive(Primitive::Bool));
                assert_eq!(
                    view(&projection(2), &Values::from([(key(2), &good)])).unwrap(),
                    Term::Primitive(Primitive::Bool)
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn predicate_views_preserve_connectives_and_recover_after_budget_failure() {
        use nir::program::TypePredicate as P;
        let boolean = Term::Primitive(Primitive::Bool);
        let character = Term::Primitive(Primitive::Char);
        let selected = value(boolean.clone());
        let values = Values::from([(key(2), &selected)]);
        let input = P::And(vec![
            P::Equal(projection(2), boolean.clone()),
            P::Not(Box::new(P::Equal(projection(2), character.clone()))),
        ]);
        let before = input.clone();
        assert_eq!(
            predicate(&input, &values, &mut 1, 0).unwrap_err(),
            ErrorKind::StepsExhausted
        );
        let expected = P::And(vec![
            P::Equal(boolean.clone(), boolean.clone()),
            P::Not(Box::new(P::Equal(boolean, character))),
        ]);
        let mut fuel = 100;
        assert_eq!(predicate(&input, &values, &mut fuel, 0).unwrap(), expected);
        assert!(fuel < 100);
        assert_eq!(input, before);
    }

    #[test]
    fn nominal_views_preserve_declaration_and_argument_identity() {
        let boolean = Term::Primitive(Primitive::Bool);
        let selected = value(boolean.clone());
        let values = Values::from([(key(2), &selected)]);
        let projected = Term::Nominal {
            declaration: id(20),
            arguments: vec![projection(2)],
        };
        let completed = Term::Nominal {
            declaration: id(20),
            arguments: vec![boolean.clone()],
        };
        assert!(same(&projected, &completed, &values));
        assert!(!same(
            &projected,
            &Term::Nominal {
                declaration: id(21),
                arguments: vec![boolean.clone()]
            },
            &values
        ));
        assert!(!same(
            &projected,
            &Term::Nominal {
                declaration: id(20),
                arguments: vec![Term::Primitive(Primitive::Char)]
            },
            &values
        ));
        let opaque = Term::Nominal {
            declaration: id(20),
            arguments: vec![Term::NormalForm {
                head: id(22),
                sort: nir::Sort::Type,
                arguments: vec![boolean],
            }],
        };
        assert!(!same(&projected, &opaque, &values));
    }

    #[test]
    fn selected_error_views_resolve_labels_success_and_missing_evidence() {
        let boolean = Term::Primitive(Primitive::Bool);
        let character = Term::Primitive(Primitive::Char);
        let label = value(boolean.clone());
        let success = value(Term::error_result(vec![character.clone()], boolean.clone()));
        let values = Values::from([(key(2), &label), (key(3), &success)]);
        let input = Term::error_result(vec![projection(2), boolean.clone()], projection(3));
        let expected = Term::error_result(vec![boolean.clone(), character], boolean);
        assert_eq!(view(&input, &values).unwrap(), expected);
        assert!(same(&input, &expected, &values));
        assert_eq!(
            view(&input, &Values::default()).unwrap_err(),
            ErrorKind::UnmaterializedDispatch
        );
        assert_eq!(
            normalize(&input, &values, &mut 0, 0).unwrap_err(),
            ErrorKind::StepsExhausted
        );
    }

    #[test]
    fn selected_frozen_success_flattens_only_with_matching_domain() {
        let boolean = Term::Primitive(Primitive::Bool);
        let character = Term::Primitive(Primitive::Char);
        let inner_type = Term::error_result(vec![character.clone()], boolean.clone());
        let selected = value(inner_type.clone());
        let values = Values::from([(key(2), &selected)]);
        let inner = Term::ErrorValue {
            ty: Box::new(inner_type.clone()),
            label: Some(Box::new(character.clone())),
            value: Box::new(Term::Char('x')),
        };
        let input = Term::ErrorValue {
            ty: Box::new(Term::error_result(vec![boolean.clone()], projection(2))),
            label: None,
            value: Box::new(inner.clone()),
        };
        let expected = Term::ErrorValue {
            ty: Box::new(Term::error_result(
                vec![boolean.clone(), character.clone()],
                boolean.clone(),
            )),
            label: Some(Box::new(character)),
            value: Box::new(Term::Char('x')),
        };
        assert_eq!(view(&input, &values).unwrap(), expected);
        let wrong = value(boolean);
        assert_eq!(
            view(&input, &Values::from([(key(2), &wrong)])).unwrap_err(),
            ErrorKind::Type
        );
    }
}
