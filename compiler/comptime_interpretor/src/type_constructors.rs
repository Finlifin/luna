//! Both execution carriers use the same Type construction contracts.
use super::*;
use comptime_compiler::type_constructors::Kind;

impl Interpreter<'_> {
    pub(super) fn prepare_bitvec_type(
        &self,
        input: &Term,
        output: &Term,
        source: SourceRange,
    ) -> Result<(), Error> {
        let expected = if *input == Term::Primitive(Primitive::Never) {
            Primitive::Never
        } else {
            Primitive::Type
        };
        if *output != Term::Primitive(expected)
            || !matches!(
                input,
                Term::Primitive(Primitive::Integer | Primitive::Never)
            )
        {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        }
        Ok(())
    }

    pub(super) fn complete_bitvec_type(
        &mut self,
        width: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        let Value::Integer(width) = width else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        self.integer_operation(Some(source), |budget| {
            budget.consume(width.bit_len().div_ceil(32).saturating_add(1))
        })?;
        let width = width
            .to_u128()
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| self.failure(ErrorKind::InvalidBitWidth, Some(source)))?;
        Ok(Value::Type(Term::Primitive(Primitive::BitVec(width))))
    }

    pub(super) fn eval_bit_vec_type(
        &mut self,
        expr: &Expr,
        environment: &mut Environment,
    ) -> Result<Flow, Error> {
        let K::BitVecType(width) = &expr.kind else {
            unreachable!()
        };
        self.prepare_bitvec_type(&width.ty, &expr.ty, expr.source)?;
        let width = value!(self.eval(width, environment));
        self.complete_bitvec_type(width, expr.source)
            .map(Flow::Value)
    }

    pub(super) fn prepare_type_constructor(
        &mut self,
        kind: &Kind,
        ty: &Term,
        inputs: &[&Term],
        source: SourceRange,
    ) -> Result<(), Error> {
        let expected = if inputs
            .iter()
            .any(|ty| **ty == Term::Primitive(Primitive::Never))
        {
            Primitive::Never
        } else {
            Primitive::Type
        };
        if *ty != Term::Primitive(expected)
            || inputs
                .iter()
                .any(|ty| !matches!(**ty, Term::Primitive(Primitive::Type | Primitive::Never)))
        {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        }
        self.integer_operation(Some(source), |budget| {
            budget.consume(inputs.len().saturating_add(1))
        })?;
        let valid = match kind {
            Kind::Function { parameters, .. } => parameters.len() == inputs.len(),
            Kind::Result => inputs.len() == 2,
            Kind::Optional | Kind::Pointer => inputs.len() == 1,
            Kind::Closure => !inputs.is_empty(),
            Kind::TraitObject(_) => true,
        };
        if !valid {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        }
        Ok(())
    }

    pub(super) fn check_type_constructor_input(
        &mut self,
        kind: &Kind,
        index: usize,
        count: usize,
        value: Value,
        source: SourceRange,
    ) -> Result<Term, Error> {
        let ty = self.type_identity_term(value, source)?;
        self.check_type_description(&ty, Some(source))?;
        let valid = match kind {
            Kind::Result if index == 0 => matches!(ty.callable_signature(), Term::Function { .. }),
            Kind::Closure if count > 1 && index + 1 == count => matches!(
                ty,
                Term::Function { .. }
                    | Term::ComptimeFunction(_)
                    | Term::UnsafeFunction(_)
                    | Term::PureFunction(_)
                    | Term::TraitObject { .. }
            ),
            Kind::Pointer => !matches!(
                ty,
                Term::Primitive(
                    Primitive::Type
                        | Primitive::Object
                        | Primitive::Integer
                        | Primitive::Float
                        | Primitive::Unit
                        | Primitive::MemoryView
                        | Primitive::MemoryEffect
                ) | Term::Lift(_)
                    | Term::ComptimeFunction(_)
                    | Term::NormalFormFunction(_, _)
                    | Term::ClosureContextType
                    | Term::EffectRowType
                    | Term::ErrorRowType
                    | Term::ReachabilityType
                    | Term::AnyType
            ),
            _ => true,
        };
        if !valid {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        }
        Ok(ty)
    }

    pub(super) fn complete_type_constructor(
        &mut self,
        kind: &Kind,
        mut inputs: Vec<Term>,
        source: SourceRange,
    ) -> Result<Value, Error> {
        if let Kind::Function {
            comptime,
            parameters,
        } = kind
        {
            let before = usize::try_from(self.budget.steps).unwrap_or(usize::MAX);
            let mut fuel = before;
            let result = nir::callable_types::from_outer(inputs, parameters, *comptime, &mut fuel);
            self.budget.steps -= (before - fuel) as u64;
            return result.map(Value::Type).map_err(|error| {
                self.failure(
                    if matches!(error, nir::type_computations::Error::Budget) {
                        ErrorKind::StepsExhausted
                    } else {
                        ErrorKind::Type
                    },
                    Some(source),
                )
            });
        }
        if let Kind::Result = kind {
            let output = inputs
                .pop()
                .ok_or_else(|| self.failure(ErrorKind::Type, Some(source)))?;
            let input = inputs
                .pop()
                .ok_or_else(|| self.failure(ErrorKind::Type, Some(source)))?;
            let before = usize::try_from(self.budget.steps).unwrap_or(usize::MAX);
            let mut fuel = before;
            let result = nir::callable_types::with_result_from_outer(input, output, &mut fuel);
            self.budget.steps -= (before - fuel) as u64;
            return result.map(Value::Type).map_err(|error| {
                self.failure(
                    if matches!(error, nir::type_computations::Error::Budget) {
                        ErrorKind::StepsExhausted
                    } else {
                        ErrorKind::Type
                    },
                    Some(source),
                )
            });
        }
        let failure = || self.failure(ErrorKind::Type, Some(source));
        let ty = match kind {
            Kind::Function { .. } | Kind::Result => unreachable!(),
            Kind::Optional => Term::Optional(Box::new(inputs.pop().ok_or_else(failure)?)),
            Kind::Pointer => Term::Pointer(Box::new(inputs.pop().ok_or_else(failure)?)),
            Kind::Closure => {
                let signature = inputs.pop().ok_or_else(failure)?;
                if inputs.is_empty() {
                    signature
                } else {
                    Term::Closure {
                        environment: inputs,
                        signature: Box::new(signature),
                    }
                }
            }
            Kind::TraitObject(interface) => Term::TraitObject {
                interface: *interface,
                arguments: inputs,
            },
        };
        Ok(Value::Type(ty))
    }

    pub(super) fn eval_type_constructor(
        &mut self,
        expr: &Expr,
        environment: &mut Environment,
    ) -> Result<Flow, Error> {
        let (kind, fields): (_, Vec<&Expr>) = match &expr.kind {
            K::FunctionType {
                comptime,
                comptime_parameters,
                parameters,
            } => (
                Kind::Function {
                    comptime: *comptime,
                    parameters: comptime_parameters.clone(),
                },
                parameters.iter().collect(),
            ),
            K::FunctionResultType { signature, result } => (Kind::Result, vec![signature, result]),
            K::OptionalType(inner) => (Kind::Optional, vec![inner]),
            K::PointerType(inner) => (Kind::Pointer, vec![inner]),
            K::TraitObjectType {
                interface,
                arguments,
            } => (Kind::TraitObject(*interface), arguments.iter().collect()),
            K::ClosureType {
                environment,
                signature,
            } => (
                Kind::Closure,
                environment
                    .iter()
                    .chain(std::iter::once(signature.as_ref()))
                    .collect(),
            ),
            _ => unreachable!(),
        };
        let domains: Vec<_> = fields.iter().map(|field| &field.ty).collect();
        self.prepare_type_constructor(&kind, &expr.ty, &domains, expr.source)?;
        let mut inputs = Vec::with_capacity(fields.len());
        for (index, field) in fields.iter().enumerate() {
            let value = value!(self.eval(field, environment));
            inputs.push(self.check_type_constructor_input(
                &kind,
                index,
                fields.len(),
                value,
                field.source,
            )?);
        }
        self.complete_type_constructor(&kind, inputs, expr.source)
            .map(Flow::Value)
    }
}

#[cfg(test)]
#[path = "bitvec_type_tests.rs"]
mod bitvec_type_tests;
