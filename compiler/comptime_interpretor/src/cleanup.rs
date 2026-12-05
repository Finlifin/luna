//! Reference execution of published cleanup operations on real owner storage.
use super::*;
use iir::cleanup::{Program, Step};

#[cfg(test)]
mod description_tests;

struct CleanupInspectionError(ErrorKind);

impl From<ErrorKind> for CleanupInspectionError {
    fn from(kind: ErrorKind) -> Self {
        Self(kind)
    }
}

impl From<nir::visit::Error> for CleanupInspectionError {
    fn from(error: nir::visit::Error) -> Self {
        Self(match error {
            nir::visit::Error::Budget(_) => ErrorKind::StepsExhausted,
            nir::visit::Error::Invalid(_) => ErrorKind::InvalidCallPlan,
        })
    }
}

pub(super) struct PreparedFrame {
    pub(super) source: SourceRange,
    pub(super) values: Vec<(usize, SourceRange, Option<Storage>)>,
}

impl Interpreter<'_> {
    fn cleanup_requires_context(&mut self, signature: &Term) -> Result<bool, Error> {
        let Term::Function { parameters, result } = signature.callable_signature() else {
            return Err(self.failure(ErrorKind::InvalidCallPlan, None));
        };
        for parameter in parameters {
            if self.cleanup_callable_value(&parameter.ty, 0)? {
                return Ok(true);
            }
        }
        if let Term::Computation { effects, result } = result.as_ref() {
            if !effects.is_empty() {
                if self.cleanup_value_context(result, 0, true)? {
                    return Ok(true);
                }
                for parameter in parameters {
                    if self.cleanup_value_context(&parameter.ty, 0, true)? {
                        return Ok(true);
                    }
                }
            }
            for operation in effects {
                self.tick(None)?;
                let required = self
                    .cleanup_effect_context
                    .get(operation)
                    .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, None))?;
                if *required {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn index_cleanup_effect_context(&mut self) -> Result<(), Error> {
        let graph = self
            .graph
            .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, None))?;
        let mut signatures = DeterministicMap::new();
        self.query_descriptions(None, |this, fuel| {
            for function in &graph.functions {
                nir::visit::expressions_checked(&function.function, fuel, |expr, fuel| {
                    let mut insert = |operation: &nir::effects::Operation,
                                      ty: &Term|
                     -> Result<(), CleanupInspectionError> {
                        this.inspect_closed_type_description(ty, fuel)?;
                        type_descriptions::spend(fuel, 1)?;
                        for argument in &operation.arguments {
                            this.inspect_closed_term_description(argument, fuel)?;
                        }
                        if signatures
                            .get(operation)
                            .is_some_and(|previous| previous != ty)
                        {
                            return Err(CleanupInspectionError(ErrorKind::InvalidCallPlan));
                        }
                        signatures
                            .entry(operation.clone())
                            .or_insert_with(|| ty.clone());
                        Ok(())
                    };
                    match &expr.kind {
                        K::EffectRequest {
                            operation,
                            signature,
                            ..
                        } => insert(operation, signature)?,
                        K::EffectHandle { handlers, .. } => {
                            for handler in handlers {
                                insert(&handler.operation, &handler.signature)?;
                            }
                        }
                        _ => {}
                    }
                    Ok::<(), CleanupInspectionError>(())
                })
                .map_err(|error| error.0)?;
            }
            Ok(())
        })?;
        let mut contexts = DeterministicMap::new();
        for (operation, signature) in signatures {
            let Term::Function { parameters, result } = signature else {
                return Err(self.failure(ErrorKind::InvalidCallPlan, None));
            };
            let mut required = self.cleanup_callable_value(&result, 0)?
                || self.cleanup_value_context(&result, 0, true)?;
            for parameter in &parameters {
                required |= self.cleanup_value_context(&parameter.ty, 0, true)?;
            }
            contexts.insert(operation, required);
        }
        self.cleanup_effect_context = contexts;
        Ok(())
    }

    fn cleanup_callable_value(&mut self, ty: &Term, depth: usize) -> Result<bool, Error> {
        self.cleanup_value_context(ty, depth, false)
    }

    fn cleanup_value_context(
        &mut self,
        ty: &Term,
        depth: usize,
        pointers_only: bool,
    ) -> Result<bool, Error> {
        self.tick(None)?;
        if depth >= self.budget.depth {
            return Err(self.failure(ErrorKind::DepthExhausted, None));
        }
        if let Some(fields) = self.tuple_input_elements(ty) {
            for field in fields {
                if self.cleanup_value_context(field, depth + 1, pointers_only)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        match ty {
            Term::Optional(inner) => {
                return self.cleanup_value_context(inner, depth + 1, pointers_only);
            }
            Term::ErrorResult { errors, result } => {
                for ty in std::iter::once(result.as_ref()).chain(errors) {
                    if self.cleanup_value_context(ty, depth + 1, pointers_only)? {
                        return Ok(true);
                    }
                }
            }
            Term::Pointer(_) if pointers_only => return Ok(true),
            Term::Closure { environment, .. } if pointers_only => {
                for field in environment {
                    if self.cleanup_value_context(field, depth + 1, true)? {
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            Term::Function { .. } | Term::Closure { .. } => return Ok(!pointers_only),
            Term::Record(fields) => {
                for (_, field) in fields {
                    if self.cleanup_value_context(field, depth + 1, pointers_only)? {
                        return Ok(true);
                    }
                }
            }
            Term::Nominal { .. } => {
                let definition = self
                    .concrete_nominal_metered(ty)?
                    .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, None))?;
                match definition {
                    ConcreteNominal::Newtype(definition) => {
                        return self.cleanup_value_context(
                            &definition.representation,
                            depth + 1,
                            pointers_only,
                        );
                    }
                    ConcreteNominal::Struct(definition) => {
                        for (_, field) in &definition.fields {
                            if self.cleanup_value_context(field, depth + 1, pointers_only)? {
                                return Ok(true);
                            }
                        }
                    }
                    ConcreteNominal::Enum(definition) => {
                        for variant in &definition.variants {
                            for field in &variant.fields {
                                if self.cleanup_value_context(field, depth + 1, pointers_only)? {
                                    return Ok(true);
                                }
                            }
                        }
                    }
                }
            }
            _ => (),
        }
        Ok(false)
    }

    /// Execute a resource-verified program. A failed destructor stops subsequent
    /// operations; storage retains completed writes/releases. No automatic retry
    /// or exception cleanup is implied. Currently requires a fully typed input
    /// value; partial-value holes and closure-environment projection are pending.
    pub fn execute_cleanup(&mut self, program: &Program, storage: &Storage) -> Result<(), Error> {
        if let Some(graph) = self.graph {
            let mut fuel = usize::try_from(self.budget.steps).unwrap_or(usize::MAX);
            let before = fuel;
            let control = graph.validate_cleanup_control(&mut fuel);
            self.budget.steps -= (before - fuel) as u64;
            control.map_err(|_| self.failure(ErrorKind::Unsupported, None))?;
        }
        self.execute_cleanup_at(program, storage, &[])
    }

    fn execute_cleanup_at(
        &mut self,
        program: &Program,
        storage: &Storage,
        base: &[usize],
    ) -> Result<(), Error> {
        if self.graph.is_none() || self.comptime_only {
            return Err(self.failure(ErrorKind::PhaseMismatch, None));
        }
        self.tick(None)?;
        self.cleanup_path_work(base)?;
        storage
            .owned_pointer(program.ty.clone(), base)
            .and_then(|pointer| {
                pointer.inspect(|value| self.check_retained_value(value, &program.ty, None))
            })
            .map_err(|kind| self.failure(kind, None))??;
        for (path, tag) in &program.guards {
            self.tick(None)?;
            let path: Vec<_> = base.iter().chain(path).copied().collect();
            self.cleanup_path_work(&path)?;
            let pointer = storage
                .owned_pointer(Term::Primitive(Primitive::Void), &path)
                .map_err(|e| self.failure(e, None))?;
            if !pointer
                .inspect(|value| cleanup_variant(value) == Some(*tag))
                .map_err(|e| self.failure(e, None))?
            {
                return Err(self.failure(ErrorKind::InvalidCallPlan, None));
            }
        }
        self.cleanup_steps(&program.steps, storage, base, 0)
    }

    fn cleanup_path_work(&mut self, path: &[usize]) -> Result<(), Error> {
        for _ in path {
            self.tick(None)?;
        }
        Ok(())
    }

    fn cleanup_steps(
        &mut self,
        steps: &[Step],
        storage: &Storage,
        base: &[usize],
        depth: usize,
    ) -> Result<(), Error> {
        if depth >= self.budget.depth {
            return Err(self.failure(ErrorKind::DepthExhausted, None));
        }
        for step in steps {
            self.tick(None)?;
            match step {
                Step::Select { cases } => {
                    let mut selected = None;
                    for case in cases {
                        self.tick(None)?;
                        let mut matches = true;
                        for (fields, tag) in &case.guards {
                            self.tick(None)?;
                            let path: Vec<_> = base.iter().chain(fields).copied().collect();
                            self.cleanup_path_work(&path)?;
                            let index = storage
                                .owned_pointer(Term::Primitive(Primitive::Void), &path)
                                .and_then(|pointer| pointer.inspect(cleanup_variant))
                                .map_err(|e| self.failure(e, None))?
                                .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, None))?;
                            if index != *tag {
                                matches = false;
                                break;
                            }
                        }
                        if matches {
                            if selected.replace(case).is_some() {
                                return Err(self.failure(ErrorKind::InvalidCallPlan, None));
                            }
                        }
                    }
                    let case =
                        selected.ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, None))?;
                    self.cleanup_steps(&case.steps, storage, base, depth + 1)?;
                }
                Step::IfConstructed { path, steps } => {
                    let path: Vec<_> = base.iter().chain(path).copied().collect();
                    // Release replaces storage with Unit. Test each owning
                    // prefix before projecting deeper, including capture cells
                    // whose responsibility is stored separately from the owner.
                    let mut constructed = true;
                    for end in 0..=path.len() {
                        let prefix = &path[..end];
                        self.cleanup_path_work(prefix)?;
                        let pointer = storage
                            .owned_pointer(Term::Primitive(Primitive::Void), prefix)
                            .map_err(|e| self.failure(e, None))?;
                        if !pointer
                            .is_constructed()
                            .map_err(|e| self.failure(e, None))?
                        {
                            constructed = false;
                            break;
                        }
                    }
                    if constructed {
                        self.cleanup_steps(steps, storage, base, depth + 1)?;
                    }
                }
                Step::Invoke {
                    path,
                    subject,
                    method,
                    env_arguments,
                } => {
                    if !env_arguments.is_empty() {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, None));
                    }
                    let path: Vec<_> = base.iter().chain(path).copied().collect();
                    self.cleanup_path_work(&path)?;
                    let pointer = storage
                        .owned_pointer(subject.clone(), &path)
                        .map_err(|e| self.failure(e, None))?;
                    let result = self.invoke_instance(method, vec![Value::Pointer(pointer)])?;
                    if result != Value::Unit {
                        return Err(self.failure(ErrorKind::Type, None));
                    }
                }
                Step::Switch { path, branches } => {
                    let path: Vec<_> = base.iter().chain(path).copied().collect();
                    self.cleanup_path_work(&path)?;
                    let pointer = storage
                        .owned_pointer(Term::Primitive(Primitive::Void), &path)
                        .map_err(|e| self.failure(e, None))?;
                    let index = pointer
                        .inspect(cleanup_variant)
                        .map_err(|e| self.failure(e, None))?
                        .ok_or_else(|| self.failure(ErrorKind::Type, None))?;
                    let branch = branches
                        .get(index)
                        .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, None))?;
                    self.cleanup_steps(branch, storage, base, depth + 1)?;
                }
                Step::Release { path, ty } => {
                    let path: Vec<_> = base.iter().chain(path).copied().collect();
                    self.cleanup_path_work(&path)?;
                    let pointer = storage
                        .owned_pointer(ty.clone(), &path)
                        .map_err(|e| self.failure(e, None))?;
                    pointer.release().map_err(|e| self.failure(e, None))?;
                }
                Step::DropTraitObject { .. } => {
                    return Err(self.failure(ErrorKind::Unsupported, None));
                }
            }
        }
        Ok(())
    }
}

impl<'a> Interpreter<'a> {
    fn current_cleanup_scopes(
        &mut self,
        source: SourceRange,
    ) -> Result<Vec<&'a iir::cleanup::FunctionSchedule>, Error> {
        self.query_descriptions(Some(source), |this, fuel| {
            let key = this
                .cleanup_frame
                .as_ref()
                .ok_or(ErrorKind::InvalidCallPlan)?;
            type_descriptions::spend(fuel, 1)?;
            for argument in key.arguments.iter() {
                this.inspect_closed_term_description(argument, fuel)?;
            }
            Ok(())
        })?;
        let key = self
            .cleanup_frame
            .as_ref()
            .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
        let count = self.cleanup_scopes.get(key).map_or(0, Vec::len);
        // Only references are copied; still account for the selected contexts.
        self.charge_preparation(count).map_err(|mut error| {
            error.source = Some(source);
            error
        })?;
        let key = self
            .cleanup_frame
            .as_ref()
            .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
        let scopes = self.cleanup_scopes.get(key).cloned().unwrap_or_default();
        Ok(scopes)
    }

    pub(super) fn cleanup_delivery(
        &mut self,
        expr: &Expr,
        environment: &mut Environment,
        value: &mut Value,
    ) -> Result<(), Error> {
        if self.cleanup_schedule.is_none() {
            return Ok(());
        }
        let mut base = expr;
        let mut fields = vec![];
        loop {
            match &base.kind {
                K::Local(binding) => {
                    fields.reverse();
                    self.cleanup_copy_delivery(expr.source, *binding, &fields, value)?;
                    return self.cleanup_transfer(expr.source, *binding, &fields, environment);
                }
                K::Field { value, index, .. } | K::AnonymousField { value, index, .. } => {
                    self.tick(Some(expr.source))?;
                    fields.push(*index);
                    base = value;
                }
                _ => return Ok(()),
            }
        }
    }

    pub(super) fn cleanup_copy_delivery(
        &mut self,
        source: SourceRange,
        binding: LocalId,
        fields: &[usize],
        value: &mut Value,
    ) -> Result<(), Error> {
        let Some(_schedule) = self.cleanup_schedule else {
            return Ok(());
        };
        let mut matched = false;
        for scope in self.current_cleanup_scopes(source)? {
            self.tick(Some(source))?;
            if Some(&scope.instance) != self.cleanup_frame.as_ref()
                || scope.context != self.cleanup_context
            {
                continue;
            }
            for copy in &scope.copies {
                self.tick(Some(source))?;
                if copy.source == source && copy.binding == binding && copy.fields == fields {
                    if matched {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                    }
                    matched = true;
                }
            }
            break;
        }
        if matched {
            *value = self.copy_representation(value, source, 0)?;
        }
        Ok(())
    }

    // Code and external pointer targets retain identity. Owned capture storage
    // receives fresh cells, recursively, so copying a callable does not make its
    // receiver state alias the source. Capability checking happens in publication.
    fn copy_work(&mut self, work: usize, source: Option<SourceRange>) -> Result<(), Error> {
        let work =
            u64::try_from(work).map_err(|_| self.failure(ErrorKind::StepsExhausted, source))?;
        self.budget.steps = self
            .budget
            .steps
            .checked_sub(work)
            .ok_or_else(|| self.failure(ErrorKind::StepsExhausted, source))?;
        Ok(())
    }

    fn copy_type_work(&mut self, ty: &Term, source: Option<SourceRange>) -> Result<(), Error> {
        self.check_closed_type_description(ty, source)
    }

    fn copy_invocation_type_work(
        &mut self,
        ty: &Term,
        source: Option<SourceRange>,
        invocation: bool,
    ) -> Result<(), Error> {
        if !invocation {
            return self.copy_type_work(ty, source);
        }
        self.check_type_description(ty, source)
    }

    fn copy_instance_arguments(
        &mut self,
        arguments: &[Term],
        source: Option<SourceRange>,
    ) -> Result<Vec<Term>, Error> {
        self.check_instance_arguments(arguments, source)?;
        Ok(arguments.to_vec())
    }

    fn check_instance_arguments(
        &mut self,
        arguments: &[Term],
        source: Option<SourceRange>,
    ) -> Result<(), Error> {
        self.query_descriptions(source, |this, fuel| {
            type_descriptions::spend(fuel, arguments.len())?;
            for argument in arguments {
                this.inspect_term_description(argument, fuel)?;
            }
            Ok(())
        })
    }

    pub(super) fn copy_representation(
        &mut self,
        value: &Value,
        source: SourceRange,
        depth: usize,
    ) -> Result<Value, Error> {
        self.copy_representation_in(value, Some(source), depth)
    }

    pub(super) fn copy_representation_in(
        &mut self,
        value: &Value,
        source: Option<SourceRange>,
        depth: usize,
    ) -> Result<Value, Error> {
        self.clone_representation(value, source, depth, false)
    }

    pub(super) fn checkpoint_representation(
        &mut self,
        value: &Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        self.checkpoint_representation_in(value, Some(source))
    }

    pub(super) fn checkpoint_representation_in(
        &mut self,
        value: &Value,
        source: Option<SourceRange>,
    ) -> Result<Value, Error> {
        self.clone_representation(value, source, 0, true)
    }

    /// Validate a checkpoint in place. Inspecting an input pays the same
    /// representation budget as retaining it, without constructing a copy.
    pub(super) fn check_borrowed_representation(
        &mut self,
        value: &Value,
        source: SourceRange,
        depth: usize,
    ) -> Result<(), Error> {
        self.check_borrowed_representation_in(value, Some(source), depth)
    }

    fn check_borrowed_representation_in(
        &mut self,
        value: &Value,
        source: Option<SourceRange>,
        depth: usize,
    ) -> Result<(), Error> {
        self.check_representation_depth(source, depth)?;
        match value {
            Value::Object(object) => {
                if !self.comptime_only {
                    return Err(self.failure(ErrorKind::Unsupported, source));
                }
                self.copy_work(object.entries().len(), source)?;
                for entry in object.entries() {
                    self.copy_work(entry.key().map_or(0, str::len), source)?;
                    self.copy_invocation_type_work(&entry.value().ty, source, true)?;
                    self.check_comptime_domain_in(&entry.value().ty, source)?;
                    self.check_borrowed_representation_in(&entry.value().value, source, depth + 1)?;
                }
            }
            Value::Array { ty, values } => {
                self.copy_invocation_type_work(ty, source, true)?;
                self.copy_work(values.len(), source)?;
                for value in values {
                    self.check_borrowed_representation_in(value, source, depth + 1)?;
                }
            }
            Value::List { ty, values } => {
                self.copy_invocation_type_work(ty, source, true)?;
                if self.comptime_only && values.has_flat_checkpoint() {
                    // The persistent payload is shared. Its root type was
                    // checked above, and its leaves must fit this VM frame.
                    if !values.is_empty() {
                        self.check_representation_depth(source, depth + 1)?;
                    }
                    return Ok(());
                }
                self.copy_work(values.len(), source)?;
                for value in values {
                    self.check_borrowed_representation_in(value, source, depth + 1)?;
                }
            }
            Value::Tuple(values) => {
                self.copy_work(values.len(), source)?;
                for value in values {
                    self.check_borrowed_representation_in(value, source, depth + 1)?;
                }
            }
            Value::AnonymousRecord(fields) => {
                self.copy_work(fields.len(), source)?;
                for (name, value) in fields {
                    self.copy_work(name.len(), source)?;
                    self.check_borrowed_representation_in(value, source, depth + 1)?;
                }
            }
            Value::Record {
                arguments, fields, ..
            }
            | Value::Variant {
                arguments, fields, ..
            } => {
                self.copy_work(fields.len(), source)?;
                self.check_instance_arguments(arguments, source)?;
                for field in fields {
                    self.check_borrowed_representation_in(field, source, depth + 1)?;
                }
            }
            Value::Optional { ty, value } => {
                self.copy_invocation_type_work(ty, source, true)?;
                if let Some(value) = value {
                    self.check_borrowed_representation_in(value, source, depth + 1)?;
                }
            }
            Value::ErrorResult { ty, value, .. } | Value::Newtype { ty, value } => {
                self.copy_invocation_type_work(ty, source, true)?;
                self.check_borrowed_representation_in(value, source, depth + 1)?;
            }
            leaf => self.check_leaf_representation(leaf, source, depth, true)?,
        }
        Ok(())
    }

    fn check_representation_depth(
        &mut self,
        source: Option<SourceRange>,
        depth: usize,
    ) -> Result<(), Error> {
        self.tick(source)?;
        if depth >= 128
            || self
                .depth
                .checked_add(depth)
                .is_none_or(|depth| depth >= self.budget.depth)
        {
            return Err(self.failure(ErrorKind::DepthExhausted, source));
        }
        Ok(())
    }

    /// Check the payload and phase rules for a value copied with its Rust
    /// representation. Mutable storage and closures reach here only when a
    /// checkpoint preserves their identities; an owning copy rebuilds them.
    fn check_leaf_representation(
        &mut self,
        value: &Value,
        source: Option<SourceRange>,
        depth: usize,
        preserve_identity: bool,
    ) -> Result<(), Error> {
        match value {
            Value::Code(code) => self.check_code_copy_in(code, source)?,
            Value::ComptimeReference(reference) => {
                if !self.comptime_only || !preserve_identity {
                    return Err(self.failure(ErrorKind::Unsupported, source));
                }
                self.copy_work(reference.metadata_work(), source)?;
            }
            Value::Storage(_) | Value::Closure(_) => {
                debug_assert!(preserve_identity);
                if self.comptime_only {
                    self.check_comptime_graph_in(value, source, depth)?;
                }
            }
            Value::Pointer(pointer) => {
                if self.comptime_only {
                    return Err(self.failure(ErrorKind::PhaseMismatch, source));
                }
                self.copy_type_work(&pointer.pointee, source)?;
                self.copy_work(
                    pointer
                        .copy_metadata_work()
                        .ok_or_else(|| self.failure(ErrorKind::RepresentationSizeLimit, source))?,
                    source,
                )?;
            }
            Value::Type(ty) | Value::AbstractValue { ty, .. } => {
                self.copy_invocation_type_work(ty, source, preserve_identity)?;
            }
            Value::NormalForm { term, ty } => {
                self.copy_invocation_type_work(ty, source, preserve_identity)?;
                if preserve_identity {
                    self.check_term_description(term, source)?;
                } else {
                    self.check_closed_term_description(term, source)?;
                }
            }
            Value::FunctionInstance { arguments, .. } => {
                self.check_instance_arguments(arguments, source)?
            }
            Value::RuntimeTraitMethod(method) => {
                self.copy_invocation_type_work(&method.subject, source, true)?;
                self.check_instance_arguments(&method.interface.arguments, source)?;
                self.check_instance_arguments(&method.method_arguments, source)?;
            }
            Value::Float(number) => {
                self.copy_work(number.digits().len(), source)?;
                self.copy_work(number.exponent().bit_len().div_ceil(32), source)?;
            }
            Value::Integer(integer) => self.copy_work(integer.bit_len().div_ceil(32), source)?,
            Value::BitVec(bits) => self.copy_work(bits.words().len(), source)?,
            Value::Array { .. } => unreachable!("structural representation"),
            Value::Unit
            | Value::Bool(_)
            | Value::Char(_)
            | Value::String(_)
            | Value::Symbol(_)
            | Value::SignedInteger(_)
            | Value::UnsignedInteger(_)
            | Value::Float16(_)
            | Value::BFloat16(_)
            | Value::Float32(_)
            | Value::Float64(_)
            | Value::IirCallable(_)
            | Value::Function(_)
            | Value::Description(_)
            | Value::TypeParameter(_) => {}
            Value::Object(_)
            | Value::List { .. }
            | Value::Tuple(_)
            | Value::AnonymousRecord(_)
            | Value::Record { .. }
            | Value::Variant { .. }
            | Value::Optional { .. }
            | Value::ErrorResult { .. }
            | Value::Newtype { .. } => unreachable!("structural representation"),
        }
        Ok(())
    }

    fn clone_representation(
        &mut self,
        value: &Value,
        source: Option<SourceRange>,
        depth: usize,
        preserve_identity: bool,
    ) -> Result<Value, Error> {
        if let Value::List { ty, values } = value {
            if preserve_identity || (self.comptime_only && values.summary().is_some()) {
                // A closed payload summary excludes mutable storage identities.
                // Such a value copy can share the same persistent snapshot as a
                // checkpoint. Still check the root's export policy and current
                // scope; the summary is not a type-admission certificate.
                if !preserve_identity {
                    self.copy_type_work(ty, source)?;
                }
                self.check_borrowed_representation_in(value, source, depth)?;
                return Ok(Value::List {
                    ty: ty.clone(),
                    values: values.clone(),
                });
            }
        }
        self.check_representation_depth(source, depth)?;
        Ok(match value {
            Value::Object(object) => {
                if !self.comptime_only {
                    return Err(self.failure(ErrorKind::Unsupported, source));
                }
                self.copy_work(object.entries().len(), source)?;
                let mut entries = Vec::with_capacity(object.entries().len());
                for entry in object.entries() {
                    self.copy_work(entry.key().map_or(0, str::len), source)?;
                    self.copy_invocation_type_work(&entry.value().ty, source, preserve_identity)?;
                    self.check_comptime_domain_in(&entry.value().ty, source)?;
                    let payload = self.clone_representation(
                        &entry.value().value,
                        source,
                        depth + 1,
                        preserve_identity,
                    )?;
                    let value = ObjectValue {
                        ty: entry.value().ty.clone(),
                        value: payload,
                    };
                    entries.push(match entry {
                        ObjectEntry::Value(_) => ObjectEntry::Value(value),
                        ObjectEntry::Property { key, .. } => ObjectEntry::Property {
                            key: key.clone(),
                            value,
                        },
                    });
                }
                Value::Object(Object::from_entries(entries))
            }
            Value::Storage(storage) if !preserve_identity => {
                let limit = self
                    .budget
                    .depth
                    .saturating_sub(self.depth.saturating_add(depth));
                let contents = storage
                    .contents_for_copy(&mut self.budget.steps, limit)
                    .map_err(|kind| self.failure(kind, source))?;
                Value::Storage(Storage::new(self.clone_representation(
                    contents.value(),
                    source,
                    depth + 1,
                    preserve_identity,
                )?))
            }
            Value::Closure(closure) if !preserve_identity => {
                self.copy_work(closure.environment.len(), source)?;
                self.copy_work(closure.parameters.len(), source)?;
                self.copy_work(closure.capture_order.len(), source)?;
                self.copy_type_work(&closure.ty, source)?;
                let mut environment = Environment::new();
                for (binding, value) in &closure.environment {
                    environment.insert(
                        *binding,
                        self.clone_representation(value, source, depth + 1, preserve_identity)?,
                    );
                }
                Value::Closure(std::sync::Arc::new(Closure {
                    definition_source: closure.definition_source,
                    parameters: closure.parameters.clone(),
                    environment,
                    capture_order: closure.capture_order.clone(),
                    body: closure.body.clone(),
                    ty: closure.ty.clone(),
                }))
            }
            Value::Tuple(values) => {
                self.copy_work(values.len(), source)?;
                Value::Tuple(
                    values
                        .iter()
                        .map(|value| {
                            self.clone_representation(value, source, depth + 1, preserve_identity)
                        })
                        .collect::<Result<_, _>>()?,
                )
            }
            Value::AnonymousRecord(values) => {
                self.copy_work(values.len(), source)?;
                Value::AnonymousRecord(
                    values
                        .iter()
                        .map(|(name, value)| {
                            self.copy_work(name.len(), source)?;
                            Ok((
                                name.clone(),
                                self.clone_representation(
                                    value,
                                    source,
                                    depth + 1,
                                    preserve_identity,
                                )?,
                            ))
                        })
                        .collect::<Result<_, Error>>()?,
                )
            }
            Value::Optional { ty, value } => {
                self.copy_invocation_type_work(ty, source, preserve_identity)?;
                Value::Optional {
                    ty: ty.clone(),
                    value: value
                        .as_ref()
                        .map(|value| {
                            self.clone_representation(value, source, depth + 1, preserve_identity)
                                .map(Box::new)
                        })
                        .transpose()?,
                }
            }
            Value::ErrorResult { ty, error, value } => {
                self.copy_invocation_type_work(ty, source, preserve_identity)?;
                Value::ErrorResult {
                    ty: ty.clone(),
                    error: *error,
                    value: Box::new(self.clone_representation(
                        value,
                        source,
                        depth + 1,
                        preserve_identity,
                    )?),
                }
            }
            Value::Newtype { ty, value } => {
                self.copy_invocation_type_work(ty, source, preserve_identity)?;
                Value::Newtype {
                    ty: ty.clone(),
                    value: Box::new(self.clone_representation(
                        value,
                        source,
                        depth + 1,
                        preserve_identity,
                    )?),
                }
            }
            Value::Record {
                declaration,
                arguments,
                fields,
            } => {
                self.copy_work(fields.len(), source)?;
                let arguments = self.copy_instance_arguments(arguments, source)?;
                Value::Record {
                    declaration: *declaration,
                    arguments,
                    fields: fields
                        .iter()
                        .map(|value| {
                            self.clone_representation(value, source, depth + 1, preserve_identity)
                        })
                        .collect::<Result<_, _>>()?,
                }
            }
            Value::Variant {
                declaration,
                arguments,
                index,
                fields,
            } => {
                self.copy_work(fields.len(), source)?;
                let arguments = self.copy_instance_arguments(arguments, source)?;
                Value::Variant {
                    declaration: *declaration,
                    arguments,
                    index: *index,
                    fields: fields
                        .iter()
                        .map(|value| {
                            self.clone_representation(value, source, depth + 1, preserve_identity)
                        })
                        .collect::<Result<_, _>>()?,
                }
            }
            Value::Array { ty, values } => {
                self.copy_invocation_type_work(ty, source, preserve_identity)?;
                self.copy_work(values.len(), source)?;
                let values = values
                    .iter()
                    .map(|value| {
                        self.clone_representation(value, source, depth + 1, preserve_identity)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Value::Array {
                    ty: ty.clone(),
                    values,
                }
            }
            Value::List { ty, values } => {
                self.copy_invocation_type_work(ty, source, preserve_identity)?;
                self.copy_work(values.len(), source)?;
                let values = values
                    .iter()
                    .map(|value| {
                        self.clone_representation(value, source, depth + 1, preserve_identity)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Value::List {
                    ty: ty.clone(),
                    values: values.into(),
                }
            }
            leaf => {
                self.check_leaf_representation(leaf, source, depth, preserve_identity)?;
                leaf.clone()
            }
        })
    }

    pub(super) fn cleanup_transfer(
        &mut self,
        source: SourceRange,
        binding: LocalId,
        fields: &[usize],
        environment: &mut Environment,
    ) -> Result<(), Error> {
        let Some(_schedule) = self.cleanup_schedule else {
            return Ok(());
        };
        let mut matched = false;
        let mut found_scope = false;
        for scope in self.current_cleanup_scopes(source)? {
            self.tick(Some(source))?;
            if Some(&scope.instance) != self.cleanup_frame.as_ref()
                || scope.context != self.cleanup_context
            {
                continue;
            }
            found_scope = true;
            for transfer in &scope.transfers {
                self.tick(Some(source))?;
                if transfer.source == source
                    && transfer.binding == binding
                    && transfer.fields == fields
                {
                    if matched {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                    }
                    matched = true;
                }
            }
            break;
        }
        if !found_scope {
            return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
        }
        if !matched {
            return Ok(());
        }
        self.cleanup_path_work(fields)?;
        let value = environment
            .get_mut(&binding)
            .ok_or_else(|| self.failure(ErrorKind::MissingBinding, Some(source)))?;
        if !matches!(value, Value::Storage(_)) {
            *value = Value::Storage(Storage::new(std::mem::replace(value, Value::Unit)));
        }
        let Value::Storage(storage) = value else {
            unreachable!()
        };
        storage
            .owned_pointer(Term::Primitive(Primitive::Void), fields)
            .and_then(|pointer| pointer.transfer())
            .map_err(|e| self.failure(e, Some(source)))
    }

    pub(super) fn invocation_cleanup_context(
        &mut self,
        function: &Value,
        source: SourceRange,
    ) -> Result<Option<(iir::InstanceKey, Vec<iir::cleanup::ContextKey>)>, Error> {
        let Some(schedule) = self.cleanup_schedule else {
            return Ok(None);
        };
        let named = match function {
            Value::Function(declaration) => Some(iir::InstanceKey {
                declaration: *declaration,
                arguments: vec![].into(),
            }),
            Value::IirCallable(handle) => Some(handle.key.clone()),
            _ => None,
        };
        if let Some(callee) = named {
            let definition = self
                .graph
                .and_then(|g| g.function(&callee))
                .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
            let mut required = self.cleanup_requires_context(&definition.function.signature)?;
            for key in &schedule.borrowed_callable_functions {
                self.tick(Some(source))?;
                required |= key == &callee;
            }
            if !required {
                return Ok(None);
            }
            let instance = self
                .cleanup_frame
                .clone()
                .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
            let mut context = self.cleanup_context.clone();
            if context.len() >= self.budget.depth {
                return Err(self.failure(ErrorKind::DepthExhausted, Some(source)));
            }
            context.push(iir::cleanup::ContextKey::Function {
                call: source,
                callee,
            });
            for alias in &schedule.aliases {
                self.tick(Some(source))?;
                if alias.instance == instance && alias.context == context {
                    return Ok(Some((instance, alias.target.clone())));
                }
            }
            for scope in &schedule.functions {
                self.tick(Some(source))?;
                if scope.instance == instance && scope.context == context {
                    return Ok(Some((instance, context)));
                }
            }
            return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
        }
        let Value::Closure(closure) = function else {
            return Ok(None);
        };
        let invalid = || Error {
            kind: ErrorKind::InvalidCallPlan,
            source: Some(source),
        };
        let instance = self.cleanup_frame.clone().ok_or_else(invalid)?;
        let definition = closure.definition_source.ok_or_else(invalid)?;
        if self.cleanup_context.len() >= self.budget.depth {
            return Err(self.failure(ErrorKind::DepthExhausted, Some(source)));
        }
        let mut context = self.cleanup_context.clone();
        context.push(iir::cleanup::ContextKey::Closure {
            call: source,
            definition,
        });
        for scope in &schedule.functions {
            self.tick(Some(source))?;
            if scope.instance == instance && scope.context == context {
                return Ok(Some((instance, context)));
            }
        }
        Err(invalid())
    }

    pub(super) fn cleanup_block(
        &mut self,
        source: SourceRange,
        environment: &mut Environment,
    ) -> Result<(), Error> {
        let Some(_schedule) = self.cleanup_schedule else {
            return Ok(());
        };
        let mut boundaries = vec![];
        for scope in self.current_cleanup_scopes(source)? {
            self.tick(Some(source))?;
            if Some(&scope.instance) != self.cleanup_frame.as_ref()
                || scope.context != self.cleanup_context
            {
                continue;
            }
            for site in &scope.sites {
                self.tick(Some(source))?;
                if site.source == source
                    && matches!(
                        site.boundary,
                        iir::cleanup::Boundary::ScopeEnd | iir::cleanup::Boundary::TemporaryEnd
                    )
                {
                    boundaries.push(site.boundary.clone());
                }
            }
        }
        // Function-result and default/full-expression scopes end in different
        // orders. Preserve the analyzer's order instead of imposing one here.
        for boundary in boundaries {
            self.cleanup_site(source, boundary, environment)?;
        }
        Ok(())
    }

    pub(super) fn retain_residual(
        &mut self,
        source: SourceRange,
        value: &Value,
    ) -> Result<(), Error> {
        self.retain_residual_with_bindings(source, value, None)
    }

    pub(super) fn retain_pattern_residual(
        &mut self,
        source: SourceRange,
        value: &Value,
        bindings: &PatternBindings,
    ) -> Result<(), Error> {
        self.retain_residual_with_bindings(source, value, Some(bindings))
    }

    fn retain_residual_with_bindings(
        &mut self,
        source: SourceRange,
        value: &Value,
        bindings: Option<&PatternBindings>,
    ) -> Result<(), Error> {
        let Some(_schedule) = self.cleanup_schedule else {
            return Ok(());
        };
        let mut needed = false;
        let mut moved = BTreeMap::<LocalId, Vec<Vec<usize>>>::new();
        for scope in self.current_cleanup_scopes(source)? {
            self.tick(Some(source))?;
            if Some(&scope.instance) != self.cleanup_frame.as_ref()
                || scope.context != self.cleanup_context
            {
                continue;
            }
            for order in &scope.pattern_orders {
                self.tick(Some(source))?;
                if order.source != source {
                    continue;
                }
                let receipt = bindings
                    .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
                let mut ranked = Vec::new();
                for (binding, rank) in &receipt.1 {
                    self.tick(Some(source))?;
                    ranked.push((*rank, *binding));
                }
                ranked.sort();
                let actual: Vec<_> = ranked.into_iter().map(|(_, binding)| binding).collect();
                let mut valid = false;
                for permitted in &order.alternatives {
                    for _ in permitted {
                        self.tick(Some(source))?;
                    }
                    valid |= permitted == &actual;
                }
                if !valid {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                }
                self.pattern_binding_orders
                    .insert((source.start, source.end), actual);
            }
            for transfer in &scope.pattern_transfers {
                self.tick(Some(source))?;
                if transfer.source == source {
                    self.cleanup_path_work(&transfer.fields)?;
                    moved
                        .entry(transfer.binding)
                        .or_default()
                        .push(transfer.fields.clone());
                }
            }
            for site in &scope.sites {
                for action in &site.actions {
                    self.tick(Some(source))?;
                    if matches!(action.target, iir::cleanup::Target::Temporary {source: origin, ..} if origin==source)
                    {
                        needed = true;
                    }
                }
            }
        }
        if needed {
            let storage = Storage::new(value.clone());
            for (binding, permitted) in moved {
                let actual = bindings
                    .and_then(|bindings| bindings.0.get(&binding))
                    .and_then(|path| path.as_ref())
                    .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
                self.cleanup_path_work(actual)?;
                if !permitted.contains(actual) {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                }
                storage
                    .owned_pointer(Term::Primitive(Primitive::Void), actual)
                    .and_then(|pointer| pointer.transfer())
                    .map_err(|e| self.failure(e, Some(source)))?;
            }
            self.residual_temporaries.push((source, storage));
        }
        Ok(())
    }

    pub(super) fn check_scheduled_result(
        &mut self,
        value: &Value,
        origin: SourceRange,
        environment: &mut Environment,
    ) -> Result<(), Error> {
        if self.cleanup_schedule.is_none() {
            return Ok(());
        }
        let mut key = self.cleanup_frame.as_ref();
        for context in self.cleanup_context.iter().rev() {
            match context {
                iir::cleanup::ContextKey::Closure { .. } => return Ok(()),
                // Lexical return from a handler must first leave its private
                // resource scope, then check the installation's caller result.
                iir::cleanup::ContextKey::EffectHandler { .. } => {
                    return Ok(());
                }
                iir::cleanup::ContextKey::Function { callee, .. } => {
                    key = Some(callee);
                    break;
                }
                iir::cleanup::ContextKey::Default { .. } => (),
            }
        }
        let key = key.ok_or(Error {
            kind: ErrorKind::InvalidCallPlan,
            source: Some(origin),
        })?;
        let function = &self
            .graph
            .and_then(|g| g.function(key))
            .ok_or(Error {
                kind: ErrorKind::InvalidCallPlan,
                source: Some(origin),
            })?
            .function;
        let conditions = function.postconditions.clone();
        if conditions.is_empty() {
            return Ok(());
        }
        let binding = function.result_binding;
        if let Some(binding) = binding {
            environment.insert(binding, value.clone());
        }
        let result = self.with_prepared_frame(origin, |this| {
            if binding.is_none() {
                this.retain_prepared(0, origin, value)?;
            }
            for condition in &conditions {
                if !this.check_predicate_shape(condition)? {
                    return Err(this.failure(ErrorKind::Type, Some(condition.source)));
                }
                let Flow::Value(Value::Bool(passed)) = this.eval(condition, environment)? else {
                    return Err(this.failure(ErrorKind::Type, Some(condition.source)));
                };
                this.events.push(Event::CheckPredicate {
                    source: condition.source,
                    passed,
                });
                if !passed {
                    this.cleanup_site(
                        condition.source,
                        iir::cleanup::Boundary::PostconditionFailure(origin),
                        environment,
                    )?;
                    return Err(
                        this.failure(ErrorKind::ProgramContractRejected, Some(condition.source))
                    );
                }
            }
            Ok(Flow::Value(Value::Unit))
        });
        if let Some(binding) = binding {
            environment.remove(&binding);
        }
        result.map(|_| ())
    }

    pub(super) fn with_prepared_frame<T>(
        &mut self,
        source: SourceRange,
        run: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if self.cleanup_schedule.is_none() {
            return run(self);
        }
        let depth = self.prepared_frames.len();
        self.prepared_frames.push(PreparedFrame {
            source,
            values: vec![],
        });
        let result = run(self);
        self.prepared_frames.truncate(depth);
        result
    }

    pub(super) fn retain_prepared(
        &mut self,
        slot: usize,
        source: SourceRange,
        value: &Value,
    ) -> Result<(), Error> {
        if self.cleanup_schedule.is_none() {
            return Ok(());
        }
        self.tick(Some(source))?;
        let frame = self.prepared_frames.last_mut().ok_or(Error {
            kind: ErrorKind::InvalidCallPlan,
            source: Some(source),
        })?;
        if frame
            .values
            .iter()
            .any(|(previous, _, _)| *previous == slot)
        {
            return Err(Error {
                kind: ErrorKind::InvalidCallPlan,
                source: Some(source),
            });
        }
        frame
            .values
            .push((slot, source, Some(Storage::new(value.clone()))));
        Ok(())
    }

    pub(super) fn prepare_argument(
        &mut self,
        slot: usize,
        source: SourceRange,
        value: Value,
    ) -> Result<Value, Error> {
        if self.cleanup_schedule.is_none() {
            return Ok(value);
        }
        self.tick(Some(source))?;
        let storage = Storage::new(value);
        let frame = self.prepared_frames.last_mut().ok_or(Error {
            kind: ErrorKind::InvalidCallPlan,
            source: Some(source),
        })?;
        if frame.values.iter().any(|(index, _, _)| *index == slot) {
            return Err(Error {
                kind: ErrorKind::InvalidCallPlan,
                source: Some(source),
            });
        }
        frame.values.push((slot, source, Some(storage.clone())));
        Ok(Value::Storage(storage))
    }

    pub(super) fn evaluate_default(
        &mut self,
        construction: SourceRange,
        argument: &nir::program::CallArgument,
        defaults: &mut Environment,
        caller: &mut Environment,
    ) -> Result<Flow, Error> {
        let Some(schedule) = self.cleanup_schedule else {
            return self.eval(&argument.value, defaults);
        };
        if self.cleanup_context.len() >= self.budget.depth {
            return Err(self.failure(ErrorKind::DepthExhausted, Some(argument.value.source)));
        }
        // Validate the environment before evaluating even a literal default.
        // Otherwise an absent schedule can go unnoticed until the first cleanup
        // hook, after effects in the default have already run.
        let key = iir::cleanup::ContextKey::Default {
            construction,
            parameter: argument.parameter,
        };
        let mut found = false;
        for scope in &schedule.functions {
            self.tick(Some(argument.value.source))?;
            if Some(&scope.instance) == self.cleanup_frame.as_ref()
                && scope.context.len() == self.cleanup_context.len() + 1
                && scope.context.starts_with(&self.cleanup_context)
                && scope.context.last() == Some(&key)
            {
                found = true;
                break;
            }
        }
        if !found {
            return Err(self.failure(ErrorKind::InvalidCallPlan, Some(argument.value.source)));
        }
        let caller_residuals = std::mem::take(&mut self.residual_temporaries);
        let caller_orders = std::mem::take(&mut self.pattern_binding_orders);
        let caller_frames = std::mem::take(&mut self.prepared_frames);
        self.cleanup_context.push(key);
        let result = self.eval(&argument.value, defaults);
        self.cleanup_context.pop();
        self.prepared_frames = caller_frames;
        self.residual_temporaries = caller_residuals;
        self.pattern_binding_orders = caller_orders;
        match result {
            Err(error)
                if error.kind == ErrorKind::ProgramContractRejected && !self.cleanup_failed =>
            {
                self.cleanup_site(
                    construction,
                    iir::cleanup::Boundary::DefaultFailure(argument.parameter),
                    caller,
                )?;
                Err(error)
            }
            other => other,
        }
    }

    pub(super) fn transfer_prepared(&mut self) {
        if let Some(frame) = self.prepared_frames.last_mut() {
            frame.values.clear();
        }
    }

    /// Attach the schedule published with this exact concrete instance graph.
    pub fn with_cleanup_schedule(
        mut self,
        schedule: &'a iir::cleanup::Schedule,
    ) -> Result<Self, Error> {
        let graph = self
            .graph
            .ok_or_else(|| self.failure(ErrorKind::PhaseMismatch, None))?;
        let mut fuel = usize::try_from(self.budget.steps).unwrap_or(usize::MAX);
        let before = fuel;
        let control = graph.validate_cleanup_control(&mut fuel);
        self.budget.steps -= (before - fuel) as u64;
        control.map_err(|_| self.failure(ErrorKind::Unsupported, None))?;
        self.index_cleanup_effect_context()?;
        for (index, key) in schedule.borrowed_callable_functions.iter().enumerate() {
            self.tick(None)?;
            if graph.function(key).is_none() {
                return Err(self.failure(ErrorKind::InvalidCallPlan, None));
            }
            for previous in &schedule.borrowed_callable_functions[..index] {
                self.tick(None)?;
                if previous == key {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, None));
                }
            }
        }
        for function in &graph.functions {
            let mut matches = 0;
            for candidate in &schedule.functions {
                self.tick(None)?;
                matches +=
                    usize::from(candidate.instance == function.key && candidate.context.is_empty());
            }
            let mut contextual = self.cleanup_requires_context(&function.function.signature)?;
            for key in &schedule.borrowed_callable_functions {
                self.tick(None)?;
                contextual |= key == &function.key;
            }
            if matches != usize::from(!contextual) {
                return Err(self.failure(ErrorKind::InvalidCallPlan, None));
            }
        }
        for function in &schedule.functions {
            self.tick(None)?;
            if graph.function(&function.instance).is_none() {
                return Err(self.failure(ErrorKind::InvalidCallPlan, None));
            }
            for context in &function.context {
                if let iir::cleanup::ContextKey::Function { callee, .. } = context
                    && graph.function(callee).is_none()
                {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, None));
                }
            }
            for (index, copy) in function.copies.iter().enumerate() {
                self.cleanup_path_work(&copy.fields)?;
                for previous in function.copies[..index].iter().chain(&function.transfers) {
                    self.tick(Some(copy.source))?;
                    if previous == copy {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(copy.source)));
                    }
                }
            }
            for (index, transfer) in function.transfers.iter().enumerate() {
                self.cleanup_path_work(&transfer.fields)?;
                for previous in &function.transfers[..index] {
                    self.tick(Some(transfer.source))?;
                    if previous == transfer {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(transfer.source)));
                    }
                }
            }
            let mut pattern_positions = BTreeSet::new();
            for transfer in &function.pattern_transfers {
                self.tick(Some(transfer.source))?;
                self.cleanup_path_work(&transfer.fields)?;
                if !pattern_positions.insert((
                    transfer.source.start,
                    transfer.source.end,
                    transfer.binding,
                    &transfer.fields,
                )) {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, Some(transfer.source)));
                }
            }
            let mut order_sources = BTreeSet::new();
            let mut order_members = BTreeSet::new();
            for group in &function.pattern_orders {
                self.tick(Some(group.source))?;
                if group.alternatives.len() < 2
                    || !order_sources.insert((group.source.start, group.source.end))
                {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, Some(group.source)));
                }
                let mut common = None;
                let mut distinct = BTreeSet::new();
                for order in &group.alternatives {
                    let mut members = BTreeSet::new();
                    for binding in order {
                        self.tick(Some(group.source))?;
                        if !members.insert(*binding) {
                            return Err(
                                self.failure(ErrorKind::InvalidCallPlan, Some(group.source))
                            );
                        }
                    }
                    if members.is_empty()
                        || !distinct.insert(order)
                        || common.as_ref().is_some_and(|previous| previous != &members)
                    {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(group.source)));
                    }
                    common = Some(members);
                }
                let Some(common) = common else {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, Some(group.source)));
                };
                for binding in common {
                    if !order_members.insert(binding) {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(group.source)));
                    }
                }
            }
        }
        for (index, function) in schedule.functions.iter().enumerate() {
            for previous in &schedule.functions[..index] {
                self.tick(None)?;
                if previous.instance == function.instance && previous.context == function.context {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, None));
                }
            }
            if !function.context.is_empty() {
                let mut parent = false;
                for candidate in &schedule.functions {
                    self.tick(None)?;
                    parent |= candidate.instance == function.instance
                        && candidate.context == function.context[..function.context.len() - 1];
                }
                if !parent {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, None));
                }
            }
        }
        for (index, alias) in schedule.aliases.iter().enumerate() {
            for _ in alias.context.iter().chain(&alias.target) {
                self.tick(None)?;
            }
            let same_callee = matches!((alias.context.last(),alias.target.last()),
                (Some(iir::cleanup::ContextKey::Function {callee:left,..}),Some(iir::cleanup::ContextKey::Function {callee:right,..})) if left==right);
            if !same_callee
                || alias.target.len() >= alias.context.len()
                || !alias.context.starts_with(&alias.target)
            {
                return Err(self.failure(ErrorKind::InvalidCallPlan, None));
            }
            let mut target = false;
            let mut parent = false;
            for scope in &schedule.functions {
                self.tick(None)?;
                if scope.instance != alias.instance {
                    continue;
                }
                if scope.context == alias.context {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, None));
                }
                target |= scope.context == alias.target;
                parent |= scope.context == alias.context[..alias.context.len() - 1];
            }
            if !target || !parent {
                return Err(self.failure(ErrorKind::InvalidCallPlan, None));
            }
            for previous in &schedule.aliases[..index] {
                self.tick(None)?;
                if previous.instance == alias.instance && previous.context == alias.context {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, None));
                }
            }
        }
        let mut scopes: DeterministicMap<&iir::InstanceKey, Vec<&iir::cleanup::FunctionSchedule>> =
            DeterministicMap::new();
        let mut sites: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for function in &schedule.functions {
            self.tick(None)?;
            for argument in function.instance.arguments.iter() {
                self.check_closed_term_description(argument, None)?;
            }
            scopes.entry(&function.instance).or_default().push(function);
            for site in &function.sites {
                self.tick(Some(site.source))?;
                sites
                    .entry((site.source.start, site.source.end))
                    .or_default()
                    .push((function, site));
            }
        }
        self.cleanup_scopes = scopes;
        self.cleanup_sites = sites;
        self.cleanup_schedule = Some(schedule);
        Ok(self)
    }

    pub(super) fn cleanup_discard(
        &mut self,
        source: SourceRange,
        value_source: SourceRange,
        value: Value,
    ) -> Result<(), Error> {
        let Some(_schedule) = self.cleanup_schedule else {
            return Ok(());
        };
        let key = self
            .cleanup_frame
            .clone()
            .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
        for function in self.current_cleanup_scopes(source)? {
            self.tick(Some(source))?;
            if function.instance != key || function.context != self.cleanup_context {
                continue;
            }
            for discard in &function.discards {
                self.tick(Some(source))?;
                if discard.source != source {
                    continue;
                }
                if discard.value_source != value_source {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                }
                let storage = Storage::new(value);
                if let Err(error) = self.execute_cleanup(&discard.program, &storage) {
                    self.cleanup_failed = true;
                    return Err(error);
                }
                return Ok(());
            }
            return Ok(());
        }
        Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)))
    }

    pub(super) fn cleanup_pattern_then_failure(
        &mut self,
        source: SourceRange,
        value: Value,
        environment: &mut Environment,
    ) -> Result<(), Error> {
        let Some(_schedule) = self.cleanup_schedule else {
            return Ok(());
        };
        let key = self
            .cleanup_frame
            .clone()
            .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
        let mut found = None;
        for candidate in self.current_cleanup_scopes(source)? {
            self.tick(Some(source))?;
            if candidate.instance == key && candidate.context == self.cleanup_context {
                found = Some(candidate);
                break;
            }
        }
        let function =
            found.ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
        let has_site = self
            .cleanup_sites
            .get(&(source.start, source.end))
            .is_some_and(|sites| {
                sites.iter().any(|(owner, site)| {
                    std::ptr::eq(*owner, function)
                        && site.boundary == iir::cleanup::Boundary::PatternFailure
                        && site.actions.iter().any(|action| {
                            matches!(
                                action.target,
                                iir::cleanup::Target::Temporary { source: origin, .. }
                                    if origin == source
                            )
                        })
                })
            });
        if !has_site {
            return Ok(());
        }
        let before = self.residual_temporaries.len();
        self.residual_temporaries
            .push((source, Storage::new(value)));
        let cleaned =
            self.cleanup_site(source, iir::cleanup::Boundary::PatternFailure, environment);
        if self.residual_temporaries.len() > before
            && self
                .residual_temporaries
                .last()
                .is_some_and(|(origin, _)| *origin == source)
        {
            self.residual_temporaries.pop();
        }
        cleaned
    }

    pub(super) fn cleanup_site(
        &mut self,
        source: SourceRange,
        boundary: iir::cleanup::Boundary,
        environment: &mut Environment,
    ) -> Result<(), Error> {
        let Some(_schedule) = self.cleanup_schedule else {
            return Ok(());
        };
        let key = self
            .cleanup_frame
            .clone()
            .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
        let mut found = None;
        for candidate in self.current_cleanup_scopes(source)? {
            self.tick(Some(source))?;
            if candidate.instance == key && candidate.context == self.cleanup_context {
                found = Some(candidate);
                break;
            }
        }
        let function =
            found.ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
        self.tick(Some(source))?;
        let count = self
            .cleanup_sites
            .get(&(source.start, source.end))
            .map_or(0, Vec::len);
        self.charge_preparation(count).map_err(|mut error| {
            error.source = Some(source);
            error
        })?;
        let sites = self
            .cleanup_sites
            .get(&(source.start, source.end))
            .cloned()
            .unwrap_or_default();
        for (owner, site) in sites {
            self.tick(Some(source))?;
            // Both references originate in the attached schedule. Identity here
            // preserves the exact instance and contextual scope selected above.
            if !std::ptr::eq(owner, function) || site.boundary != boundary {
                continue;
            }
            let mut ordered: Vec<_> = site.actions.iter().collect();
            if site.boundary != iir::cleanup::Boundary::Replacement {
                for group in &function.pattern_orders {
                    self.tick(Some(source))?;
                    let Some(bindings) = group.alternatives.first() else {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                    };
                    let members: BTreeSet<_> = bindings.iter().copied().collect();
                    let mut positions = vec![];
                    for (index, action) in ordered.iter().enumerate() {
                        self.tick(Some(source))?;
                        if matches!(&action.target, iir::cleanup::Target::Local { binding, fields }
                            if fields.is_empty() && members.contains(binding))
                        {
                            positions.push(index);
                        }
                    }
                    if positions.len() < 2 {
                        continue;
                    }
                    let actual = self
                        .pattern_binding_orders
                        .get(&(group.source.start, group.source.end))
                        .cloned()
                        .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
                    let ranks: BTreeMap<_, _> = actual
                        .into_iter()
                        .enumerate()
                        .map(|(rank, binding)| (binding, rank))
                        .collect();
                    let mut actions = vec![];
                    for index in &positions {
                        self.tick(Some(source))?;
                        let action = ordered[*index];
                        let iir::cleanup::Target::Local { binding, .. } = action.target else {
                            unreachable!()
                        };
                        let rank = ranks.get(&binding).copied().ok_or_else(|| {
                            self.failure(ErrorKind::InvalidCallPlan, Some(source))
                        })?;
                        actions.push((std::cmp::Reverse(rank), action));
                    }
                    actions.sort_by_key(|(rank, _)| *rank);
                    for (index, (_, action)) in positions.into_iter().zip(actions) {
                        ordered[index] = action;
                    }
                }
            }
            for action in ordered {
                self.tick(Some(source))?;
                let (storage, fields) = match &action.target {
                    iir::cleanup::Target::Local { binding, fields } => {
                        let value = environment.get_mut(binding).ok_or(Error {
                            kind: ErrorKind::MissingBinding,
                            source: Some(source),
                        })?;
                        let storage = match value {
                            Value::Storage(storage) => storage.clone(),
                            value => {
                                let storage = Storage::new(std::mem::replace(value, Value::Unit));
                                *value = Value::Storage(storage.clone());
                                storage
                            }
                        };
                        (storage, fields.as_slice())
                    }
                    iir::cleanup::Target::Temporary {
                        source: origin,
                        optional,
                    } => {
                        let mut found = None;
                        for index in (0..self.residual_temporaries.len()).rev() {
                            self.tick(Some(source))?;
                            if self.residual_temporaries[index].0 == *origin {
                                found = Some(index);
                                break;
                            }
                        }
                        if found.is_none() && *optional {
                            continue;
                        }
                        let index = found.ok_or(Error {
                            kind: ErrorKind::InvalidCallPlan,
                            source: Some(source),
                        })?;
                        (self.residual_temporaries.remove(index).1, &[][..])
                    }
                    iir::cleanup::Target::Prepared {
                        construction,
                        slot,
                        value_source,
                    } => {
                        let mut found = None;
                        let fuel = &mut self.budget.steps;
                        for frame in self.prepared_frames.iter_mut().rev() {
                            *fuel = fuel.checked_sub(1).ok_or(Error {
                                kind: ErrorKind::StepsExhausted,
                                source: Some(source),
                            })?;
                            if frame.source == *construction {
                                for (index, origin, storage) in &mut frame.values {
                                    *fuel = fuel.checked_sub(1).ok_or(Error {
                                        kind: ErrorKind::StepsExhausted,
                                        source: Some(source),
                                    })?;
                                    if index == slot && origin == value_source {
                                        found = storage.take();
                                        break;
                                    }
                                }
                                break;
                            }
                        }
                        let storage = found.ok_or(Error {
                            kind: ErrorKind::InvalidCallPlan,
                            source: Some(source),
                        })?;
                        (storage, &[][..])
                    }
                };
                if let Err(error) = self.execute_cleanup_at(&action.program, &storage, fields) {
                    self.cleanup_failed = true;
                    return Err(error);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tuple_context_tests {
    use super::*;
    use nir::Sort;
    use nir::normal_forms::{Head, Kind, Parameter as Input, Role};

    #[test]
    fn callable_context_scan_uses_trusted_tuple_fields_and_bounds_recursion() {
        let id = |local| DeclarationId { package: 71, local };
        let scalar = Term::Primitive(Primitive::Bool);
        let mut package = Package {
            normal_forms: vec![
                Head {
                    collector: None,
                    declaration: id(1),
                    role: Role::Tuple,
                    requirements: vec![],
                    parameters: vec![Input {
                        declaration: id(2),
                        binding: LocalId { owner: 1, index: 0 },
                        kind: Kind::Value,
                        ty: Term::NormalForm {
                            head: id(3),
                            sort: nir::Sort::Type,
                            arguments: vec![Term::Primitive(Primitive::Type)],
                        },
                    }],
                },
                Head {
                    collector: None,
                    declaration: id(3),
                    role: nir::normal_forms::Role::TypeList,
                    requirements: vec![],
                    parameters: vec![Input {
                        declaration: id(4),
                        binding: nir::program::LocalId { owner: 3, index: 0 },
                        kind: nir::normal_forms::Kind::Type,
                        ty: Term::Primitive(nir::Primitive::Type),
                    }],
                },
            ]
            .into(),
            ..Default::default()
        };
        let domain = package.normal_forms[0].parameters[0].ty.clone();
        let tuple = |fields| Term::NormalForm {
            head: id(1),
            sort: Sort::Type,
            arguments: vec![Term::NominalValue {
                ty: Box::new(domain.clone()),
                variant: None,
                fields,
            }],
        };
        let code = Term::Function {
            parameters: vec![],
            result: Box::new(scalar.clone()),
        };
        let nested = tuple(vec![scalar.clone(), tuple(vec![code])]);
        let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
        assert!(vm.cleanup_callable_value(&nested, 0).unwrap());
        assert!(!vm.cleanup_callable_value(&tuple(vec![scalar]), 0).unwrap());
        assert!(!vm.cleanup_callable_value(&tuple(vec![]), 0).unwrap());
        let depth = vm.budget.depth;
        assert_eq!(
            vm.cleanup_callable_value(&nested, depth).unwrap_err().kind,
            ErrorKind::DepthExhausted
        );
        assert!(vm.cleanup_callable_value(&nested, 0).unwrap());
        vm.budget.steps = 0;
        assert!(vm.cleanup_callable_value(&nested, 0).is_err());
        drop(vm);
        package.normal_forms[0].role = Role::Opaque;
        let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
        assert!(!vm.cleanup_callable_value(&nested, 0).unwrap());
    }
}

#[cfg(test)]
mod representation_copy_tests {
    use super::*;

    #[test]
    fn copy_preserves_value_instance_arguments_without_relaxing_type_lists() {
        let package = Package::default();
        let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
        let source = SourceRange { start: 1, end: 2 };
        let declaration = DeclarationId {
            package: 0,
            local: 1,
        };
        let arguments = vec![Term::Bool(true), Term::Primitive(Primitive::Bool)];
        for value in [
            Value::FunctionInstance {
                declaration,
                arguments: arguments.clone(),
            },
            Value::Record {
                declaration,
                arguments: arguments.clone(),
                fields: vec![Value::Bool(false)],
            },
            Value::Variant {
                declaration,
                arguments: arguments.clone(),
                index: 0,
                fields: vec![],
            },
        ] {
            assert_eq!(vm.copy_representation(&value, source, 0).unwrap(), value);
        }
        assert!(
            vm.copy_representation(&crate::test_type_list(vec![Term::Bool(true)]), source, 0)
                .is_err()
        );
        assert!(
            vm.copy_representation(&Value::Type(Term::Bool(true)), source, 0)
                .is_err()
        );
    }

    fn closure(captures: Vec<Value>) -> Value {
        let ids = (0..captures.len())
            .map(|index| LocalId {
                owner: 81,
                index: index as u32,
            })
            .collect::<Vec<_>>();
        Value::Closure(Arc::new(Closure {
            definition_source: Some(SourceRange { start: 0, end: 1 }),
            parameters: vec![],
            environment: ids.iter().copied().zip(captures).collect(),
            capture_order: ids,
            body: Arc::new(Expr {
                source: SourceRange { start: 0, end: 1 },
                ty: Term::Primitive(Primitive::Void),
                kind: K::Unit,
            }),
            ty: Term::Function {
                parameters: vec![],
                result: Box::new(Term::Primitive(Primitive::Void)),
            },
        }))
    }

    #[test]
    fn authorized_pointer_read_detaches_owned_capture_storage() {
        let source = SourceRange { start: 1, end: 2 };
        let cell = Storage::new(Value::Bool(true));
        let mut original = closure(vec![Value::Storage(cell.clone())]);
        let Value::Closure(original_closure) = &mut original else {
            unreachable!()
        };
        let ty = Term::Closure {
            environment: vec![Term::Primitive(Primitive::Bool)],
            signature: Box::new(original_closure.ty.clone()),
        };
        Arc::make_mut(original_closure).ty = ty.clone();
        let storage = Storage::new(original);
        let binding = LocalId {
            owner: 99,
            index: 0,
        };
        let mut environment = Environment::new();
        environment.insert(binding, Value::Pointer(storage.pointer(ty.clone(), vec![])));
        let package = Package::default();
        let mut vm = Interpreter::new(&package, Budget::default())
            .unwrap()
            .with_pointer_copy_permission(&|_| true);
        let expr = Expr {
            ty: ty.clone(),
            source,
            kind: K::ReadPointer(Box::new(Expr {
                ty: Term::Pointer(Box::new(ty)),
                source,
                kind: K::Local(binding),
            })),
        };
        let Flow::Value(Value::Closure(copied)) = vm.eval(&expr, &mut environment).unwrap() else {
            panic!("closure")
        };
        let Value::Storage(copied_cell) = copied.environment.values().next().unwrap() else {
            panic!("capture storage")
        };
        copied_cell
            .pointer(Term::Primitive(Primitive::Bool), vec![])
            .write(Value::Bool(false), |v| {
                matches!(v, Value::Bool(_))
                    .then_some(())
                    .ok_or(ErrorKind::Type)
            })
            .unwrap();
        assert_eq!(copied_cell.read().unwrap(), Value::Bool(false));
        assert_eq!(cell.read().unwrap(), Value::Bool(true));
    }

    #[test]
    fn representation_copy_detaches_nested_capture_cells_and_preserves_pointer_targets() {
        let package = Package::default();
        let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
        let source = SourceRange { start: 0, end: 1 };
        let external = Storage::new(Value::Bool(false));
        let pointer = external.pointer(Term::Primitive(Primitive::Bool), vec![]);
        let original_slot = Storage::new(Value::Bool(false));
        let original = closure(vec![Value::Storage(Storage::new(Value::Tuple(vec![
            closure(vec![Value::Storage(original_slot.clone())]),
            Value::Pointer(pointer.clone()),
        ])))]);
        let copied = vm.copy_representation(&original, source, 0).unwrap();
        let Value::Closure(outer) = copied else {
            panic!("closure")
        };
        let Value::Storage(aggregate) = outer.captured_values().next().unwrap().1 else {
            panic!("storage")
        };
        let Value::Tuple(fields) = aggregate.read().unwrap() else {
            panic!("tuple")
        };
        let Value::Closure(inner) = &fields[0] else {
            panic!("nested closure")
        };
        let Value::Storage(copied_slot) = inner.captured_values().next().unwrap().1 else {
            panic!("nested storage")
        };
        copied_slot
            .pointer(Term::Primitive(Primitive::Bool), vec![])
            .write(Value::Bool(true), |value| {
                matches!(value, Value::Bool(_))
                    .then_some(())
                    .ok_or(ErrorKind::Type)
            })
            .unwrap();
        assert_eq!(copied_slot.read().unwrap(), Value::Bool(true));
        assert_eq!(original_slot.read().unwrap(), Value::Bool(false));
        let Value::Pointer(copied_pointer) = &fields[1] else {
            panic!("pointer")
        };
        copied_pointer
            .write(Value::Bool(true), |value| {
                matches!(value, Value::Bool(_))
                    .then_some(())
                    .ok_or(ErrorKind::Type)
            })
            .unwrap();
        assert_eq!(pointer.read().unwrap(), Value::Bool(true));
        assert_eq!(external.read().unwrap(), Value::Bool(true));
        assert!(vm.copy_representation(&original, source, 128).is_err());
        vm.budget.steps = 0;
        assert!(vm.copy_representation(&original, source, 0).is_err());
        let mut fresh = Interpreter::new(&package, Budget::default()).unwrap();
        assert!(fresh.copy_representation(&original, source, 0).is_ok());
    }

    #[test]
    fn representation_copy_rejects_capture_storage_with_moved_children() {
        let package = Package::default();
        let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
        let storage = Storage::new(Value::Tuple(vec![Value::Bool(true), Value::Bool(false)]));
        storage
            .owned_pointer(Term::Primitive(Primitive::Bool), &[1])
            .unwrap()
            .transfer()
            .unwrap();
        let error = vm
            .copy_representation(
                &closure(vec![Value::Storage(storage)]),
                SourceRange { start: 0, end: 1 },
                0,
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidPointer);
    }
}

#[cfg(test)]
mod copy_budget_tests {
    #[test]
    fn invocation_type_copy_uses_scope_without_granting_constant_export() {
        use super::*;
        let package = Package::default();
        let source = SourceRange { start: 0, end: 1 };
        let parameter = DeclarationId {
            package: 77,
            local: 1,
        };
        let ty = Term::Record(vec![(
            "element".into(),
            Term::Rigid {
                declaration: parameter,
                sort: nir::Sort::Type,
            },
        )]);
        for value in [
            Value::Type(ty.clone()),
            crate::test_type_list(vec![ty.clone()]),
        ] {
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            assert!(vm.checkpoint_representation(&value, source).is_err());
            vm.authorize_abstract_type_parameters(&[parameter]).unwrap();
            assert_eq!(vm.checkpoint_representation(&value, source).unwrap(), value);
            assert!(vm.copy_representation(&value, source, 0).is_err());
            vm.budget.steps = 1;
            assert_eq!(
                vm.checkpoint_representation(&value, source)
                    .unwrap_err()
                    .kind,
                ErrorKind::StepsExhausted
            );
        }
    }

    use super::*;

    #[test]
    fn immutable_payload_summary_does_not_authorize_scoped_root_export() {
        let package = Package::default();
        let parameter = DeclarationId {
            package: 77,
            local: 1,
        };
        let value = Value::List {
            ty: Term::Rigid {
                declaration: parameter,
                sort: nir::Sort::Type,
            },
            values: vec![Value::Bool(true); 32].into(),
        };
        assert!(
            value
                .scoped_copy_work(&BTreeSet::from([parameter]))
                .is_some()
        );
        let Value::List { values, .. } = &value else {
            unreachable!()
        };
        assert!(values.summary().is_some());
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        vm.authorize_abstract_type_parameters(&[parameter]).unwrap();
        let source = SourceRange { start: 0, end: 1 };
        assert!(vm.checkpoint_representation(&value, source).is_ok());
        assert!(vm.copy_representation(&value, source, 0).is_err());
        assert!(vm.checkpoint_representation(&value, source).is_ok());
    }

    #[test]
    fn representation_copy_charges_width_and_type_metadata_before_cloning() {
        let package = Package::default();
        let location = SourceRange { start: 1, end: 2 };
        let source = Value::Tuple(vec![Value::Bool(true); 1024]);
        let mut vm = Interpreter::new(
            &package,
            Budget {
                steps: 16,
                depth: 128,
            },
        )
        .unwrap();
        assert_eq!(
            vm.copy_representation(&source, location, 0)
                .unwrap_err()
                .kind,
            ErrorKind::StepsExhausted
        );
        // Only the outer visit occurred; no child visitor or destination buffer.
        assert_eq!(vm.budget.steps, 14); // World setup and the outer visit each spend one step.
        let Value::Tuple(values) = &source else {
            panic!("tuple")
        };
        assert_eq!(values.len(), 1024);
        let ty = Value::Type(Term::Tuple(vec![Term::Primitive(Primitive::Bool); 64]));
        let mut vm = Interpreter::new(
            &package,
            Budget {
                steps: 16,
                depth: 128,
            },
        )
        .unwrap();
        assert_eq!(
            vm.copy_representation(&ty, location, 0).unwrap_err().kind,
            ErrorKind::StepsExhausted
        );
        let mut fresh = Interpreter::new(&package, Budget::default()).unwrap();
        assert_eq!(
            fresh.copy_representation(&source, location, 0).unwrap(),
            source
        );
        assert_eq!(fresh.copy_representation(&ty, location, 0).unwrap(), ty);
    }

    #[test]
    fn representation_copy_rejects_owned_storage_cycles_and_releases_locks() {
        let package = Package::default();
        let location = SourceRange { start: 1, end: 2 };
        let storage = Storage::new(Value::Unit);
        *storage.0.lock().unwrap() = Value::Tuple(vec![Value::Storage(storage.clone())]);
        let source = Value::Storage(storage.clone());
        let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
        assert_eq!(
            vm.copy_representation(&source, location, 0)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidPointer
        );
        // Break the deliberately malformed host-owned cycle and retry in the
        // same interpreter; no lock or partial copied payload may escape.
        *storage.0.lock().unwrap() = Value::Bool(true);
        let Value::Storage(copied) = vm.copy_representation(&source, location, 0).unwrap() else {
            panic!("storage")
        };
        assert_eq!(copied.read().unwrap(), Value::Bool(true));
        assert_ne!(copied, storage);
    }

    #[test]
    fn representation_copy_respects_configured_depth_without_consuming_source() {
        let package = Package::default();
        let mut vm = Interpreter::new(
            &package,
            Budget {
                steps: 1000,
                depth: 2,
            },
        )
        .unwrap();
        let source = Value::Tuple(vec![Value::Tuple(vec![Value::Bool(true)])]);
        let error = vm
            .copy_representation(&source, SourceRange { start: 1, end: 2 }, 0)
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::DepthExhausted);
        assert_eq!(
            source,
            Value::Tuple(vec![Value::Tuple(vec![Value::Bool(true)])])
        );
    }
}

#[cfg(test)]
mod variant_selection_tests {
    use super::*;
    use iir::cleanup::VariantCase;

    fn subject() -> Storage {
        Storage::new(Value::Variant {
            declaration: DeclarationId {
                package: 1,
                local: 1,
            },
            arguments: vec![],
            index: 0,
            fields: vec![Value::Bool(true)],
        })
    }

    fn case(guards: Vec<(Vec<usize>, usize)>) -> VariantCase {
        VariantCase {
            guards,
            steps: vec![Step::Release {
                path: vec![],
                ty: Term::Primitive(Primitive::Void),
            }],
        }
    }

    fn constructed(storage: &Storage) -> bool {
        storage
            .owned_pointer(Term::Primitive(Primitive::Void), &[])
            .unwrap()
            .is_constructed()
            .unwrap()
    }

    #[test]
    fn selection_rejects_missing_or_ambiguous_cases_before_effects() {
        let package = Package::default();
        for cases in [
            vec![],
            vec![case(vec![(vec![], 1)])],
            vec![case(vec![]), case(vec![(vec![], 0)])],
        ] {
            let storage = subject();
            let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
            let failure = vm
                .cleanup_steps(&[Step::Select { cases }], &storage, &[], 0)
                .unwrap_err();
            assert_eq!(failure.kind, ErrorKind::InvalidCallPlan);
            assert!(constructed(&storage));
        }
    }

    #[test]
    fn enclosing_tag_failure_skips_inactive_payload_paths() {
        let package = Package::default();
        let storage = subject();
        let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
        let step = Step::Select {
            cases: vec![
                case(vec![(vec![], 1), (vec![99], 0)]),
                case(vec![(vec![], 0)]),
            ],
        };
        assert!(step.to_string().contains("variant-case"));
        vm.cleanup_steps(&[step], &storage, &[], 0).unwrap();
        assert!(!constructed(&storage));
    }

    #[test]
    fn selection_budget_failure_preserves_storage_for_fresh_invocation() {
        let package = Package::default();
        for budget in [
            Budget {
                steps: 1,
                ..Budget::default()
            },
            Budget {
                depth: 1,
                ..Budget::default()
            },
        ] {
            let storage = subject();
            let steps = vec![Step::Select {
                cases: vec![case(vec![(vec![], 0)])],
            }];
            let mut vm = Interpreter::new(&package, budget).unwrap();
            let error = vm.cleanup_steps(&steps, &storage, &[], 0).unwrap_err();
            assert!(matches!(
                error.kind,
                ErrorKind::StepsExhausted | ErrorKind::DepthExhausted
            ));
            assert!(constructed(&storage));
            let mut recovered = Interpreter::new(&package, Budget::default()).unwrap();
            recovered.cleanup_steps(&steps, &storage, &[], 0).unwrap();
            assert!(!constructed(&storage));
        }
    }
}

// The cleanup IR uses a common sum representation; error results retain their
// separate Value kind and their error-row identity.
fn cleanup_variant(value: &Value) -> Option<usize> {
    match value {
        Value::Variant { index, .. } => Some(*index),
        Value::Optional { value, .. } => Some(usize::from(value.is_some())),
        Value::ErrorResult { error: None, .. } => Some(0),
        Value::ErrorResult {
            error: Some(index), ..
        } => index.checked_add(1),
        _ => None,
    }
}

#[cfg(test)]
mod conditional_storage_tests {
    use super::*;

    #[test]
    fn released_parent_skips_child_projection_but_live_invalid_path_still_fails() {
        let package = nir::program::Package::default();
        let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
        let ty = Term::Tuple(vec![Term::Primitive(Primitive::Bool)]);
        let storage = Storage::new(Value::Tuple(vec![Value::Bool(true)]));
        let invalid = Program {
            ty: ty.clone(),
            guards: vec![],
            steps: vec![Step::IfConstructed {
                path: vec![1],
                steps: vec![],
            }],
        };
        assert_eq!(
            vm.cleanup_steps(&invalid.steps, &storage, &[], 0)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidPointer
        );
        assert_eq!(
            storage.read().unwrap(),
            Value::Tuple(vec![Value::Bool(true)])
        );
        let cleanup = Program {
            ty: ty.clone(),
            guards: vec![],
            steps: vec![
                Step::Release { path: vec![], ty },
                Step::IfConstructed {
                    path: vec![0],
                    steps: vec![Step::Release {
                        path: vec![0],
                        ty: Term::Primitive(Primitive::Bool),
                    }],
                },
            ],
        };
        vm.cleanup_steps(&cleanup.steps, &storage, &[], 0).unwrap();
        assert_eq!(storage.read().unwrap(), Value::Unit);
    }
}

impl Interpreter<'_> {
    pub(super) fn require_interface_exit_site(&mut self, source: SourceRange) -> Result<(), Error> {
        if self.cleanup_schedule.is_none() {
            return Ok(());
        }
        let key = self
            .cleanup_frame
            .clone()
            .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, Some(source)))?;
        let mut count = 0;
        for scope in self.current_cleanup_scopes(source)? {
            if scope.instance == key && scope.context == self.cleanup_context {
                for site in &scope.sites {
                    self.tick(Some(source))?;
                    count += usize::from(
                        site.source == source
                            && site.boundary
                                == iir::cleanup::Boundary::InterfacePostconditionFailure,
                    );
                }
            }
        }
        if count != 1 {
            return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
        }
        Ok(())
    }

    pub(super) fn check_interface_exit(
        &mut self,
        mut exit: super::InterfaceExit,
        value: &Value,
        source: SourceRange,
        caller: &mut Environment,
    ) -> Result<(), Error> {
        self.retain_prepared(exit.result_slot, source, value)?;
        if let Some(binding) = exit.result_binding {
            exit.environment.insert(binding, value.clone());
        }
        for condition in &exit.conditions {
            if !self.check_predicate_shape(condition)? {
                return Err(self.failure(ErrorKind::Type, Some(condition.source)));
            }
            let evaluated = match self.eval(condition, &mut exit.environment)? {
                Flow::Value(value) => value,
                _ => {
                    return Err(self.failure(ErrorKind::InvalidControlFlow, Some(condition.source)));
                }
            };
            let Value::Bool(passed) = Self::concrete_value(evaluated, condition.source)? else {
                return Err(self.failure(ErrorKind::Type, Some(condition.source)));
            };
            self.events.push(Event::CheckPredicate {
                source: condition.source,
                passed,
            });
            if !passed {
                self.cleanup_site(
                    source,
                    iir::cleanup::Boundary::InterfacePostconditionFailure,
                    caller,
                )?;
                return Err(
                    self.failure(ErrorKind::ProgramContractRejected, Some(condition.source))
                );
            }
        }
        self.transfer_prepared();
        Ok(())
    }
}

#[cfg(test)]
mod borrowed_checkpoint_tests {
    use super::*;

    #[test]
    fn borrowed_input_admission_rejects_wrong_list_payloads_without_mutation() {
        use nir::normal_forms::{Head, Kind, Parameter as Input, Role};
        let id = DeclarationId {
            package: 1,
            local: 1,
        };
        let binding = LocalId { owner: 1, index: 0 };
        let ty = Term::NormalForm {
            head: id,
            sort: nir::Sort::Type,
            arguments: vec![Term::Primitive(Primitive::Bool)],
        };
        let package = Package {
            normal_forms: vec![Head {
                collector: None,
                declaration: id,
                role: Role::TypeList,
                requirements: vec![],
                parameters: vec![Input {
                    declaration: DeclarationId {
                        package: 1,
                        local: 2,
                    },
                    binding,
                    kind: Kind::Type,
                    ty: Term::Primitive(Primitive::Type),
                }],
            }]
            .into(),
            ..Default::default()
        };
        let signature = Term::Function {
            parameters: vec![nir::Parameter {
                sort: nir::Sort::Runtime,
                ty: ty.clone(),
            }],
            result: Box::new(Term::Primitive(Primitive::Void)),
        };
        let source = SourceRange { start: 1, end: 2 };
        for (payload, valid) in [(Value::Bool(true), true), (Value::Char('x'), false)] {
            let original = Value::List {
                ty: ty.clone(),
                values: vec![payload].into(),
            };
            let storage = Storage::new(original.clone());
            for by_reference in [false, true] {
                let argument = if by_reference {
                    Value::ComptimeReference(value_reference::ValueReference::root(storage.clone()))
                } else {
                    original.clone()
                };
                let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
                let result = vm.bind_invocation_inputs(
                    &[binding],
                    vec![argument],
                    &signature,
                    &mut Environment::new(),
                    source,
                    None,
                );
                if valid {
                    assert!(result.is_ok());
                } else {
                    assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
                }
                assert_eq!(storage.read().unwrap(), original);
            }
        }
    }

    #[test]
    fn ordinary_value_admission_rebinds_the_domain_after_type_inputs() {
        let package = Package::default();
        let source = SourceRange { start: 3, end: 5 };
        let parameters = [
            LocalId { owner: 1, index: 0 },
            LocalId { owner: 1, index: 1 },
        ];
        let signature = Term::Function {
            parameters: vec![
                nir::Parameter {
                    sort: nir::Sort::Type,
                    ty: Term::Primitive(Primitive::Type),
                },
                nir::Parameter {
                    sort: nir::Sort::Runtime,
                    ty: Term::Bound {
                        depth: 0,
                        index: 0,
                        sort: nir::Sort::Type,
                    },
                },
            ],
            result: Box::new(Term::Primitive(Primitive::Void)),
        };
        for domain in [Primitive::Bool, Primitive::Char] {
            for value in [Value::Bool(true), Value::Char('x')] {
                let valid = matches!(
                    (domain, &value),
                    (Primitive::Bool, Value::Bool(_)) | (Primitive::Char, Value::Char(_))
                );
                for referenced in [false, true] {
                    let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
                    let argument = if referenced {
                        Value::ComptimeReference(value_reference::ValueReference::root(
                            Storage::new(value.clone()),
                        ))
                    } else {
                        value.clone()
                    };
                    let mut environment = Environment::new();
                    let result = vm.bind_invocation_inputs(
                        &parameters,
                        vec![Value::Type(Term::Primitive(domain)), argument],
                        &signature,
                        &mut environment,
                        source,
                        None,
                    );
                    if valid {
                        assert!(result.unwrap().is_some());
                        assert!(environment.contains_key(&parameters[1]));
                    } else {
                        assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
                        assert!(!environment.contains_key(&parameters[1]));
                    }
                }
            }
        }
    }

    #[test]
    fn borrowed_object_admission_rejects_forged_payloads_without_mutation() {
        let package = Package::default();
        let source = SourceRange { start: 2, end: 4 };
        let binding = LocalId { owner: 1, index: 0 };
        let signature = Term::Function {
            parameters: vec![nir::Parameter {
                sort: nir::Sort::Runtime,
                ty: Term::Primitive(Primitive::Object),
            }],
            result: Box::new(Term::Primitive(Primitive::Void)),
        };
        for (payload, valid) in [(Value::Bool(true), true), (Value::Char('x'), false)] {
            let original = Value::Object(Object::from_entries(vec![ObjectEntry::Value(
                ObjectValue {
                    ty: Term::Primitive(Primitive::Bool),
                    value: payload,
                },
            )]));
            let storage = Storage::new(original.clone());
            for by_reference in [false, true] {
                let argument = if by_reference {
                    Value::ComptimeReference(value_reference::ValueReference::root(storage.clone()))
                } else {
                    original.clone()
                };
                let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
                let result = vm.bind_invocation_inputs(
                    &[binding],
                    vec![argument],
                    &signature,
                    &mut Environment::new(),
                    source,
                    None,
                );
                if valid {
                    assert!(result.is_ok());
                } else {
                    assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
                }
                assert_eq!(storage.read().unwrap(), original);
            }
        }
    }

    #[test]
    fn borrowed_numeric_payloads_charge_their_full_representation() {
        use comptime_runtime::{Integer, bitvec::BitVec, decimal::DecimalValue};

        let package = Package::default();
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let source = SourceRange { start: 5, end: 11 };
        let mut construction = comptime_runtime::Budget::default();
        let integer = Value::Integer(Integer::from_u128(u128::MAX));
        let bits =
            Value::BitVec(BitVec::from_words(96, &[u32::MAX; 3], &mut construction).unwrap());
        let decimal =
            Value::Float(DecimalValue::parse_literal("123.45e100", &mut construction).unwrap());
        let tuple = Value::Tuple(vec![integer.clone(), bits.clone(), decimal.clone()]);

        // Each visit costs one step, followed by limbs, decimal digits and
        // exponent limbs, or one step per tuple slot.
        for (value, cost) in [(integer, 5), (bits, 4), (decimal, 7), (tuple, 20)] {
            for steps in 0..cost {
                vm.budget.steps = steps;
                let error = vm
                    .check_borrowed_representation(&value, source, 0)
                    .unwrap_err();
                assert_eq!(
                    (error.kind, error.source),
                    (ErrorKind::StepsExhausted, Some(source))
                );
            }
            vm.budget.steps = cost;
            vm.check_borrowed_representation(&value, source, 0).unwrap();
            assert_eq!(vm.remaining_steps(), 0);
            vm.budget.steps = cost;
            assert_eq!(vm.checkpoint_representation(&value, source).unwrap(), value);
            assert_eq!(vm.remaining_steps(), 0);
        }
    }

    #[test]
    fn borrowed_containers_preserve_checkpoint_failures_depth_and_work() {
        let source = SourceRange { start: 3, end: 7 };
        let package = Package::default();
        let list = |values: Vec<Value>| Value::List {
            ty: Term::Primitive(Primitive::Bool),
            values: values.into(),
        };
        // Checkpointing checks representation work, not the list's declared
        // element domain. Invocation admission separately rejects bad domains.
        let object = |value, ty| {
            Value::Object(Object::from_entries(vec![ObjectEntry::Property {
                key: "payload_多字节".into(),
                value: ObjectValue { ty, value },
            }]))
        };
        let mut cases = vec![
            object(Value::Bool(true), Term::Primitive(Primitive::Bool)),
            object(Value::Bool(true), Term::Bool(false)),
            object(
                object(Value::Bool(false), Term::Primitive(Primitive::Bool)),
                Term::Primitive(Primitive::Object),
            ),
            list(vec![object(
                Value::Bool(true),
                Term::Primitive(Primitive::Bool),
            )]),
            object(
                crate::test_type_list(vec![Term::Primitive(Primitive::Bool); 4]),
                Term::Primitive(Primitive::Type),
            ),
            Value::Object(Object::from_entries(vec![])),
            crate::test_type_list(vec![Term::Primitive(Primitive::Bool); 8]),
            crate::test_type_list(vec![Term::Bool(true)]),
            list(vec![Value::Bool(true); 16]),
            list(vec![list(vec![Value::Bool(false); 4]); 4]),
            list(vec![Value::Tuple(vec![Value::Bool(true)])]),
            crate::test_type_list(vec![Term::Rigid {
                declaration: DeclarationId {
                    package: 1,
                    local: 99,
                },
                sort: nir::Sort::Type,
            }]),
        ];
        let declaration = DeclarationId {
            package: 1,
            local: 9,
        };
        for payload in [
            Value::Bool(true),
            Value::Type(Term::Tuple(vec![Term::Primitive(Primitive::Bool); 4])),
            Value::Type(Term::Bool(false)),
            list(vec![Value::Bool(false); 4]),
        ] {
            cases.push(Value::Tuple(vec![payload.clone(); 3]));
            cases.push(Value::AnonymousRecord(vec![(
                "字段".into(),
                payload.clone(),
            )]));
            for arguments in [
                vec![],
                vec![Term::Bool(true)],
                vec![Term::Rigid {
                    declaration,
                    sort: nir::Sort::Type,
                }],
            ] {
                cases.push(Value::Record {
                    declaration,
                    arguments: arguments.clone(),
                    fields: vec![payload.clone()],
                });
                cases.push(Value::Variant {
                    declaration,
                    arguments,
                    index: 2,
                    fields: vec![payload.clone()],
                });
            }
            for ty in [Term::Primitive(Primitive::Bool), Term::Bool(false)] {
                cases.push(Value::Optional {
                    ty: ty.clone(),
                    value: None,
                });
                cases.push(Value::Optional {
                    ty: ty.clone(),
                    value: Some(Box::new(payload.clone())),
                });
                cases.push(Value::Newtype {
                    ty: ty.clone(),
                    value: Box::new(payload.clone()),
                });
                cases.push(Value::ErrorResult {
                    ty,
                    error: Some(0),
                    value: Box::new(payload.clone()),
                });
            }
        }
        for value in &cases {
            for depth in [1, 2, 128] {
                for steps in 0..100 {
                    for comptime in [false, true] {
                        let budget = Budget { steps, depth };
                        let mut copied =
                            Interpreter::for_comptime(&package, Budget::default()).unwrap();
                        let mut borrowed =
                            Interpreter::for_comptime(&package, Budget::default()).unwrap();
                        copied.comptime_only = comptime;
                        borrowed.comptime_only = comptime;
                        copied.budget = budget;
                        borrowed.budget = budget;
                        let expected = copied
                            .checkpoint_representation(value, source)
                            .map(drop)
                            .map_err(|error| (error.kind, error.source));
                        let actual = borrowed
                            .check_borrowed_representation(value, source, 0)
                            .map_err(|error| (error.kind, error.source));
                        assert_eq!(
                            actual, expected,
                            "depth={depth} steps={steps} value={value:?}"
                        );
                        assert_eq!(borrowed.remaining_steps(), copied.remaining_steps());
                    }
                }
            }
        }
    }
}
