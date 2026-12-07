//! Scalar and metadata observations kept outside the recursive dispatcher.
use super::*;

impl Interpreter<'_> {
    pub(super) fn check_build_metadata(&self, source: SourceRange) -> Result<(), Error> {
        if !self.comptime_only {
            return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
        }
        Ok(())
    }

    pub(super) fn read_build_metadata(
        &mut self,
        owner: u64,
        output: &Term,
        entries: &[comptime_compiler::metadata::Entry],
        selector: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        let Value::String(alias) = selector else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        for (name, provider, value) in entries {
            self.integer_operation(Some(source), |budget| {
                budget.consume(name.len().min(alias.len()).saturating_add(1))
            })?;
            if name == alias.as_ref() {
                let value = value.as_ref().ok_or_else(|| {
                    self.failure(
                        ErrorKind::BuildMetadataUnavailable {
                            owner,
                            provider: Some(*provider),
                            alias: alias.to_string(),
                        },
                        Some(source),
                    )
                })?;
                return self
                    .decode_immutable_input(value, output)
                    .map_err(|mut error| {
                        error.source = Some(source);
                        error
                    });
            }
        }
        Err(self.failure(
            ErrorKind::BuildMetadataUnavailable {
                owner,
                provider: None,
                alias: alias.to_string(),
            },
            Some(source),
        ))
    }

    pub(super) fn eval_build_metadata(
        &mut self,
        expr: &Expr,
        environment: &mut Environment,
    ) -> Result<Flow, Error> {
        let K::BuildMetadata {
            owner,
            selector,
            entries,
        } = &expr.kind
        else {
            unreachable!()
        };
        self.check_build_metadata(expr.source)?;
        let selector = value!(self.eval(selector, environment));
        self.read_build_metadata(*owner, &expr.ty, entries, selector, expr.source)
            .map(Flow::Value)
    }

    pub(super) fn eval_observation(
        &mut self,
        expr: &Expr,
        environment: &mut Environment,
    ) -> Result<Flow, Error> {
        use comptime_compiler::observations::{Kind as O, Observation};
        let (kind, operand) = match &expr.kind {
            K::NewtypeRepresentation(operand) => (O::NewtypeRepresentation, operand.as_ref()),
            K::DefinitionAttributes(operand) => (O::DefinitionAttributes, operand.as_ref()),
            K::StructFieldTypes(operand) => (O::StructFields { names: false }, operand.as_ref()),
            K::StructFieldNames(operand) => (O::StructFields { names: true }, operand.as_ref()),
            K::RecordFieldTypes(operand) => (O::RecordFields { names: false }, operand.as_ref()),
            K::RecordFieldNames(operand) => (O::RecordFields { names: true }, operand.as_ref()),
            K::ReflectCallable(operand) => (O::CallableReflection, operand.as_ref()),
            K::TypeId(operand) => (O::TypeId, operand.as_ref()),
            K::TypeName(operand) => (O::TypeName, operand.as_ref()),
            K::EnumStructure { subject, query } => (O::EnumStructure(*query), subject.as_ref()),
            K::StructFieldSpans(operand) => (O::StructFieldSpans, operand.as_ref()),
            K::StructFieldAttributes(operand) => (O::StructFieldAttributes, operand.as_ref()),
            K::RecordFieldSpans(operand) => (O::RecordFieldSpans, operand.as_ref()),
            K::DeclarationSpan(operand) => (O::DeclarationSpan, operand.as_ref()),
            K::EnumVariantSpans(operand) => (O::EnumVariantSpans, operand.as_ref()),
            K::EnumVariantAttributes(operand) => (O::EnumVariantAttributes, operand.as_ref()),
            K::EnumVariantFieldSpans(operand) => (O::EnumVariantFieldSpans, operand.as_ref()),
            K::ComptimeEnumVariantIndex(operand) => (O::ComptimeEnumVariantIndex, operand.as_ref()),
            K::ComptimeEnumVariantFieldValues(operand) => {
                (O::ComptimeEnumVariantFieldValues, operand.as_ref())
            }
            K::EnumName(operand) => (O::EnumName, operand.as_ref()),
            K::SymbolName(operand) => (O::SymbolName, operand.as_ref()),
            K::TextQuery { subject, query } => (O::Text(*query), subject.as_ref()),
            K::TypeLayout { query, operand } => (O::TypeLayout(*query), operand.as_ref()),
            K::ImplicitQuery { kind, operand } => (O::ImplicitQuery(*kind), operand.as_ref()),
            K::TupleLen(operand) => (O::TupleLen, operand.as_ref()),
            K::TupleElem(operand) => (O::TupleElem, operand.as_ref()),
            K::BoundedStackBytes(operand) => (O::BoundedStackBytes, operand.as_ref()),
            K::CompileError(operand) => (O::CompileError, operand.as_ref()),
            K::EmitDiagnostic(operand) => (O::EmitDiagnostic, operand.as_ref()),
            _ => unreachable!("observation dispatcher"),
        };
        let observation = Observation {
            kind,
            input: &operand.ty,
            output: &expr.ty,
            operand_source: operand.source,
        };
        self.check_observation(&observation, expr.source)?;
        let value = value!(self.eval(operand, environment));
        self.observe_value(&observation, value, expr.source)
            .map(Flow::Value)
    }

    pub(super) fn check_observation(
        &self,
        observation: &comptime_compiler::observations::Observation<impl std::borrow::Borrow<Term>>,
        source: SourceRange,
    ) -> Result<(), Error> {
        use comptime_compiler::observations::Kind as O;
        let input: &Term = observation.input.borrow();
        let output: &Term = observation.output.borrow();
        match observation.kind {
            O::StructFieldSpans
            | O::StructFieldAttributes
            | O::RecordFieldSpans
            | O::DeclarationSpan
            | O::EnumVariantSpans
            | O::EnumVariantAttributes
            | O::EnumVariantFieldSpans
            | O::ComptimeEnumVariantIndex
            | O::ComptimeEnumVariantFieldValues => {
                self.check_field_reflection_observation(observation.kind, input, output, source)?
            }
            O::EnumStructure(nir::program::EnumStructureQuery::BitEncoding(query)) => {
                use nir::program::EnumBitQuery as B;
                if !self.comptime_only {
                    return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
                }
                let never = Term::Primitive(Primitive::Never);
                let integer = Term::Primitive(Primitive::Integer);
                let valid = match query {
                    B::Width => *output == integer,
                    B::BaseType => {
                        *output == Term::Optional(Box::new(Term::Primitive(Primitive::Type)))
                    }
                    B::Masks | B::Values => self.list_element(output) == Some(&integer),
                    B::Offsets => {
                        self.list_element(output)
                            .and_then(|ty| self.list_element(ty))
                            == Some(&integer)
                    }
                };
                if (*input == never && *output != never)
                    || (*input != never && (*input != Term::Primitive(Primitive::Type) || !valid))
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::NewtypeRepresentation => {
                if !self.comptime_only {
                    return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
                }
                let type_ty = Term::Primitive(Primitive::Type);
                let never = Term::Primitive(Primitive::Never);
                if !((*input == type_ty && *output == type_ty)
                    || (*input == never && *output == never))
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::DefinitionAttributes | O::CallableReflection => {
                if !self.comptime_only {
                    return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
                }
                let never = Term::Primitive(Primitive::Never);
                let expected = if *input == never {
                    never.clone()
                } else {
                    Term::Primitive(Primitive::Object)
                };
                if *output != expected
                    || (matches!(observation.kind, O::CallableReflection)
                        && *input != never
                        && *input != Term::Primitive(Primitive::Type))
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::TypeId => {
                if !self.comptime_only {
                    return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
                }
                let never = Term::Primitive(Primitive::Never);
                let expected = if *input == never {
                    never.clone()
                } else {
                    Term::Primitive(Primitive::U128)
                };
                if *output != expected
                    || (*input != never && *input != Term::Primitive(Primitive::Type))
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::TypeName => {
                if !self.comptime_only {
                    return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
                }
                let never = Term::Primitive(Primitive::Never);
                let expected = if *input == never {
                    never.clone()
                } else {
                    Term::Primitive(Primitive::Str)
                };
                if *output != expected
                    || (*input != never && *input != Term::Primitive(Primitive::Type))
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::StructFields { .. } | O::RecordFields { .. } | O::EnumStructure(_) => {
                if !self.comptime_only {
                    return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
                }
                let never = Term::Primitive(Primitive::Never);
                let element = Term::Primitive(match observation.kind {
                    O::StructFields { names: false }
                    | O::RecordFields { names: false }
                    | O::EnumStructure(nir::program::EnumStructureQuery::FieldTypes) => {
                        Primitive::Type
                    }
                    _ => Primitive::Symbol,
                });
                let result_element = self.list_element(output);
                let expected_element = match observation.kind {
                    O::EnumStructure(query)
                        if !matches!(
                            query,
                            nir::program::EnumStructureQuery::Shapes
                                | nir::program::EnumStructureQuery::SymbolValues
                        ) =>
                    {
                        result_element.and_then(|ty| self.list_element(ty))
                    }
                    _ => result_element,
                };
                if (*input != Term::Primitive(Primitive::Type) && *input != never)
                    || (*input == never && *output != never)
                    || (*input != never && expected_element != Some(&element))
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }

            O::EnumName => {
                if *output != Term::Primitive(Primitive::Str)
                    || !matches!(*input, Term::Nominal { .. })
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
                let Term::Nominal { declaration, .. } = input else {
                    unreachable!()
                };
                let is_enum = if self.graph.is_some() {
                    matches!(self.concrete_nominal(input), Some(ConcreteNominal::Enum(_)))
                } else {
                    self.enums.contains_key(declaration)
                };
                if !is_enum {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::SymbolName => {
                let never = Term::Primitive(Primitive::Never);
                let expected = if *input == never {
                    never.clone()
                } else {
                    Term::Primitive(Primitive::Str)
                };
                if *output != expected
                    || (*input != never && *input != Term::Primitive(Primitive::Symbol))
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::Text(query) => {
                if !query.validate(input, output) {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::TypeLayout(nir::TypeLayoutQuery::FieldOffset) => {
                let never = Term::Primitive(Primitive::Never);
                let expected = match input {
                    Term::Tuple(items) if items.len() == 2 => {
                        let (a, b) = (&items[0], &items[1]);
                        if *a != Term::Primitive(Primitive::Type) && *a != never {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        }
                        if *b != Term::Primitive(Primitive::Symbol) && *b != never {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        }
                        if *a == never || *b == never {
                            never.clone()
                        } else {
                            Term::Primitive(Primitive::Usize)
                        }
                    }
                    _ if *input == never => never.clone(),
                    _ => return Err(self.failure(ErrorKind::Type, Some(source))),
                };
                if *output != expected {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::TypeLayout(query) => {
                let never = Term::Primitive(Primitive::Never);
                let expected = if *input == never {
                    never.clone()
                } else {
                    query.return_type()
                };
                if *output != expected
                    || (*input != never && *input != Term::Primitive(Primitive::Type))
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::ImplicitQuery(kind) => {
                use nir::program::ImplicitQueryKind as IQ;
                if !self.comptime_only {
                    return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
                }
                let never = Term::Primitive(Primitive::Never);
                if *input == never {
                    if *output != never {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    }
                    return Ok(());
                }
                if !matches!(
                    input,
                    Term::Nominal { arguments, .. } if arguments.is_empty()
                ) {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
                let valid = match kind {
                    IQ::Caller | IQ::Module | IQ::Package | IQ::File => {
                        *output == Term::Primitive(Primitive::Str)
                    }
                    IQ::Line => *output == Term::Primitive(Primitive::U32),
                    IQ::SourceSpan => matches!(
                        output,
                        Term::Nominal { arguments, .. } if arguments.is_empty()
                    ),
                };
                if !valid {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::TupleLen => {
                let never = Term::Primitive(Primitive::Never);
                let expected = if *input == never {
                    never.clone()
                } else {
                    Term::Optional(Box::new(Term::Primitive(Primitive::Usize)))
                };
                if *output != expected
                    || (*input != never && *input != Term::Primitive(Primitive::Type))
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::TupleElem => {
                let never = Term::Primitive(Primitive::Never);
                let expected_input = Term::Tuple(vec![
                    Term::Primitive(Primitive::Type),
                    Term::Primitive(Primitive::Usize),
                ]);
                let expected = if *input == never {
                    never.clone()
                } else {
                    Term::Optional(Box::new(Term::Primitive(Primitive::Type)))
                };
                if *output != expected || (*input != never && *input != expected_input) {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::BoundedStackBytes => {
                let never = Term::Primitive(Primitive::Never);
                let expected = if *input == never {
                    never.clone()
                } else {
                    Term::Optional(Box::new(Term::Primitive(Primitive::Usize)))
                };
                if *output != expected {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::CompileError => {
                let never = Term::Primitive(Primitive::Never);
                if *output != never
                    || (*input != never && *input != Term::Primitive(Primitive::Str))
                {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
            O::EmitDiagnostic => {
                let never = Term::Primitive(Primitive::Never);
                let expected_input = Term::Tuple(vec![
                    Term::Primitive(Primitive::U8),
                    Term::Primitive(Primitive::Str),
                    Term::Primitive(Primitive::Str),
                    Term::Primitive(Primitive::Usize),
                    Term::Primitive(Primitive::Usize),
                ]);
                let expected = if *input == never {
                    never.clone()
                } else {
                    Term::Primitive(Primitive::Void)
                };
                if *output != expected || (*input != never && *input != expected_input) {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                }
            }
        }
        Ok(())
    }

    fn observe_definition_attributes(
        &mut self,
        value: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        // A supplied nominal or normal form already identifies its declaration.
        // Only a projection at the root needs to ask for a selected Type.
        let declaration = match value {
            Value::Type(ty) => {
                let ty = if matches!(ty, Term::AssociatedType { .. }) {
                    self.selected_type_view(&ty, Some(source))?
                } else {
                    ty
                };
                match ty {
                    Term::Nominal { declaration, .. } => Some(declaration),
                    Term::NormalForm {
                        head,
                        sort: nir::Sort::Type,
                        ..
                    } => Some(head),
                    Term::Rigid { .. } | Term::Hole { .. } | Term::Bound { .. } => {
                        return Err(self.failure(ErrorKind::TypeContractUnresolved, Some(source)));
                    }
                    _ if ty.sort() == nir::Sort::Type => None,
                    _ => return Err(self.failure(ErrorKind::Type, Some(source))),
                }
            }
            Value::TypeParameter(_) | Value::AbstractValue { .. } | Value::Description(_) => {
                return Err(self.failure(ErrorKind::TypeContractUnresolved, Some(source)));
            }
            Value::Function(id)
            | Value::FunctionInstance {
                declaration: id, ..
            } => Some(id),
            Value::IirCallable(handle) => Some(handle.key.declaration),
            _ => return Err(self.failure(ErrorKind::Type, Some(source))),
        };
        if let Some(id) = declaration {
            let world = self
                .declaration_world
                .ok_or_else(|| self.failure(ErrorKind::TypeContractUnresolved, Some(source)))?;
            let table = &world.definition_attributes;
            let cost = u64::from(usize::BITS - table.len().leading_zeros()) + 1;
            self.budget.steps = self
                .budget
                .steps
                .checked_sub(cost)
                .ok_or_else(|| self.failure(ErrorKind::StepsExhausted, Some(source)))?;
            let supplied;
            let payload = match table.lookup(id) {
                Ok(frozen) => frozen,
                Err(target) => {
                    match self.attribute_resolver.as_ref().ok_or_else(|| {
                        self.failure(ErrorKind::PendingDefinitionAttributes(target), Some(source))
                    })? {
                        source_values::Resolver::Value(resolver) => {
                            supplied = host_budget::checked(
                                &mut self.budget.steps,
                                Some(source),
                                |fuel| resolver(target, fuel),
                            )?;
                        }
                        source_values::Resolver::Source(resolver) => {
                            let known = |id| {
                                self.structs.contains_key(&id)
                                    || self.enums.contains_key(&id)
                                    || self.newtypes.contains_key(&id)
                            };
                            let delivery = host_budget::checked(
                                &mut self.budget.steps,
                                Some(source),
                                |fuel| resolver(target, &known, fuel),
                            )?;
                            let Some(delivery) = delivery else {
                                return Ok(Value::Object(Object::from_entries(Vec::new())));
                            };
                            return delivery
                                .decode(self, &Term::Primitive(Primitive::Object))
                                .map_err(|mut e| {
                                    e.source = Some(source);
                                    e
                                });
                        }
                    }
                    supplied.as_deref()
                }
            };
            if let Some(frozen) = payload {
                return self
                    .decode_immutable_input(frozen, &Term::Primitive(Primitive::Object))
                    .map_err(|mut error| {
                        error.source = Some(source);
                        error
                    });
            }
        }
        Ok(Value::Object(Object::from_entries(vec![])))
    }

    pub(super) fn observe_value(
        &mut self,
        observation: &comptime_compiler::observations::Observation<impl std::borrow::Borrow<Term>>,
        value: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        use comptime_compiler::observations::Kind as O;
        let input: &Term = observation.input.borrow();
        let output: &Term = observation.output.borrow();
        match observation.kind {
            O::NewtypeRepresentation => {
                let Value::Type(subject) = value else {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                };
                self.reflect_newtype(&subject)
                    .map(|view| Value::Type(view.representation))
                    .map_err(|mut error| {
                        error.source = Some(source);
                        error
                    })
            }
            O::DefinitionAttributes => self.observe_definition_attributes(value, source),
            O::StructFields { names } => self.observe_struct_fields(value, output, names, source),
            O::RecordFields { names } => self.observe_record_fields(value, output, names, source),
            O::CallableReflection => self.observe_callable(value, source),
            O::TypeId => self.observe_type_id(value, source),
            O::TypeName => self.observe_type_name(value, source),
            O::EnumStructure(query) => self.observe_enum_structure(value, output, query, source),
            O::StructFieldSpans
            | O::StructFieldAttributes
            | O::RecordFieldSpans
            | O::DeclarationSpan
            | O::EnumVariantSpans
            | O::EnumVariantAttributes
            | O::EnumVariantFieldSpans
            | O::ComptimeEnumVariantIndex
            | O::ComptimeEnumVariantFieldValues => {
                self.observe_field_reflection_query(observation.kind, value, output, Some(source))
            }
            O::EnumName => {
                self.check_value_type(&value, input, Some(source))?;
                self.retain_residual(observation.operand_source, &value)?;
                let Value::Variant {
                    declaration,
                    index,
                    arguments,
                    ..
                } = value
                else {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                };
                let definition = if self.graph.is_some() {
                    let subject = Term::Nominal {
                        declaration,
                        arguments,
                    };
                    match self.concrete_nominal_metered(&subject)? {
                        Some(ConcreteNominal::Enum(definition)) => Some(definition),
                        _ => None,
                    }
                } else {
                    self.enums.get(&declaration).cloned()
                };
                let name = definition
                    .as_ref()
                    .and_then(|definition| definition.variants.get(index))
                    .map(|variant| variant.name.as_str())
                    .ok_or_else(|| self.failure(ErrorKind::Type, Some(source)))?;
                self.budget.steps = self
                    .budget
                    .steps
                    .checked_sub(name.len() as u64)
                    .ok_or_else(|| self.failure(ErrorKind::StepsExhausted, Some(source)))?;
                Ok(Value::String(name.into()))
            }
            O::SymbolName => {
                let Value::Symbol(name) = value else {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                };
                Ok(Value::String(name))
            }
            O::Text(query) => {
                let Value::Tuple(values) = value else {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                };
                if query == nir::program::TextQueryKind::FromChar {
                    let [Value::Char(ch)] = values.as_slice() else {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    };
                    let mut buf = [0u8; 4];
                    let encoded = ch.encode_utf8(&mut buf);
                    self.budget.steps = self
                        .budget
                        .steps
                        .checked_sub(encoded.len() as u64)
                        .ok_or_else(|| self.failure(ErrorKind::StepsExhausted, Some(source)))?;
                    return Ok(Value::String(encoded.into()));
                }
                let text = match values.first() {
                    Some(Value::String(text)) if !query.is_symbol() => text,
                    Some(Value::Symbol(text)) if query.is_symbol() => text,
                    _ => return Err(self.failure(ErrorKind::Type, Some(source))),
                };
                match query {
                    nir::program::TextQueryKind::ByteLength
                    | nir::program::TextQueryKind::SymbolByteLength
                        if values.len() == 1 =>
                    {
                        Ok(Value::UnsignedInteger(text.len() as u128))
                    }
                    nir::program::TextQueryKind::Byte | nir::program::TextQueryKind::SymbolByte
                        if values.len() == 2 =>
                    {
                        let Value::UnsignedInteger(index) = values[1] else {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        };
                        if index > u64::MAX as u128 {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        }
                        let byte = usize::try_from(index)
                            .ok()
                            .and_then(|index| text.as_bytes().get(index));
                        Ok(Value::Optional {
                            ty: output.clone(),
                            value: byte
                                .map(|byte| Box::new(Value::UnsignedInteger(u128::from(*byte)))),
                        })
                    }
                    nir::program::TextQueryKind::Slice if values.len() == 3 => {
                        let (Value::UnsignedInteger(start), Value::UnsignedInteger(end)) =
                            (&values[1], &values[2])
                        else {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        };
                        if *start > u64::MAX as u128 || *end > u64::MAX as u128 {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        }
                        let sliced = (|| {
                            let start = usize::try_from(*start).ok()?;
                            let end = usize::try_from(*end).ok()?;
                            if start > end
                                || end > text.len()
                                || !text.is_char_boundary(start)
                                || !text.is_char_boundary(end)
                            {
                                return None;
                            }
                            Some(&text[start..end])
                        })();
                        let sliced = match sliced {
                            Some(slice) => {
                                self.budget.steps = self
                                    .budget
                                    .steps
                                    .checked_sub(slice.len() as u64)
                                    .ok_or_else(|| {
                                        self.failure(ErrorKind::StepsExhausted, Some(source))
                                    })?;
                                Some(Box::new(Value::String(slice.into())))
                            }
                            None => None,
                        };
                        Ok(Value::Optional {
                            ty: output.clone(),
                            value: sliced,
                        })
                    }
                    nir::program::TextQueryKind::Concat if values.len() == 2 => {
                        let Value::String(other) = &values[1] else {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        };
                        let total_len = text.len().saturating_add(other.len()) as u64;
                        self.budget.steps =
                            self.budget.steps.checked_sub(total_len).ok_or_else(|| {
                                self.failure(ErrorKind::StepsExhausted, Some(source))
                            })?;
                        Ok(Value::String(format!("{text}{other}").into()))
                    }
                    _ => Err(self.failure(ErrorKind::Type, Some(source))),
                }
            }
            O::TypeLayout(query) => self.observe_type_layout(query, value, source),
            O::ImplicitQuery(kind) => {
                use nir::program::ImplicitQueryKind as IQ;
                let Some(site) = self.implicit_call_site.clone() else {
                    return Err(self.failure(ErrorKind::MissingImplicitCallSite, Some(source)));
                };
                match kind {
                    IQ::Caller | IQ::Module | IQ::Package => {
                        let Value::Record { fields, .. } = value else {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        };
                        let idx = match kind {
                            IQ::Package => 0,
                            IQ::Module => 1,
                            IQ::Caller => 2,
                            _ => unreachable!(),
                        };
                        let Some(Value::String(s)) = fields.get(idx) else {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        };
                        Ok(Value::String(Arc::clone(s)))
                    }
                    IQ::File | IQ::Line | IQ::SourceSpan => {
                        let Value::Record { fields, .. } = value else {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        };
                        if !fields.is_empty() {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        }
                        match kind {
                            IQ::File => Ok(Value::String(site.file)),
                            IQ::Line => Ok(Value::UnsignedInteger(u128::from(site.line))),
                            IQ::SourceSpan => {
                                let Term::Nominal {
                                    declaration,
                                    arguments,
                                } = output
                                else {
                                    return Err(self.failure(ErrorKind::Type, Some(source)));
                                };
                                Ok(Value::Record {
                                    arguments: arguments.clone(),
                                    declaration: *declaration,
                                    fields: vec![
                                        Value::String(site.file),
                                        Value::UnsignedInteger(u128::from(site.byte_start)),
                                        Value::UnsignedInteger(u128::from(site.byte_end)),
                                        Value::SignedInteger(site.expansion_id),
                                    ],
                                })
                            }
                            _ => unreachable!(),
                        }
                    }
                }
            }
            O::TupleLen => self.observe_tuple_len(value, observation.output.borrow(), source),
            O::TupleElem => self.observe_tuple_elem(value, observation.output.borrow(), source),
            O::BoundedStackBytes => {
                self.observe_bounded_stack_bytes(value, observation.output.borrow(), source)
            }
            O::CompileError => {
                let Value::String(message) = value else {
                    return Err(self.failure(ErrorKind::Type, Some(source)));
                };
                Err(self.failure(
                    ErrorKind::CustomDiagnostic(message.to_string()),
                    Some(source),
                ))
            }
            O::EmitDiagnostic => self.observe_emit_diagnostic(value, source),
        }
    }

    fn observe_tuple_fields(
        &mut self,
        type_val: Value,
        source: SourceRange,
    ) -> Result<Option<Vec<Term>>, Error> {
        let subject = self.type_identity_term(type_val, source)?;
        let subject = self.selected_type_view(&subject, Some(source))?;
        match &subject {
            Term::Tuple(elems) => Ok(Some(elems.clone())),
            Term::NormalForm { .. } => {
                Ok(nir::normal_forms::registered_tuple_fields(&subject, |id| {
                    self.normal_forms.get(&id)
                })
                .map(<[Term]>::to_vec))
            }
            Term::Rigid { .. } | Term::Hole { .. } | Term::Bound { .. } => {
                Err(self.failure(ErrorKind::TypeContractUnresolved, Some(source)))
            }
            _ => Ok(None),
        }
    }

    fn observe_tuple_len(
        &mut self,
        value: Value,
        output_ty: &Term,
        source: SourceRange,
    ) -> Result<Value, Error> {
        let count = self.observe_tuple_fields(value, source)?.map(|f| f.len());
        Ok(Value::Optional {
            ty: output_ty.clone(),
            value: count.map(|len| Box::new(Value::UnsignedInteger(len as u128))),
        })
    }

    fn observe_tuple_elem(
        &mut self,
        value: Value,
        output_ty: &Term,
        source: SourceRange,
    ) -> Result<Value, Error> {
        let Value::Tuple(items) = value else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        let [type_val, index_val]: [Value; 2] = items
            .try_into()
            .map_err(|_| self.failure(ErrorKind::Type, Some(source)))?;
        let Value::UnsignedInteger(raw_index) = index_val else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        let index = usize::try_from(raw_index).ok();
        let elem = self
            .observe_tuple_fields(type_val, source)?
            .and_then(|fields| index.and_then(|i| fields.into_iter().nth(i)));
        Ok(Value::Optional {
            ty: output_ty.clone(),
            value: elem.map(|ty| Box::new(Value::Type(ty))),
        })
    }

    fn observe_bounded_stack_bytes(
        &mut self,
        value: Value,
        output_ty: &Term,
        _source: SourceRange,
    ) -> Result<Value, Error> {
        let bound = if let Some(package) = self.declaration_world {
            let entry = match &value {
                Value::Function(decl) => Some((*decl, &[][..])),
                Value::FunctionInstance {
                    declaration,
                    arguments,
                } => Some((*declaration, arguments.as_slice())),
                Value::IirCallable(handle) => {
                    Some((handle.key.declaration, &*handle.key.arguments))
                }
                _ => None,
            };
            if let Some((decl, args)) = entry {
                let before = usize::try_from(self.budget.steps).unwrap_or(usize::MAX);
                let mut fuel = before;
                let bytes = crate::stack_bounds::compute_bounded_stack_bytes(
                    package, decl, args, &mut fuel,
                );
                self.budget.steps -= (before - fuel) as u64;
                bytes.and_then(|raw| {
                    let val = u128::from(raw);
                    if let Some(target) = self.target
                        && target.pointer_bits() < 128
                        && let Some(limit) = 1u128.checked_shl(target.pointer_bits())
                        && val >= limit
                    {
                        None
                    } else {
                        Some(val)
                    }
                })
            } else {
                None
            }
        } else {
            None
        };
        Ok(Value::Optional {
            ty: output_ty.clone(),
            value: bound.map(|val| Box::new(Value::UnsignedInteger(val))),
        })
    }

    fn observe_emit_diagnostic(
        &mut self,
        value: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        let Value::Tuple(fields) = value else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        if fields.len() != 5 {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        }
        let mut iter = fields.into_iter();
        let (
            Some(Value::UnsignedInteger(level)),
            Some(Value::String(message)),
            Some(Value::String(file)),
            Some(Value::UnsignedInteger(line)),
            Some(Value::UnsignedInteger(column)),
        ) = (
            iter.next(),
            iter.next(),
            iter.next(),
            iter.next(),
            iter.next(),
        )
        else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        if level == 0 {
            let rendered = if file.is_empty() && line == 0 && column == 0 {
                message.to_string()
            } else {
                format!("{file}:{line}:{column}: {message}")
            };
            return Err(self.failure(ErrorKind::CustomDiagnostic(rendered), Some(source)));
        }
        let formatted = if file.is_empty() && line == 0 && column == 0 {
            message.to_string()
        } else {
            format!("{file}:{line}:{column}: {message}")
        };
        self.emitted_diagnostics.push(crate::EmittedDiagnostic {
            level: u8::try_from(level).unwrap_or(1),
            message: formatted,
            source,
        });
        Ok(Value::Unit)
    }

    fn observe_type_layout(
        &mut self,
        query: nir::TypeLayoutQuery,
        value: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        let (type_value, field_name) = if query == nir::TypeLayoutQuery::FieldOffset {
            let Value::Tuple(mut items) = value else {
                return Err(self.failure(ErrorKind::Type, Some(source)));
            };
            let (Some(field_val), Some(type_val)) = (items.pop(), items.pop()) else {
                return Err(self.failure(ErrorKind::Type, Some(source)));
            };
            if !items.is_empty() {
                return Err(self.failure(ErrorKind::Type, Some(source)));
            }
            let Value::Symbol(field) = field_val else {
                return Err(self.failure(ErrorKind::Type, Some(source)));
            };
            (type_val, Some(field))
        } else {
            (value, None)
        };
        let subject = self.type_identity_term(type_value, source)?;
        let subject = self.selected_type_view(&subject, Some(source))?;
        self.check_type_description(&subject, Some(source))?;
        self.admit_type(&subject, 0).map_err(|mut error| {
            if error.source.is_none() {
                error.source = Some(source);
            }
            error
        })?;
        let before = usize::try_from(self.budget.steps).unwrap_or(usize::MAX);
        let mut fuel = before;
        let result = nir::compute_type_layout_query_value(
            &InterpreterLayoutWorld(self),
            query,
            &subject,
            field_name.as_deref(),
            &mut fuel,
        );
        self.budget.steps -= (before - fuel) as u64;
        let computed = result.map_err(|err| {
            let kind = match err {
                nir::LayoutError::BudgetExhausted => ErrorKind::StepsExhausted,
                nir::LayoutError::TargetRequired | nir::LayoutError::Unresolved(_) => {
                    ErrorKind::TypeContractUnresolved
                }
                nir::LayoutError::Overflow => ErrorKind::MachineOverflow,
                nir::LayoutError::ComptimeOnly(_)
                | nir::LayoutError::Cycle(_)
                | nir::LayoutError::Unsupported(_)
                | nir::LayoutError::UnknownField { .. }
                | nir::LayoutError::UnalignedBitField { .. } => ErrorKind::Type,
            };
            self.failure(kind, Some(source))
        })?;
        match computed {
            nir::TypeLayoutResult::Usize(raw) => {
                let val = u128::from(raw);
                if let Some(target) = self.target
                    && target.pointer_bits() < 128
                    && let Some(limit) = 1u128.checked_shl(target.pointer_bits())
                    && val >= limit
                {
                    return Err(self.failure(ErrorKind::MachineOverflow, Some(source)));
                }
                Ok(Value::UnsignedInteger(val))
            }
            nir::TypeLayoutResult::Bool(flag) => Ok(Value::Bool(flag)),
            nir::TypeLayoutResult::OptionalUsize(opt) => {
                let value = match opt {
                    Some(raw) => {
                        let val = u128::from(raw);
                        if let Some(target) = self.target
                            && target.pointer_bits() < 128
                            && let Some(limit) = 1u128.checked_shl(target.pointer_bits())
                            && val >= limit
                        {
                            return Err(self.failure(ErrorKind::MachineOverflow, Some(source)));
                        }
                        Some(Box::new(Value::UnsignedInteger(val)))
                    }
                    None => None,
                };
                Ok(Value::Optional {
                    ty: query.return_type(),
                    value,
                })
            }
        }
    }

    #[inline(never)]
    pub(super) fn prepare_snapshot(
        &self,
        input: &Term,
        output: &Term,
        source: SourceRange,
    ) -> Result<(), Error> {
        if input != output {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        }
        Ok(())
    }

    pub(super) fn eval_snapshot(
        &mut self,
        expr: &Expr,
        environment: &mut Environment,
    ) -> Result<Flow, Error> {
        match &expr.kind {
            K::Snapshot(value) => {
                self.prepare_snapshot(&value.ty, &expr.ty, expr.source)?;
                self.eval(value, environment)
            }
            _ => unreachable!("expression dispatcher selected an incompatible observation"),
        }
    }
}

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod metadata_tests;

impl Interpreter<'_> {
    pub(super) fn evaluate_type_kind(&self, kind: nir::TypeKind, ty: &Term) -> Option<bool> {
        nir::layout::evaluate_kind(&InterpreterLayoutWorld(self), kind, ty)
    }
}

pub(super) struct InterpreterLayoutWorld<'a, 'b>(pub(super) &'a Interpreter<'b>);

impl nir::LayoutWorld for InterpreterLayoutWorld<'_, '_> {
    fn target(&self) -> Option<nir::target::TargetData> {
        self.0.target
    }

    fn is_tuple_head(&self, head: DeclarationId) -> bool {
        self.0
            .normal_forms
            .get(&head)
            .is_some_and(|meta| meta.role == nir::normal_forms::Role::Tuple)
    }

    fn is_list_head(&self, head: DeclarationId) -> bool {
        self.0
            .normal_forms
            .get(&head)
            .is_some_and(|meta| meta.role == nir::normal_forms::Role::TypeList)
    }

    fn is_array_head(&self, head: DeclarationId) -> bool {
        self.0
            .normal_forms
            .get(&head)
            .is_some_and(|meta| meta.role == nir::normal_forms::Role::Array)
    }

    fn is_maybe_uninit_storage_head(&self, head: DeclarationId) -> bool {
        self.0
            .normal_forms
            .get(&head)
            .is_some_and(|meta| meta.role == nir::normal_forms::Role::MaybeUninitStorage)
    }

    fn is_manually_drop_storage_head(&self, head: DeclarationId) -> bool {
        self.0
            .normal_forms
            .get(&head)
            .is_some_and(|meta| meta.role == nir::normal_forms::Role::ManuallyDropStorage)
    }

    fn declaration_alignment(&self, declaration: DeclarationId) -> Option<u64> {
        self.0
            .graph
            .and_then(|graph| graph.layout_alignments.declaration_align(declaration))
            .or_else(|| {
                self.0
                    .declaration_world
                    .and_then(|world| world.layout_alignments.declaration_align(declaration))
            })
    }

    fn field_alignment(&self, declaration: DeclarationId, index: usize) -> Option<u64> {
        self.0
            .graph
            .and_then(|graph| graph.layout_alignments.field_align(declaration, index))
            .or_else(|| {
                self.0
                    .declaration_world
                    .and_then(|world| world.layout_alignments.field_align(declaration, index))
            })
    }

    fn nominal_implements_drop(
        &self,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<Option<bool>, nir::LayoutError> {
        if let Some(pkg) = self.0.declaration_world {
            return nir::PackageLayoutWorld(pkg).nominal_implements_drop(ty, fuel);
        }
        if let Some(graph) = self.0.graph {
            *fuel = fuel
                .checked_sub(1)
                .ok_or(nir::LayoutError::BudgetExhausted)?;
            let found = graph.interfaces.iter().any(|t| {
                t.subject == *ty
                    && t.interface.arguments.is_empty()
                    && t.methods.len() == 1
                    && t.methods[0].name == "drop"
            });
            return Ok(Some(found));
        }
        Ok(None)
    }

    fn nominal_kind(&self, ty: &Term) -> Option<nir::NominalKind> {
        let Term::Nominal { declaration, .. } = ty else {
            return None;
        };
        if self.0.graph.is_some() {
            return Some(match self.0.concrete_nominal(ty)? {
                ConcreteNominal::Struct(_) => nir::NominalKind::Struct,
                ConcreteNominal::Enum(_) => nir::NominalKind::Enum,
                ConcreteNominal::Newtype(_) => nir::NominalKind::Newtype,
            });
        }
        if self.0.structs.contains_key(declaration) {
            Some(nir::NominalKind::Struct)
        } else if self.0.enums.contains_key(declaration) {
            Some(nir::NominalKind::Enum)
        } else if self.0.newtypes.contains_key(declaration) {
            Some(nir::NominalKind::Newtype)
        } else {
            None
        }
    }

    fn is_template_identity(&self, ty: &Term) -> bool {
        self.0
            .graph
            .is_some_and(|graph| graph.templates.iter().any(|t| t.logical_type() == ty))
    }

    fn nominal_layout(
        &self,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<Option<nir::NominalLayout>, nir::LayoutError> {
        let Term::Nominal {
            declaration,
            arguments,
        } = ty
        else {
            return Ok(None);
        };
        let admission_err = |err: nir::NominalAdmissionError| match err {
            nir::NominalAdmissionError::Budget => nir::LayoutError::BudgetExhausted,
            nir::NominalAdmissionError::Unresolved(_) => nir::LayoutError::Unresolved(ty.clone()),
            nir::NominalAdmissionError::Invalid(_) => nir::LayoutError::Unsupported(ty.clone()),
        };
        if self.0.graph.is_some() {
            let Some(concrete) = self.0.concrete_nominal(ty) else {
                return Ok(None);
            };
            return Ok(Some(match concrete {
                ConcreteNominal::Struct(def) => {
                    let fields = def.fields.iter().map(|(_, t)| t.clone()).collect();
                    match def.packed {
                        nir::program::PackedMode::None => nir::NominalLayout::Struct(fields),
                        nir::program::PackedMode::Byte => nir::NominalLayout::PackedStruct(fields),
                        nir::program::PackedMode::Bit => {
                            nir::NominalLayout::BitPackedStruct(fields)
                        }
                    }
                }
                ConcreteNominal::Newtype(def) => {
                    nir::NominalLayout::Newtype(def.representation.clone())
                }
                ConcreteNominal::Enum(def) => {
                    if def.symbol_encoding.is_some() {
                        nir::NominalLayout::EnumSymbol
                    } else if let Some(encoding) = &def.encoding {
                        let bits = u32::try_from(encoding.width())
                            .map_err(|_| nir::LayoutError::Unsupported(ty.clone()))?;
                        nir::NominalLayout::EnumFixedBits {
                            width: bits,
                            niche: encoding.layout.contiguous_niche(),
                            exhaustive: encoding.layout.is_exhaustive(),
                        }
                    } else if def.variants.iter().all(|v| v.fields.is_empty()) {
                        nir::NominalLayout::EnumUnit(def.variants.len())
                    } else {
                        nir::NominalLayout::EnumAggregate(
                            def.variants.iter().map(|v| v.fields.clone()).collect(),
                        )
                    }
                }
            }));
        }
        if let Some(def) = self.0.structs.get(declaration) {
            let fields = nir::normal_forms::instantiate_value_fields_checked(
                &def.type_parameters,
                &def.parameter_types,
                arguments,
                def.fields.iter().map(|(_, t)| t),
                fuel,
            )
            .map_err(admission_err)?;
            return Ok(Some(match def.packed {
                nir::program::PackedMode::None => nir::NominalLayout::Struct(fields),
                nir::program::PackedMode::Byte => nir::NominalLayout::PackedStruct(fields),
                nir::program::PackedMode::Bit => nir::NominalLayout::BitPackedStruct(fields),
            }));
        }
        if let Some(def) = self.0.newtypes.get(declaration) {
            let repr =
                def.representation_budgeted(arguments, &[], fuel)
                    .map_err(|err| match err {
                        nir::newtypes::ConversionError::Budget => nir::LayoutError::BudgetExhausted,
                        _ => nir::LayoutError::Unsupported(ty.clone()),
                    })?;
            return Ok(Some(nir::NominalLayout::Newtype(repr)));
        }
        if let Some(def) = self.0.enums.get(declaration) {
            if def.symbol_encoding.is_some() {
                return Ok(Some(nir::NominalLayout::EnumSymbol));
            }
            if let Some(encoding) = &def.encoding {
                let bits = u32::try_from(encoding.width())
                    .map_err(|_| nir::LayoutError::Unsupported(ty.clone()))?;
                return Ok(Some(nir::NominalLayout::EnumFixedBits {
                    width: bits,
                    niche: encoding.layout.contiguous_niche(),
                    exhaustive: encoding.layout.is_exhaustive(),
                }));
            }
            if def.variants.iter().all(|v| v.fields.is_empty()) {
                return Ok(Some(nir::NominalLayout::EnumUnit(def.variants.len())));
            }
            let mut variants = Vec::with_capacity(def.variants.len());
            for variant in &def.variants {
                let fields = nir::normal_forms::instantiate_value_fields_checked(
                    &def.type_parameters,
                    &def.parameter_types,
                    arguments,
                    variant.fields.iter(),
                    fuel,
                )
                .map_err(admission_err)?;
                variants.push(fields);
            }
            return Ok(Some(nir::NominalLayout::EnumAggregate(variants)));
        }
        Ok(None)
    }

    fn nominal_field_index(
        &self,
        ty: &Term,
        field: &str,
        fuel: &mut usize,
    ) -> Result<nir::FieldLookup, nir::LayoutError> {
        let Some(next) = fuel.checked_sub(1) else {
            *fuel = 0;
            return Err(nir::LayoutError::BudgetExhausted);
        };
        *fuel = next;
        let Term::Nominal { declaration, .. } = ty else {
            return Ok(nir::FieldLookup::NotFound);
        };
        if self.0.graph.is_some() {
            return Ok(match self.0.concrete_nominal(ty) {
                Some(ConcreteNominal::Struct(def)) => def
                    .fields
                    .iter()
                    .position(|(name, _)| name == field)
                    .map_or(nir::FieldLookup::NotFound, nir::FieldLookup::Index),
                _ => nir::FieldLookup::NotFound,
            });
        }
        if let Some(def) = self.0.structs.get(declaration) {
            return Ok(def
                .fields
                .iter()
                .position(|(name, _)| name == field)
                .map_or(nir::FieldLookup::NotFound, nir::FieldLookup::Index));
        }
        Ok(nir::FieldLookup::NotFound)
    }
}
