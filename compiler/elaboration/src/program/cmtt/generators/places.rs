//! Generator data frames reuse invocation-owned cells while retaining checked
//! immutable snapshots for elaboration and quote construction. Updates publish
//! snapshots together; failed execution or freezing restores the original cells.
use super::*;

impl Checker<'_, '_> {
    /// Storage observations need the same nominal and representation world as
    /// invocation. An empty package cannot validate captured payload domains.
    pub(super) fn generator_storage_world(&mut self, span: Span) -> Result<n::Package, Error> {
        let before = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let mut fuel = before;
        let checked = (|| {
            nir::copy_budget::charge_representation_metadata(
                self.structs.values(),
                self.newtypes.values(),
                self.enums.values(),
                &mut fuel,
            )?;
            for (owner, parameters) in &self.normal_parameters {
                nir::copy_budget::charge_normal_form_payload(
                    parameters.iter().map(|(_, _, domain)| domain),
                    self.requirements.get(owner).map_or(&[], Vec::as_slice),
                    self.capabilities.get(owner).map_or(&[], Vec::as_slice),
                    &mut fuel,
                )?;
            }
            Ok::<_, nir::copy_budget::CopyBudgetExhausted>(())
        })();
        self.required_steps -= (before - fuel) as u64;
        checked.map_err(|failure| {
            error(
                span,
                format!("generator storage world capture budget exhausted: {failure:?}"),
            )
        })?;
        Ok(n::Package {
            target: self.target,
            normal_forms: self.normal_form_metadata(),
            structs: self.structs.values_snapshot(),
            newtypes: self.newtypes.values_snapshot(),
            enums: self.enums.values_snapshot(),
            ..Default::default()
        })
    }

    pub(in crate::program) fn read_generator_cell(
        &mut self,
        cell: &GeneratorCell,
        span: Span,
    ) -> Result<comptime_interpretor::Value, Error> {
        let package = self.generator_storage_world(span)?;
        storage_observation::with_storage_vm(
            &package,
            &mut self.required_steps,
            span,
            "generator storage",
            "read",
            |vm| match cell {
                GeneratorCell::Owned(cell) => vm.read_owned_value(cell),
                GeneratorCell::Reference(reference) => vm.read_referenced_value(reference),
            },
        )
    }

    pub(super) fn checkpoint_generator_cells(
        &mut self,
        roots: &[comptime_interpretor::Value],
        span: Span,
    ) -> Result<comptime_interpretor::OwnedGraphCheckpoint, Error> {
        // Rollback retains this invocation's existing cells; it neither reads
        // a source value nor admits it into another world. Reuse the same
        // metered graph retention as checking transactions. Actual reads,
        // invocation inputs and result publication keep their domain checks.
        comptime_interpretor::OwnedGraphCheckpoint::capture_retained(
            roots,
            &mut self.required_steps,
        )
        .map_err(|failure| match failure {
            comptime_interpretor::ErrorKind::StepsExhausted => {
                error(span, "generator checkpoint step budget exhausted")
            }
            comptime_interpretor::ErrorKind::DepthExhausted => {
                error(span, "generator checkpoint depth budget exhausted")
            }
            other => error(
                span,
                format!("generator checkpoint capture failed: {other:?}"),
            ),
        })
    }

    pub(in crate::program::cmtt) fn generator_value_needs_live_storage(
        &mut self,
        value: &comptime_interpretor::Value,
        span: Span,
    ) -> Result<bool, Error> {
        use comptime_interpretor::Value;
        let mut pending = vec![(value, 0usize)];
        let mut live = false;
        let mut callbacks = Vec::new();
        let mut runtime_callback = false;
        while let Some((value, depth)) = pending.pop() {
            self.required_steps = self
                .required_steps
                .checked_sub(1)
                .ok_or_else(|| error(span, "generator live data inspection budget exhausted"))?;
            if depth >= 128 {
                return Err(error(span, "generator live data nesting limit exceeded"));
            }
            match value {
                Value::Pointer(_) => {
                    return Err(error(
                        span,
                        "runtime pointer values cannot inhabit generator data",
                    ));
                }
                Value::ComptimeReference(_) => live = true,
                Value::Closure(closure) if closure.ty().is_comptime_callable() => {
                    // Within one invocation, forwarding an owned environment
                    // must preserve its identity and subsequent state updates.
                    // Snapshot materialization is a separate staging boundary.
                    live |= closure.captured_values().len() != 0;
                    callbacks.push(value)
                }
                // Declaration identities carry no runtime capture storage.
                // Validate their instance inputs alongside owned callbacks;
                // actual invocation remains subject to the phase checker.
                Value::IirCallable(_)
                | Value::FunctionInstance { .. }
                | Value::RuntimeTraitMethod(_) => callbacks.push(value),
                Value::Closure(_) => runtime_callback = true,
                _ => {}
            }
            value.try_for_each_data_field(|_, field| {
                self.required_steps = self.required_steps.checked_sub(1).ok_or_else(|| {
                    error(span, "generator live data inspection budget exhausted")
                })?;
                pending.push((field, depth + 1));
                Ok::<_, Error>(())
            })?;
        }
        if live {
            if runtime_callback {
                return Err(error(
                    span,
                    "live generator aggregate contains a runtime callback",
                ));
            }
            self.validate_generator_live_callbacks(&callbacks, span)?;
        }
        Ok(live)
    }

    pub(super) fn is_code_collection_cell(
        &self,
        id: n::LocalId,
        value: &comptime_interpretor::Value,
    ) -> bool {
        let comptime_interpretor::Value::Tuple(fields) = value else {
            return false;
        };
        self.variadic_code_input_at(id).is_some()
            || (!fields.is_empty()
                && fields
                    .iter()
                    .all(|entry| matches!(entry, comptime_interpretor::Value::Code(_))))
    }

    pub(super) fn refresh_generator_cells(&mut self, span: Span) -> Result<(), Error> {
        let cells = self
            .generator_cells
            .iter()
            .map(|(id, (snapshot, cell))| (*id, snapshot.ty.clone(), cell.clone()))
            .collect::<Vec<_>>();
        let mut updated = BTreeMap::new();
        for (id, ty, cell) in cells {
            let value = self.read_generator_cell(&cell, span)?;
            if self.is_code_collection_cell(id, &value) {
                continue;
            }
            let snapshot = if self.generator_value_needs_live_storage(&value, span)? {
                n::Expr {
                    source: source(span),
                    ty,
                    kind: K::Local(id),
                }
            } else {
                self.materialize_generator_data(value, ty, span)?
            };
            constants::charge_copy(&snapshot, &mut self.required_steps, span)?;
            updated.insert(id, (snapshot, cell));
        }
        for (id, (snapshot, cell)) in updated {
            self.generator_data.insert(id, Some(snapshot.clone()));
            self.generator_cells.insert(id, (snapshot, cell));
        }
        Ok(())
    }

    fn generator_snapshot_checks(
        &mut self,
        place: n::Expr,
        snapshot: &n::Expr,
        statements: &mut Vec<n::Expr>,
        span: Span,
        depth: usize,
    ) -> Result<(), Error> {
        self.required_steps = self
            .required_steps
            .checked_sub(1)
            .ok_or_else(|| error(span, "generator snapshot check budget exhausted"))?;
        if depth >= 128 {
            return Err(error(
                span,
                "generator snapshot check nesting limit exceeded",
            ));
        }
        match &snapshot.kind {
            K::Literal(literal) => {
                constants::charge_copy(snapshot, &mut self.required_steps, span)?;
                let nan = match literal {
                    n::Literal::Float32(bits) => f32::from_bits(*bits).is_nan(),
                    n::Literal::Float64(bits) => f64::from_bits(*bits).is_nan(),
                    _ => false,
                };
                let predicate = if nan {
                    // NaN is not equal to its saved literal. Preserve the
                    // unordered fact without inventing a reflexive equality.
                    constants::charge_copy(&place, &mut self.required_steps, span)?;
                    K::Not(Box::new(n::Expr {
                        source: source(span),
                        ty: p(P::Bool),
                        kind: K::ScalarEqual(Box::new(place.clone()), Box::new(place)),
                    }))
                } else if matches!(literal, n::Literal::BitVec { .. }) {
                    K::BitEqual(Box::new(place), Box::new(snapshot.clone()))
                } else if place.ty == p(P::Integer) {
                    K::IntegerBinary {
                        op: n::IntegerOp::Equal,
                        left: Box::new(place),
                        right: Box::new(snapshot.clone()),
                    }
                } else {
                    K::ScalarEqual(Box::new(place), Box::new(snapshot.clone()))
                };
                statements.push(n::Expr {
                    source: source(span),
                    ty: p(P::Void),
                    kind: K::CheckPredicate(Box::new(n::Expr {
                        source: source(span),
                        ty: p(P::Bool),
                        kind: predicate,
                    })),
                });
            }
            K::Record {
                declaration,
                fields,
            } => {
                for (index, field) in fields.iter().enumerate() {
                    constants::charge_copy(&place, &mut self.required_steps, span)?;
                    let projection = n::Expr {
                        source: source(span),
                        ty: field.ty.clone(),
                        kind: K::Field {
                            value: Box::new(place.clone()),
                            declaration: *declaration,
                            index,
                        },
                    };
                    self.generator_snapshot_checks(projection, field, statements, span, depth + 1)?;
                }
            }
            K::AnonymousRecord { fields } => {
                if let Term::Record(types) = self.structural_type(&snapshot.ty, span)? {
                    for (index, ((name, _), field)) in types.iter().zip(fields).enumerate() {
                        constants::charge_copy(&place, &mut self.required_steps, span)?;
                        let projection = n::Expr {
                            source: source(span),
                            ty: field.ty.clone(),
                            kind: K::AnonymousField {
                                value: Box::new(place.clone()),
                                name: name.clone(),
                                index,
                            },
                        };
                        self.generator_snapshot_checks(
                            projection,
                            field,
                            statements,
                            span,
                            depth + 1,
                        )?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn assign_generator_place(
        &mut self,
        target: &Expr<'_>,
        value: &Expr<'_>,
        op: Option<BinOp>,
    ) -> Result<(), Error> {
        let mut root = target;
        loop {
            self.required_steps = self
                .required_steps
                .checked_sub(1)
                .ok_or_else(|| error(target.span, "generator place traversal budget exhausted"))?;
            match root.kind {
                H::Projection(inner, _) | H::Index(inner, _) | H::TakeBitVec(inner) => root = inner,
                H::ResolvedLocal(..) | H::ResolvedFnParam(..) => {
                    if !self.generator_data.contains_key(&binding(root)?) {
                        return Err(error(
                            target.span,
                            "generator place assignment cannot modify runtime context or code storage",
                        ));
                    }
                    break;
                }
                H::Deref(_) => {
                    return Err(error(
                        target.span,
                        "pointer operations cannot execute at comptime; use value-reference self",
                    ));
                }
                H::SelfValue => break,
                _ => {
                    return Err(error(
                        target.span,
                        "generator assignment requires an owned data place",
                    ));
                }
            }
        }
        let assignment = Expr {
            kind: match op {
                Some(op) => H::AssignOp(op, target, value),
                None => H::Assign(target, value),
            },
            ..target.clone()
        };
        self.generator_data_frame(&assignment, Some(&p(P::Void)))?;
        Ok(())
    }

    /// Retain the checked place identity for a comptime self argument. The
    /// ordinary data frame evaluates computed receivers once and publishes any
    /// prior effects; local projections then share the original owning cell.
    pub(in crate::program::cmtt) fn generator_receiver_argument(
        &mut self,
        value: &Expr<'_>,
        expected: Option<&Term>,
        context: Option<&crate::calls::InputContext>,
    ) -> Result<(comptime_interpretor::Value, Term), Error> {
        let mut place = None;
        let evaluated = self
            .generator_data_frame_with(value, |this| {
                let checked = match context {
                    Some(context) => this.input_context_expression(value, context)?,
                    None => this.expr(value, expected)?,
                };
                let mut base = &checked;
                let mut fields = Vec::new();
                loop {
                    this.required_steps = this
                        .required_steps
                        .checked_sub(1)
                        .ok_or_else(|| error(value.span, "generator receiver budget exhausted"))?;
                    if fields.len() >= 128 {
                        return Err(error(
                            value.span,
                            "generator receiver nesting limit exceeded",
                        ));
                    }
                    match &base.kind {
                        K::Field {
                            value,
                            declaration,
                            index,
                        } => {
                            fields.push((n::FieldOwner::Nominal(*declaration), *index));
                            base = value;
                        }
                        K::AnonymousField { value, index, .. } => {
                            fields.push((n::FieldOwner::Anonymous, *index));
                            base = value;
                        }
                        K::Local(binding) => {
                            fields.reverse();
                            place = Some((*binding, fields));
                            break;
                        }
                        _ => break,
                    }
                }
                Ok(checked)
            })?
            .ok_or_else(|| error(value.span, "generator receiver requires completed inputs"))?;
        let (data, ty) = evaluated;
        let reference = if let Some((binding, fields)) = place {
            if let Some((_, cell)) = self.generator_cells.get(&binding) {
                let mut reference = match cell {
                    GeneratorCell::Owned(cell) => {
                        comptime_interpretor::ValueReference::from_storage(cell.clone())
                    }
                    GeneratorCell::Reference(reference) => reference.clone(),
                };
                if fields.is_empty() && self.immutable.contains(&binding) {
                    reference.prohibit_rebind();
                }
                reference
                    .project(&fields, &mut self.required_steps)
                    .map_err(|cause| {
                        error(
                            value.span,
                            format!("generator receiver projection failed: {cause:?}"),
                        )
                    })?
            } else {
                comptime_interpretor::ValueReference::owned(data)
            }
        } else {
            comptime_interpretor::ValueReference::owned(data)
        };
        Ok((
            comptime_interpretor::Value::ComptimeReference(reference),
            ty,
        ))
    }

    pub(in crate::program::cmtt) fn generator_data_expression(
        &mut self,
        value: &Expr<'_>,
        expected: Option<&Term>,
    ) -> Result<(comptime_interpretor::Value, Term), Error> {
        self.generator_data_expression_in_context(value, expected, None)
    }

    /// A data argument belongs to the generator invocation, even when its
    /// call site belongs to the runtime body of a quoted expression or pattern.
    fn in_generator_data_phase<T>(&mut self, check: impl FnOnce(&mut Self) -> T) -> T {
        let code_body = std::mem::replace(&mut self.in_code_body, false);
        let required = std::mem::replace(&mut self.in_required_comptime, true);
        let result = check(self);
        self.in_required_comptime = required;
        self.in_code_body = code_body;
        result
    }

    pub(in crate::program::cmtt) fn check_generator_data_input(
        &mut self,
        value: &Expr<'_>,
        expected: Option<&Term>,
        context: Option<&crate::calls::InputContext>,
    ) -> Result<n::Expr, Error> {
        let checked = self.in_generator_data_phase(|this| match context {
            Some(context) => this.input_context_expression(value, context),
            None => this.expr(value, expected),
        })?;
        self.validate_generator_data(&checked, value.span)?;
        Ok(checked)
    }

    pub(in crate::program::cmtt) fn generator_data_expression_in_context(
        &mut self,
        value: &Expr<'_>,
        expected: Option<&Term>,
        context: Option<&crate::calls::InputContext>,
    ) -> Result<(comptime_interpretor::Value, Term), Error> {
        if self.data_consumer_call(value)?.is_some() {
            // This argument has reached its source-ordered construction boundary.
            // Retain partial result evidence without sending the call through
            // ordinary expression checking, which must not execute consumers.
            let saved = self.structural_result_context.take();
            self.structural_result_context = context.map(|context| (value.hir_id, context.clone()));
            let expected = match context {
                Some(crate::calls::InputContext::Known(ty)) => Some(ty),
                _ => expected,
            };
            let result = self.required_data_consumer(value, expected);
            self.structural_result_context = saved;
            return result;
        }
        if self.generator_data.is_empty() {
            let Some(context) = context else {
                return self.required_typed_expression(value, expected);
            };
            let checked =
                self.in_generator_data_phase(|this| this.input_context_expression(value, context))?;
            return self.required_normal_input(value, checked, vec![]);
        }
        self.generator_data_frame_in_context(value, expected, context)?
            .ok_or_else(|| {
                error(
                    value.span,
                    "generator data invocation requires completed inputs",
                )
            })
    }

    fn generator_data_frame(
        &mut self,
        value: &Expr<'_>,
        expected: Option<&Term>,
    ) -> Result<Option<(comptime_interpretor::Value, Term)>, Error> {
        self.generator_data_frame_in_context(value, expected, None)
    }

    fn generator_data_frame_in_context(
        &mut self,
        value: &Expr<'_>,
        expected: Option<&Term>,
        context: Option<&crate::calls::InputContext>,
    ) -> Result<Option<(comptime_interpretor::Value, Term)>, Error> {
        self.generator_data_frame_with(value, |this| match context {
            Some(context) => this.input_context_expression(value, context),
            None => this.expr(value, expected),
        })
    }

    pub(in crate::program::cmtt) fn generator_data_frame_with(
        &mut self,
        value: &Expr<'_>,
        check: impl FnOnce(&mut Self) -> Result<n::Expr, Error>,
    ) -> Result<Option<(comptime_interpretor::Value, Term)>, Error> {
        self.in_generator_data_phase(|this| this.evaluate_generator_data_frame(value, check))
    }

    fn evaluate_generator_data_frame(
        &mut self,
        value: &Expr<'_>,
        check: impl FnOnce(&mut Self) -> Result<n::Expr, Error>,
    ) -> Result<Option<(comptime_interpretor::Value, Term)>, Error> {
        // Keep every owned data binding as a local while checking the update.
        // Both selectors and RHS may modify siblings or other owned objects.
        // Only referenced roots enter the invocation as shared owned cells.
        self.required_steps = self
            .required_steps
            .checked_sub(self.generator_data.len() as u64)
            .ok_or_else(|| error(value.span, "generator update frame budget exhausted"))?;
        let previous = self
            .generator_data
            .iter_mut()
            .map(|(id, value)| (*id, value.take()))
            .collect::<BTreeMap<_, _>>();
        let outer_invalidation = std::mem::take(&mut self.generator_schema_invalidated);
        let mut checkpoint = None;
        let result = (|| {
            if !self.checking_code_generator {
                for (binding, stored) in &previous {
                    if self.immutable.contains(binding)
                        && let Some(stored) = stored
                    {
                        self.record_observed_initializer(
                            &n::Pattern::Binding {
                                binding: *binding,
                                inner: Box::new(n::Pattern::Wild),
                            },
                            stored,
                            value.span,
                        )?;
                    }
                }
            }
            // Immutable Type values are elaboration evidence as well as
            // data. Keep them available for annotations and type arguments.
            // Mutable bindings remain symbolic until this frame executes.
            for (id, stored) in &previous {
                if self.immutable.contains(id)
                    && let Some(stored) = stored
                    && matches!(stored.kind, K::TypeValue(_))
                {
                    constants::charge_copy(stored, &mut self.required_steps, value.span)?;
                    self.generator_data.insert(*id, Some(stored.clone()));
                }
            }
            let checked = check(self)?;
            self.validate_generator_data(&checked, value.span)?;
            if self.checking_code_generator {
                return Ok(None);
            }
            let result_ty = checked.ty.clone();
            let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
            let free = nir::free_bindings::collect(&checked, &mut fuel);
            self.required_steps = fuel as u64;
            let free = free.map_err(|message| error(value.span, message))?;
            let mut statements = Vec::new();
            let mut outputs = Vec::new();
            let mut identities = Vec::new();
            let mut live = Vec::new();
            let mut cells = BTreeMap::new();
            for id in free {
                let stored = previous
                    .get(&id)
                    .and_then(Option::as_ref)
                    .ok_or_else(|| error(value.span, "generator data place is not completed"))?;
                constants::charge_copy(stored, &mut self.required_steps, value.span)?;
                let ty =
                    self.locals.get(&id).cloned().ok_or_else(|| {
                        error(value.span, "generator data place root has no type")
                    })?;
                let cell = match self.generator_cells.get(&id) {
                    Some((snapshot, cell)) if snapshot == stored => cell.clone(),
                    _ => {
                        let (initial, _) =
                            self.required_normal_input(value, stored.clone(), vec![])?;
                        GeneratorCell::owned(initial)
                    }
                };
                live.push((id, ty.clone(), cell.value()));
                cells.insert(id, cell);
                self.generator_snapshot_checks(
                    n::Expr {
                        source: source(value.span),
                        ty: ty.clone(),
                        kind: K::Local(id),
                    },
                    stored,
                    &mut statements,
                    value.span,
                    0,
                )?;
                outputs.push(n::Expr {
                    ty: ty.clone(),
                    source: source(value.span),
                    kind: K::Local(id),
                });
                identities.push((id, ty));
            }
            let result_id = self.spread_binding(value.span)?;
            statements.push(n::Expr {
                ty: p(P::Void),
                source: source(value.span),
                kind: K::Let {
                    binding: result_id,
                    value: Box::new(checked),
                },
            });
            outputs.push(n::Expr {
                ty: result_ty.clone(),
                source: source(value.span),
                kind: K::Local(result_id),
            });
            let ty = self.tuple_value_type(
                outputs.iter().map(|output| output.ty.clone()).collect(),
                value.span,
            )?;
            let body = n::Expr {
                ty: ty.clone(),
                source: source(value.span),
                kind: K::Block {
                    statements,
                    result: Some(Box::new(n::Expr {
                        ty,
                        source: source(value.span),
                        kind: K::Tuple(outputs),
                    })),
                },
            };
            let roots = live
                .iter()
                .map(|(_, _, value)| value.clone())
                .chain(self.generator_cells.values().map(|(_, cell)| cell.value()))
                .collect::<Vec<_>>();
            checkpoint = Some(self.checkpoint_generator_cells(&roots, value.span)?);
            let (updated, _) = self.required_live_input(value, body, vec![], live)?;
            let comptime_interpretor::Value::Tuple(mut updated) = updated else {
                return Err(error(
                    value.span,
                    "generator update frame returned invalid state",
                ));
            };
            if updated.len() != identities.len() + 1 {
                return Err(error(
                    value.span,
                    "generator update frame returned invalid arity",
                ));
            }
            let output = updated
                .pop()
                .ok_or_else(|| error(value.span, "generator update frame returned empty state"))?;
            let mut completed = BTreeMap::new();
            for ((id, ty), stored) in identities.into_iter().zip(updated) {
                let snapshot = if self.is_code_collection_cell(id, &stored)
                    || self.generator_value_needs_live_storage(&stored, value.span)?
                {
                    n::Expr {
                        source: source(value.span),
                        ty,
                        kind: K::Local(id),
                    }
                } else {
                    self.materialize_generator_data(stored, ty, value.span)?
                };
                // The cache copy and equality check are bounded by this
                // same checked snapshot; publication happens as one batch.
                constants::charge_copy(&snapshot, &mut self.required_steps, value.span)?;
                completed.insert(id, Some(snapshot));
            }
            // A pointer write may change an owner absent from this
            // expression's syntactic free bindings. Refresh those owners
            // before publishing any of the new snapshots.
            let indirect = self
                .generator_cells
                .iter()
                .filter(|(id, _)| {
                    !cells.contains_key(id)
                        && previous.contains_key(id)
                        && !self.immutable.contains(id)
                })
                .map(|(id, (snapshot, cell))| (*id, snapshot.ty.clone(), cell.clone()))
                .collect::<Vec<_>>();
            for (id, ty, cell) in indirect {
                let stored = self.read_generator_cell(&cell, value.span)?;
                if self.is_code_collection_cell(id, &stored) {
                    continue;
                }
                let snapshot = if self.generator_value_needs_live_storage(&stored, value.span)? {
                    n::Expr {
                        source: source(value.span),
                        ty,
                        kind: K::Local(id),
                    }
                } else {
                    self.materialize_generator_data(stored, ty, value.span)?
                };
                constants::charge_copy(&snapshot, &mut self.required_steps, value.span)?;
                completed.insert(id, Some(snapshot));
                cells.insert(id, cell);
            }
            Ok(Some((completed, output, result_ty, cells)))
        })();
        if !self.checking_code_generator {
            self.input_facts.partial.clear();
        }
        self.generator_data = previous;
        let invalidated = self.generator_schema_invalidated;
        self.generator_schema_invalidated |= outer_invalidation;
        if self.checking_code_generator && invalidated {
            // A nested write invalidates the suspended snapshots as well.
            self.forget_generator_schema_evidence(value.span)?;
        }
        // Publish only after every output is frozen successfully. Failed
        // invocation or materialization leaves the original environment intact.
        if result.is_err() {
            if let Some(checkpoint) = checkpoint {
                checkpoint.restore().map_err(|failure| {
                    error(
                        value.span,
                        format!("generator frame restoration failed: {failure:?}"),
                    )
                })?;
            }
        }
        if let Some((updated, output, ty, cells)) = result? {
            for (id, cell) in cells {
                let snapshot = updated
                    .get(&id)
                    .and_then(Option::as_ref)
                    .ok_or_else(|| error(value.span, "missing refreshed generator cell snapshot"))?
                    .clone();
                self.generator_cells.insert(id, (snapshot, cell));
            }
            self.generator_data.extend(updated);
            Ok(Some((output, ty)))
        } else {
            Ok(None)
        }
    }
}
