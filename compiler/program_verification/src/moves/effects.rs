//! Owned effect inputs and the suspended invocation's full-frame exit plan.
//! Direct handler arms have independent input and cleanup scopes. Lexical state
//! remains owned by the installer. Borrowed frames retain initialized storage,
//! pointer-free Copy field accesses, and stable pointer-field origins; transitions
//! of those origins still require request-time ownership/provenance evidence.
use super::*;

pub(super) struct CapturingArmCompletion {
    pub(super) origins: ValueOrigins,
    pub(super) value_variants: EnumDomains,
    pub(super) value_callable: Option<Callable>,
    pub(super) value_callables: BTreeMap<Vec<usize>, Callable>,
    pub(super) value_captured_envs: BTreeMap<Vec<usize>, Vec<CapturedEnv>>,
    pub(super) value_pointer_guards: ValuePointerGuards,
}

fn mutated_pointer_slot(node: &Expr, fuel: &mut usize) -> Result<Option<Place>, String> {
    Ok(match &node.kind {
        K::Assign { place, .. } | K::BitAssign { place, .. } | K::BitUpdate { place, .. } => {
            *fuel = fuel
                .checked_sub(place.fields.len() + 1)
                .ok_or("handler mutation path budget exhausted")?;
            Some(Place {
                root: root(place.root),
                fields: place.fields.iter().map(|(_, index)| *index).collect(),
            })
        }
        // Address exposure retains the existing whole-object restriction: an
        // escaping alias needs a separate shared-storage contract.
        K::AddressOf(value) => expression_place(value).map(|place| Place {
            root: place.root,
            fields: vec![],
        }),
        _ => None,
    })
}

fn check_capture_slot_mutation(
    mutation: &Place,
    captured: PlaceId,
    layout: &[super::super::memory::PointerInputLeaf],
    fuel: &mut usize,
) -> Result<(), String> {
    if mutation.root != captured {
        return Ok(());
    }
    for leaf in layout {
        *fuel = fuel
            .checked_sub(
                mutation
                    .fields
                    .len()
                    .saturating_add(leaf.storage_fields.len())
                    .saturating_add(1),
            )
            .ok_or("handler pointer overlap budget exhausted")?;
        if mutation.fields.starts_with(&leaf.storage_fields)
            || leaf.storage_fields.starts_with(&mutation.fields)
        {
            return Err(
                "handler pointer slot rebinding or address exposure requires a memory contract"
                    .into(),
            );
        }
    }
    Ok(())
}

impl<'a, F: FnMut(&Term) -> Result<Delivery, String>, G: FnMut(&Term) -> Result<Shape, String>>
    Analyzer<'a, F, G>
{
    fn require_capture_value_layout(
        &mut self,
        ty: &Term,
        source: SourceRange,
        depth: usize,
    ) -> Result<(), Error> {
        // A callable signature is not a data alias. Captured environments must
        // remain data-only here: code/pointer environment transitions require
        // a separate request-time writeback contract.
        if matches!(
            ty,
            Term::Function { .. } | Term::UnsafeFunction(_) | Term::PureFunction(_)
        ) {
            return Ok(());
        }
        if let Term::Closure { environment, .. } = ty {
            super::super::memory::bound_type(ty, &mut self.fuel)
                .map_err(|reason| error(source, reason))?;
            let mut data_only = true;
            for field in environment {
                // The environment is borrowed in place. Non-Copy data may be
                // observed or updated; every exit must preserve its ownership.
                data_only &= super::super::memory::effect_data_layout_for(
                    self.package,
                    field,
                    self.text_provenance,
                    &mut self.fuel,
                    depth + 1,
                )
                .map_err(|reason| error(source, reason))?;
            }
            if data_only {
                return Ok(());
            }
        }
        if !super::super::memory::effect_data_layout_for(
            self.package,
            ty,
            self.text_provenance,
            &mut self.fuel,
            depth,
        )
        .map_err(|reason| error(source, reason))?
        {
            return Err(error(
                source,
                "handler aggregate capture requires scalar data without pointer or callable fields",
            ));
        }
        Ok(())
    }

    // Generic borrowed fields share physical storage across enum alternatives.
    // Recover only correlations justified by an unchanged original parameter;
    // reconstructed/rebound values must retain their ordinary conservative set.
    pub(super) fn guarded_request_targets(
        &mut self,
        argument: &Expr,
        leaf: &super::super::memory::PointerInputLeaf,
        targets: &BTreeSet<Place>,
        flow: &Flow,
        evaluated: bool,
    ) -> Result<BTreeSet<Place>, Error> {
        self.pointer_work(targets, argument.source)?;
        if leaf.guards.is_empty() {
            return Ok(targets.clone());
        }
        let qualified = if evaluated {
            self.copy_value_pointer_guards(&flow.value_pointer_guards, argument.source)?
        } else {
            self.value_pointer_guards(argument, flow, argument.source)?
        };
        if let Some(entries) = qualified.get(&leaf.storage_fields) {
            let mut kept = BTreeSet::new();
            for target in targets {
                let mut excluded = false;
                if let Some(conditions) = entries.get(target) {
                    for (path, tag) in conditions {
                        for (requested, selected) in &leaf.guards {
                            self.fuel = self
                                .fuel
                                .checked_sub(path.len() + requested.len() + 1)
                                .ok_or_else(|| {
                                    error(
                                        argument.source,
                                        "guarded request candidate budget exhausted",
                                    )
                                })?;
                            if path == requested && tag != selected {
                                excluded = true;
                            }
                        }
                    }
                }
                if !excluded {
                    kept.insert(target.clone());
                }
            }
            if kept.is_empty() {
                return Err(error(
                    argument.source,
                    "effect variant payload has no compatible established origin",
                ));
            }
            return Ok(kept);
        }
        let Some(place) = expression_place(argument) else {
            return Ok(targets.clone());
        };
        let Some(function) = self.exit_contract else {
            return Ok(targets.clone());
        };
        let Term::Function { parameters, .. } = function.signature.callable_signature() else {
            return Ok(targets.clone());
        };
        let Some((parameter, source_ty)) = function
            .parameters
            .iter()
            .enumerate()
            .find_map(|(index, binding)| {
                (root(*binding) == place.root)
                    .then(|| parameters.get(index).map(|param| (index, &param.ty)))
                    .flatten()
            })
            .or_else(|| {
                function
                    .env_parameters
                    .iter()
                    .enumerate()
                    .find_map(|(offset, env)| {
                        (root(env.binding) == place.root)
                            .then_some((parameters.len() + offset, &env.ty))
                    })
            })
        else {
            return Ok(targets.clone());
        };
        let mut changed = false;
        nir::visit::expressions(function, &mut self.fuel, |node, fuel| {
            if mutated_pointer_slot(node, fuel)?.is_some_and(|mutation| mutation.root == place.root)
            {
                changed = true;
            }
            Ok(())
        })
        .map_err(|reason| error(argument.source, reason))?;
        if changed {
            return Ok(targets.clone());
        }
        let source_layout = self.pointer_input_layout(source_ty, argument.source)?;
        let mut kept = BTreeSet::new();
        for target in targets {
            let mut excluded = false;
            if target.fields.is_empty() {
                if let Some(BorrowedRoot::Parameter {
                    parameter: source_parameter,
                    input_fields,
                    ..
                }) = self.report.borrowed_roots.get(&target.root)
                {
                    if *source_parameter == parameter {
                        for source_leaf in &source_layout {
                            self.fuel = self
                                .fuel
                                .checked_sub(
                                    source_leaf.input_fields.len() + input_fields.len() + 1,
                                )
                                .ok_or_else(|| {
                                    error(
                                        argument.source,
                                        "handler guarded origin budget exhausted",
                                    )
                                })?;
                            if &source_leaf.input_fields != input_fields {
                                continue;
                            }
                            for (source_path, source_tag) in &source_leaf.guards {
                                for (requested_path, requested_tag) in &leaf.guards {
                                    self.fuel = self
                                        .fuel
                                        .checked_sub(
                                            source_path.len()
                                                + place.fields.len()
                                                + requested_path.len()
                                                + 1,
                                        )
                                        .ok_or_else(|| {
                                            error(
                                                argument.source,
                                                "handler variant correlation budget exhausted",
                                            )
                                        })?;
                                    if source_path.iter().copied().eq(place
                                        .fields
                                        .iter()
                                        .chain(requested_path)
                                        .copied())
                                        && source_tag != requested_tag
                                    {
                                        excluded = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !excluded {
                kept.insert(target.clone());
            }
        }
        if kept.is_empty() {
            return Err(error(
                argument.source,
                "effect variant payload has no compatible established origin",
            ));
        }
        Ok(kept)
    }

    pub(super) fn pointer_slot_exposures(
        &mut self,
        scope: &Expr,
    ) -> Result<std::sync::Arc<BTreeSet<Place>>, Error> {
        // A closure invocation owns its body's capture cells. Nested closure
        // bodies use different cells, but the invoked root body must be scanned.
        let scope = match &scope.kind {
            K::Closure { body, .. } => body.as_ref(),
            _ => scope,
        };
        let mut changed = BTreeSet::new();
        nir::visit::expression_in_closure_environment(scope, &mut self.fuel, |node, fuel| {
            if matches!(node.kind, K::AddressOf(_)) {
                if let Some(slot) = mutated_pointer_slot(node, fuel)? {
                    changed.insert(slot);
                }
            }
            Ok(())
        })
        .map_err(|reason| error(scope.source, reason))?;
        Ok(std::sync::Arc::new(changed))
    }

    pub(super) fn effect_escape_checkpoint(
        &mut self,
        flow: &Flow,
        source: SourceRange,
    ) -> Result<(), Error> {
        if !flow.live {
            return Ok(());
        }
        let mut escaped = flow.clone();
        let locals = escaped
            .order
            .iter()
            .filter(|id| !self.persistent_roots.contains(id))
            .copied()
            .collect();
        // This is a conditional full-frame unwind, not a normal function result
        // or a failed program predicate. In particular it must not participate
        // in joining the callable/tag evidence of successful closure returns.
        self.cleanup_exit(
            &mut escaped,
            locals,
            0,
            0,
            source,
            CleanupReason::EffectEscape,
        )?;
        self.incomplete_exit(source, 0);
        let capture_pointers = self.capture_pointer_snapshot(&escaped, source)?;
        let capture_guards =
            self.capture_pointer_guard_snapshot(&escaped, &capture_pointers, source)?;
        self.report
            .effect_capture_pointer_guard_exits
            .push(capture_guards);
        let capture_domains = self.capture_enum_snapshot(&escaped, source)?;
        self.report.effect_capture_enum_exits.push(capture_domains);
        self.report
            .effect_capture_pointer_exits
            .push(capture_pointers);
        self.report.effect_exits.push((source, escaped.state));
        self.effect_loop_checkpoints(flow, source)?;
        if self.effect_return_enabled && self.handler_result.is_none() {
            self.effect_return_checkpoint(flow, source, 1)?;
        }
        Ok(())
    }

    pub(super) fn effect_loop_checkpoints(
        &mut self,
        flow: &Flow,
        source: SourceRange,
    ) -> Result<(), Error> {
        self.fuel = self
            .fuel
            .checked_sub(self.effect_loop_targets.len())
            .ok_or_else(|| error(source, "effect loop checkpoint budget exhausted"))?;
        for (target, is_break) in self.effect_loop_targets.clone() {
            if !self.loops.iter().any(|frame| frame.identity == target) {
                if self.handler_result.is_some() {
                    continue;
                }
                return Err(error(
                    source,
                    "effect loop target is not active in its lexical installer",
                ));
            }
            let mut edge = flow.clone();
            let first = self.report.cleanup_sites.len();
            self.loop_edge(target, is_break, &mut edge, source)?;
            for site in &mut self.report.cleanup_sites[first..] {
                site.reason = if is_break {
                    CleanupReason::EffectBreak(target)
                } else {
                    CleanupReason::EffectContinue(target)
                };
            }
        }
        Ok(())
    }

    fn handler_completion_transfer(
        &mut self,
        handler: &nir::program::EffectHandler,
        source: SourceRange,
    ) -> Result<Option<BTreeSet<usize>>, Error> {
        self.fuel = self
            .fuel
            .checked_sub(self.effect_result_inputs.len())
            .ok_or_else(|| error(source, "handler fallback lookup budget exhausted"))?;
        let outer = handler
            .fallback
            .and_then(|slot| {
                self.effect_result_inputs.iter().find(|input| {
                    input.slot == slot
                        && input.operation == handler.operation
                        && input.abi == handler.abi
                        && input.signature == handler.signature
                })
            })
            .and_then(|input| input.forwarded_parameters.as_ref());
        super::super::effect_transfer::with_handler_fallback_in(
            handler,
            outer,
            &self.effect_memory_inputs,
            &mut self.fuel,
        )
        .map_err(|reason| error(source, reason))
    }

    pub(super) fn check_handler_return_layout(
        &mut self,
        ty: &Term,
        flow: &Flow,
        origins: &ValueOrigins,
        source: SourceRange,
    ) -> Result<(), Error> {
        let leaves = self.pointer_input_layout(ty, source)?;
        for leaf in leaves {
            let mut absent = false;
            for (path, tag) in &leaf.guards {
                self.fuel = self
                    .fuel
                    .checked_sub(path.len().saturating_add(1))
                    .ok_or_else(|| error(source, "handler return layout budget exhausted"))?;
                absent |= flow
                    .value_variants
                    .get(path)
                    .is_some_and(|tags| !tags.contains(tag));
            }
            if !absent
                && origins
                    .get(&leaf.storage_fields)
                    .is_none_or(BTreeSet::is_empty)
            {
                return Err(error(
                    source,
                    "handler pointer return lacks request-side provenance evidence",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn check_handler_return_origins(
        &mut self,
        flow: &Flow,
        origins: &ValueOrigins,
        source: SourceRange,
    ) -> Result<(), Error> {
        for (path, targets) in origins {
            self.fuel = self
                .fuel
                .checked_sub(path.len() + 1)
                .ok_or_else(|| error(source, "handler return origin budget exhausted"))?;
            self.pointer_work(targets, source)?;
            for target in targets {
                // Captures retain installer targets. Operation parameters use
                // a private borrowed-root namespace and still need request-side
                // substitution before crossing this installation boundary.
                if (!flow.effect_borrows.contains(&target.root)
                    && !crate::is_const_global_place(target.root)
                    && !crate::is_static_global_place(target.root)
                    && !crate::is_external_raw_place(target.root))
                    || !flow.types.contains_key(&target.root)
                    || self.report.borrowed_roots.contains_key(&target.root)
                {
                    return Err(error(
                        source,
                        "handler lexical return requires cross-scope pointer result evidence",
                    ));
                }
                flow.state
                    .require_present(target)
                    .map_err(|_| error(source, "handler return pointer target is unavailable"))?;
            }
        }
        Ok(())
    }

    pub(super) fn effect_return_checkpoint(
        &mut self,
        flow: &Flow,
        source: SourceRange,
        depth: usize,
    ) -> Result<(), Error> {
        if !flow.live {
            return Ok(());
        }
        let mut returned = flow.clone();
        // Restore each handler result independently, then join candidates and
        // guarded aggregate leaves just as for ordinary function return paths.
        let mut first = true;
        let mut origins = ValueOrigins::new();
        // Suspended-expression guards describe its pending value, not a
        // handler's returned value. Keep the target union conservative.
        returned.value_pointer_guards.clear();
        returned.value_callable = None;
        returned.value_callables.clear();
        returned.value_variants.clear();
        self.fuel = self
            .fuel
            .checked_sub(self.effect_return_values.len())
            .ok_or_else(|| error(source, "handler return checkpoint budget exhausted"))?;
        let result_type = self.exit_contract.and_then(|function| {
            let Term::Function { result, .. } = function.signature.callable_signature() else {
                return None;
            };
            Some(match result.as_ref() {
                Term::Computation { result, .. } => result.as_ref(),
                result => result,
            })
        });
        let values = self.effect_return_values.clone();
        for value in &values {
            let domains = result_type.map(|ty| (ty, &returned.value_variants, &value.variants));
            let pointer_guards = if first {
                self.copy_value_pointer_guards(&value.pointer_guards, source)?
            } else {
                self.join_result_pointer_guards(
                    &returned.value_pointer_guards,
                    &origins,
                    &value.pointer_guards,
                    &value.origins,
                    source,
                    domains,
                )?
            };
            if !first && let Some(ty) = result_type {
                self.join_value_origins(
                    ty,
                    &mut origins,
                    &returned.value_variants,
                    &value.origins,
                    &value.variants,
                    source,
                )?;
            } else {
                // Missing branch evidence must not become a known origin merely
                // because another handler return supplies that physical slot.
                self.fuel = self
                    .fuel
                    .checked_sub(origins.len() + value.origins.len())
                    .ok_or_else(|| error(source, "handler return origins budget exhausted"))?;
                for (path, targets) in &mut origins {
                    if !value.origins.contains_key(path) {
                        targets.insert(unknown_pointer_target());
                    }
                }
                for (path, targets) in &value.origins {
                    self.fuel = self
                        .fuel
                        .checked_sub(path.len() + 1)
                        .ok_or_else(|| error(source, "handler return path budget exhausted"))?;
                    self.pointer_work(targets, source)?;
                    let known = origins.contains_key(path);
                    let joined = origins.entry(path.clone()).or_default();
                    if !first && !known {
                        joined.insert(unknown_pointer_target());
                    }
                    joined.extend(targets.iter().cloned());
                }
            }
            returned.value_pointer_guards = pointer_guards;
            let callable = value
                .callable
                .as_ref()
                .map(|evidence| restore_callable_evidence(evidence, &mut self.fuel, 0))
                .transpose()?;
            let mut fields = BTreeMap::new();
            for (path, evidence) in &value.fields {
                self.fuel = self
                    .fuel
                    .checked_sub(path.len().saturating_add(1))
                    .ok_or_else(|| error(source, "handler return field budget exhausted"))?;
                fields.insert(
                    path.clone(),
                    restore_callable_evidence(evidence, &mut self.fuel, 0)?,
                );
            }
            if first {
                returned.value_callable = callable;
                returned.value_callables = fields;
                returned.value_variants =
                    copy_enum_domains(&value.variants, &mut self.fuel, source)?;
                first = false;
            } else {
                returned.value_callable = match (&returned.value_callable, callable) {
                    (Some(previous), Some(next)) => {
                        merge_callable_provenance(previous, &next, &mut self.fuel, source, 0)?
                    }
                    _ => None,
                };
                returned.value_callables = join_guarded_callables(
                    &returned.value_callables,
                    &fields,
                    &returned.value_variants,
                    &value.variants,
                    &mut self.fuel,
                    source,
                )?;
                returned.value_variants = join_enum_domains(
                    &returned.value_variants,
                    &value.variants,
                    &mut self.fuel,
                    source,
                )?;
            }
        }
        let callable = returned.value_callable.clone();
        let fields = returned.value_callables.clone();
        let variants = returned.value_variants.clone();
        self.check_return_origins(&returned, &origins, source)?;
        self.check_function_result(&mut returned, origins, source, depth + 1)?;
        returned.value_callable = callable;
        returned.value_callables = fields;
        returned.value_variants = variants;
        if returned.live {
            self.exit(&mut returned, source, CleanupReason::EffectReturn)?;
        }
        Ok(())
    }

    pub(super) fn effect_request_resources(
        &mut self,
        expr: &Expr,
        abi: nir::effects::Abi,
        signature: &Term,
        arguments: &[Expr],
        flow: &mut Flow,
        depth: usize,
    ) -> Result<ValueOrigins, Error> {
        if !matches!(
            abi,
            nir::effects::Abi::Direct
                | nir::effects::Abi::DirectPassing
                | nir::effects::Abi::Capturing
                | nir::effects::Abi::Async
        ) {
            return Err(error(
                expr.source,
                "effect continuation resources require a capture protocol",
            ));
        }
        let Term::Function { parameters, result } = signature else {
            return Err(error(
                expr.source,
                "effect request requires an operation signature",
            ));
        };
        let async_wrapped_result = abi == nir::effects::Abi::Async
            && matches!(
                &expr.ty,
                Term::Nominal { declaration, .. }
                    if self
                        .package
                        .and_then(|pkg| pkg.structs.iter().find(|s| s.declaration == *declaration))
                        .is_some_and(|s| s.fields.len() == 1)
            )
            && owned_field_type(
                self.package,
                &expr.ty,
                &[0],
                &mut self.fuel,
                expr.source,
            )
            .ok()
            .as_ref()
                == Some(result.as_ref());
        if arguments.len() != parameters.len()
            || !(expr.ty == **result
                || async_wrapped_result
                || expr.ty == Term::Primitive(nir::Primitive::Never)
                    && arguments
                        .iter()
                        .any(|argument| argument.ty == Term::Primitive(nir::Primitive::Never)))
            || arguments
                .iter()
                .zip(parameters)
                .any(|(argument, parameter)| {
                    argument.ty != parameter.ty
                        && argument.ty != Term::Primitive(nir::Primitive::Never)
                })
        {
            return Err(error(
                expr.source,
                "effect request input/result signature mismatch",
            ));
        }
        if abi == nir::effects::Abi::DirectPassing && !arguments.is_empty() {
            return Err(error(
                expr.source,
                "direct-passing request cannot have runtime arguments",
            ));
        }
        let K::EffectRequest {
            operation,
            allowed_index,
            ..
        } = &expr.kind
        else {
            unreachable!()
        };
        let mut established_input = false;
        let mut admitted_owned_input = false;
        let mut forwarded = None;
        let mut copy_parameters = BTreeSet::new();
        let mut parameter_accesses = BTreeSet::new();
        for input in &self.effect_result_inputs {
            input.charge(&mut self.fuel, expr.source)?;
            if input.slot == *allowed_index
                && &input.operation == operation
                && input.abi == abi
                && &input.signature == signature
            {
                established_input = true;
                admitted_owned_input = input.owned_inputs;
                forwarded = input.forwarded_parameters.clone();
                copy_parameters = input.copy_parameters.clone();
                parameter_accesses = input.parameter_accesses.clone();
                break;
            }
        }
        let mut returned_origins = BTreeMap::new();
        // An admitted direct handler owns its request inputs. A data-only
        // completion cannot return their pointer dependencies; the installed
        // access summary and handler cleanup still check every actual access.
        let consumes_owned_input = admitted_owned_input
            && matches!(abi, nir::effects::Abi::Direct | nir::effects::Abi::Async)
            && super::super::memory::effect_data_layout(self.package, result, &mut self.fuel, 0)
                .map_err(|reason| error(expr.source, reason))?;
        let mut returned_guards: Option<ValuePointerGuards> = None;
        let mut returned_domains: Option<EnumDomains> = None;
        // Input preparation retains already evaluated inputs until the request
        // takes ownership. An exit in a later input still cleans earlier ones.
        let mut input_values = Vec::new();
        let mut accessed_targets = Vec::new();
        self.pending_frame(expr.source, |this| {
            for (slot, argument) in arguments.iter().enumerate() {
                let origins = this.evaluate_value_origins(argument, flow, depth + 1)?;
                if !flow.live {
                    return Ok(());
                }
                let discarded_copy = !forwarded
                    .as_ref()
                    .is_some_and(|indices| indices.contains(&slot))
                    && copy_parameters.contains(&slot)
                    && super::super::memory::effect_transfer_layout(
                        this.package,
                        &argument.ty,
                        &mut this.fuel,
                    )
                    .map_err(|reason| error(expr.source, reason))?;
                // Construction checks a hypothetical closure invocation before
                // an installer exists. Retain the missing effect premise as a
                // deferred obligation, without inventing result provenance.
                // Actual invocation and known installed inputs must prove the
                // transfer normally, even inside a hypothetical outer body.
                if !origins.is_empty()
                    && !(this.defer_unknown_calls && !established_input)
                    && !discarded_copy
                    && !consumes_owned_input
                    && (!forwarded
                        .as_ref()
                        .is_some_and(|indices| indices.contains(&slot))
                        || !super::super::memory::effect_transfer_layout(
                            this.package,
                            result,
                            &mut this.fuel,
                        )
                        .map_err(|reason| error(expr.source, reason))?
                        || argument.ty != **result)
                {
                    return Err(error(
                        expr.source,
                        "effect request with pointer dependencies requires a memory contract",
                    ));
                }
                let symbolic_origins = if parameter_accesses
                    .iter()
                    .any(|access| access.parameter == slot)
                {
                    this.memory_input_targets(
                        &argument.ty,
                        &origins,
                        &flow.value_variants,
                        expr.source,
                    )?
                } else {
                    BTreeMap::new()
                };
                for access in &parameter_accesses {
                    this.fuel = this
                        .fuel
                        .checked_sub(access.input_fields.len() + 1)
                        .ok_or_else(|| {
                            error(expr.source, "effect parameter target budget exhausted")
                        })?;
                    if access.parameter != slot {
                        continue;
                    }
                    let leaf = this
                        .pointer_input_layout(&argument.ty, expr.source)?
                        .into_iter()
                        .find(|leaf| leaf.input_fields == access.input_fields)
                        .ok_or_else(|| {
                            error(expr.source, "effect parameter access path is not a pointer")
                        })?;
                    let targets = symbolic_origins.get(&access.input_fields).ok_or_else(|| {
                        error(
                            expr.source,
                            "effect parameter access needs actual pointer origins",
                        )
                    })?;
                    // Empty symbolic origins are produced only for a field
                    // excluded by the prepared argument's tag evidence.
                    if targets.is_empty() {
                        continue;
                    }
                    let targets =
                        this.guarded_request_targets(argument, &leaf, targets, flow, true)?;
                    accessed_targets.push((targets, leaf.pointee));
                }
                this.check_effect_memory_context(expr, flow)?;
                if forwarded
                    .as_ref()
                    .is_some_and(|indices| indices.contains(&slot))
                {
                    returned_guards = Some(if let Some(previous) = &returned_guards {
                        let previous_domains = returned_domains.as_ref().ok_or_else(|| {
                            error(expr.source, "missing forwarded handler result domains")
                        })?;
                        this.join_result_pointer_guards(
                            previous,
                            &returned_origins,
                            &flow.value_pointer_guards,
                            &origins,
                            expr.source,
                            Some((
                                completion_type(&expr.ty),
                                previous_domains,
                                &flow.value_variants,
                            )),
                        )?
                    } else {
                        this.copy_value_pointer_guards(&flow.value_pointer_guards, expr.source)?
                    });
                    returned_domains = Some(if let Some(previous) = &returned_domains {
                        this.join_value_origins(
                            completion_type(&expr.ty),
                            &mut returned_origins,
                            previous,
                            &origins,
                            &flow.value_variants,
                            expr.source,
                        )?;
                        join_enum_domains(
                            previous,
                            &flow.value_variants,
                            &mut this.fuel,
                            expr.source,
                        )?
                    } else {
                        for (path, targets) in &origins {
                            this.fuel = this.fuel.checked_sub(path.len() + 1).ok_or_else(|| {
                                error(expr.source, "effect origin snapshot budget exhausted")
                            })?;
                            this.pointer_work(targets, expr.source)?;
                        }
                        returned_origins = origins.clone();
                        copy_enum_domains(&flow.value_variants, &mut this.fuel, expr.source)?
                    });
                }
                input_values.push(this.handler_value_evidence(flow, argument.source)?);
                this.remember_pending_origins(argument, slot, flow, origins)?;
            }
            Ok(())
        })?;
        if !flow.live {
            return Ok(BTreeMap::new());
        }
        for (targets, pointee) in accessed_targets {
            self.stable_handler_pointees(flow, &targets, expr.source)?;
            for target in &targets {
                let ty = flow
                    .types
                    .get(&target.root)
                    .ok_or_else(|| error(expr.source, "effect parameter target type missing"))?;
                if owned_field_type(
                    self.package,
                    ty,
                    &target.fields,
                    &mut self.fuel,
                    expr.source,
                )? != pointee
                {
                    return Err(error(
                        expr.source,
                        "effect parameter target pointee mismatch",
                    ));
                }
            }
        }
        self.check_effect_memory_context(expr, flow)?;
        if abi != nir::effects::Abi::DirectPassing
            || !super::super::memory::data_passing_signature(
                self.package,
                signature,
                &mut self.fuel,
            )
            .map_err(|reason| error(expr.source, reason))?
        {
            self.fuel = self
                .fuel
                .checked_sub(flow.enum_domains.len())
                .ok_or_else(|| {
                    error(
                        expr.source,
                        "effect borrow tag invalidation budget exhausted",
                    )
                })?;
            flow.enum_domains.retain(|root, _| {
                !(flow.effect_borrows.contains(root)
                    && self.report.borrowed_roots.contains_key(root))
            });
        }
        flow.value_callable = None;
        flow.value_callables.clear();
        flow.value_variants.clear();
        let may_resume = self.restore_effect_result(expr, flow, &input_values)?;
        if matches!(
            abi,
            nir::effects::Abi::Direct | nir::effects::Abi::Capturing | nir::effects::Abi::Async
        ) {
            // Input ownership has crossed to the handler. Only surviving
            // caller positions and enclosing incomplete constructions unwind.
            self.effect_escape_checkpoint(flow, expr.source)?;
            let mut rejected = flow.clone();
            self.exit(&mut rejected, expr.source, CleanupReason::PredicateFailure)?;
        }
        if !may_resume {
            flow.live = false;
        }
        flow.value_pointer_guards = if flow.live {
            returned_guards.unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        Ok(if flow.live {
            returned_origins
        } else {
            BTreeMap::new()
        })
    }
}

impl<'a, F: FnMut(&Term) -> Result<Delivery, String>, G: FnMut(&Term) -> Result<Shape, String>>
    Analyzer<'a, F, G>
{
    fn stable_handler_pointees(
        &mut self,
        outer: &Flow,
        targets: &BTreeSet<Place>,
        source: SourceRange,
    ) -> Result<(), Error> {
        self.pointer_work(targets, source)?;
        if targets.is_empty() {
            return Err(error(source, "handler pointer has no established target"));
        }
        for target in targets {
            let ty = outer
                .types
                .get(&target.root)
                .ok_or_else(|| error(source, "handler pointer target is not a known local"))?;
            if (!outer.roots.contains(&target.root)
                && !outer.effect_borrows.contains(&target.root)
                && !crate::is_const_global_place(target.root)
                && !crate::is_static_global_place(target.root)
                && !crate::is_external_raw_place(target.root))
                || target.fields.contains(&VARIANT_PATH)
            {
                return Err(error(
                    source,
                    "handler pointer requires live local storage with a stable field path",
                ));
            }
            // Import initialized borrowed storage, not ownership or Copy evidence.
            // Field operations still check their own delivery and provenance;
            // pointer-bearing fields are unavailable until separately tracked.
            outer
                .state
                .require_present(&Place {
                    root: target.root,
                    fields: vec![],
                })
                .map_err(|_| error(source, "handler pointer owner is not fully initialized"))?;
            super::super::memory::bound_type(ty, &mut self.fuel)
                .map_err(|reason| error(source, reason))?;
            owned_field_type(self.package, ty, &target.fields, &mut self.fuel, source)?;
            outer
                .state
                .require_present(target)
                .map_err(|_| error(source, "handler pointer target is unavailable"))?;
        }
        Ok(())
    }

    pub(super) fn handler_resources(
        &mut self,
        expression: &Expr,
        handlers: &[nir::program::EffectHandler],
        outer: &Flow,
        depth: usize,
    ) -> Result<
        (
            bool,
            Vec<std::sync::Arc<HandlerReturnValue>>,
            BTreeSet<(LocalId, bool)>,
            Vec<EffectResultInput>,
            Vec<CapturingArmCompletion>,
        ),
        Error,
    > {
        let mut result_inputs = vec![];
        let mut capturing_completions = vec![];
        let mut installation_may_reject = false;
        let mut installation_returns = Vec::new();
        let mut installation_loop_targets = BTreeSet::new();
        let installation = expression.source;
        let K::EffectHandle {
            outer: effect_row, ..
        } = &expression.kind
        else {
            return Err(error(
                installation,
                "handler resource analysis requires an installation",
            ));
        };
        let mut addressed_roots = None;
        let mut pointer_slot_checks = Vec::new();
        let mut installation_stable_writes = BTreeSet::new();
        for (handler_index, handler) in handlers.iter().enumerate() {
            let mut completions = vec![];
            if !matches!(
                handler.abi,
                nir::effects::Abi::Direct
                    | nir::effects::Abi::Capturing
                    | nir::effects::Abi::Async
            ) && !(handler.abi == nir::effects::Abi::DirectPassing
                && super::super::memory::data_passing_signature(
                    self.package,
                    &handler.signature,
                    &mut self.fuel,
                )
                .map_err(|reason| error(installation, reason))?)
            {
                return Err(error(
                    installation,
                    "handler slot ownership requires an installation resource protocol",
                ));
            }
            let Term::Function { parameters, result } = &handler.signature else {
                return Err(error(installation, "handler lacks an operation signature"));
            };
            // Void carries no owned slot payload; all represented pointer-free
            // results need an actual Copy proof before repeated delivery.
            if handler.abi == nir::effects::Abi::DirectPassing
                && **result != Term::Primitive(nir::Primitive::Void)
                && (self.delivery)(result).map_err(|reason| error(installation, reason))?
                    != Delivery::Copy
            {
                return Err(error(
                    installation,
                    "effect slot requires checked Copy permission",
                ));
            }
            // This tuple is the internal operation argument vector, not a
            // replacement for the language's normal-form Tuple constructor.
            for parameter in parameters {
                crate::associated::charge_projection_copy(&parameter.ty, &mut self.fuel)
                    .map_err(|reason| error(installation, reason))?;
            }
            crate::associated::charge_projection_copy(result, &mut self.fuel)
                .map_err(|reason| error(installation, reason))?;
            let mut input_fields: Vec<Term> = parameters.iter().map(|p| p.ty.clone()).collect();
            if handler.abi == nir::effects::Abi::Capturing {
                input_fields.push(Term::Primitive(nir::Primitive::Continuation));
            }
            let input = Term::Tuple(input_fields);
            let mut local_accesses = BTreeSet::new();
            let mut borrowed_result_delivery = None;
            for (arm_index, arm) in handler.arms.iter().enumerate() {
                if self.fuel == 0 || depth > 128 {
                    return Err(error(installation, "handler resource budget exhausted"));
                }
                self.fuel -= 1;
                // Traverse the complete arm before retaining a cloned report,
                // including unreachable branches and nested closure bodies.
                let free = nir::free_bindings::collect_arm(arm, &mut self.fuel)
                    .map_err(|reason| error(installation, reason))?;
                let mut captures = Vec::new();
                let mut pointer_captures = BTreeMap::new();
                let mut capture_domains = BTreeMap::new();
                let mut capture_callables = BTreeMap::new();
                let mut borrowed_code_roots = BTreeSet::new();
                let mut borrowed_owner_roots = BTreeSet::new();
                let mut capture_memory_code = BTreeMap::new();
                let mut capture_memory_named = BTreeMap::new();
                for binding in &free {
                    let place = Place {
                        root: root(*binding),
                        fields: vec![],
                    };
                    outer.state.require_present(&place).map_err(|_| {
                        error(
                            installation,
                            "handler lexical capture is unavailable at installation",
                        )
                    })?;
                    let ty = outer.types.get(&place.root).ok_or_else(|| {
                        error(
                            installation,
                            "handler lexical capture has no checked storage type",
                        )
                    })?;
                    let code_paths = self.callable_value_paths(ty, installation)?;
                    let layout = self.pointer_input_layout(ty, installation)?;
                    if !layout.is_empty() {
                        let allowed = if let Some(allowed) = borrowed_result_delivery {
                            allowed
                        } else {
                            let allowed = super::super::memory::effect_data_layout(
                                self.package,
                                result,
                                &mut self.fuel,
                                0,
                            )
                            .map_err(|reason| error(installation, reason))?
                                || (super::super::memory::effect_transfer_layout(
                                    self.package,
                                    result,
                                    &mut self.fuel,
                                )
                                .map_err(|reason| error(installation, reason))?
                                    && self
                                        .handler_completion_transfer(handler, installation)?
                                        .is_some());
                            borrowed_result_delivery = Some(allowed);
                            allowed
                        };
                        if !allowed {
                            return Err(error(
                                installation,
                                "handler borrowed capture result requires data-only delivery or a proven operand transfer",
                            ));
                        }
                        // Code-bearing environments are borrowed below and must
                        // remain complete on every exit. Their pointer leaves
                        // still need stable provenance, but borrowing the whole
                        // environment does not require copying it.
                        if code_paths.is_empty()
                            && (self.delivery)(ty).map_err(|reason| error(installation, reason))?
                                != Delivery::Copy
                        {
                            // Borrow installer-owned data without duplicating its
                            // cleanup responsibility. Stable pointer slots below
                            // constrain provenance; every exit must independently
                            // preserve the complete affine owner.
                            borrowed_owner_roots.insert(*binding);
                        }
                        let domains = if let Some(domains) = outer.enum_domains.get(&place.root) {
                            copy_enum_domains(domains, &mut self.fuel, installation)?
                        } else {
                            EnumDomains::new()
                        };
                        super::super::memory::bound_type(ty, &mut self.fuel)
                            .map_err(|reason| error(installation, reason))?;
                        let capture = Expr {
                            ty: ty.clone(),
                            source: installation,
                            kind: K::Local(*binding),
                        };
                        let mut stable_domains = EnumDomains::new();
                        for leaf in &layout {
                            let mut position = 0;
                            while position + 1 < leaf.input_fields.len() {
                                self.fuel = self.fuel.checked_sub(1).ok_or_else(|| {
                                    error(installation, "handler capture tag budget exhausted")
                                })?;
                                if leaf.input_fields[position] == VARIANT_PATH {
                                    let path = &leaf.input_fields[..position];
                                    if let Some(tags) = domains.get(path) {
                                        self.fuel = self
                                            .fuel
                                            .checked_sub(path.len() + tags.len() + 1)
                                            .ok_or_else(|| {
                                                error(
                                                    installation,
                                                    "handler capture tag copy budget exhausted",
                                                )
                                            })?;
                                        stable_domains.insert(path.to_vec(), tags.clone());
                                    }
                                    position += 2;
                                } else {
                                    position += 1;
                                }
                            }
                            if enum_path_excluded(&leaf.input_fields, &domains) {
                                continue;
                            }
                            let field_place = Place {
                                root: place.root,
                                fields: leaf.storage_fields.clone(),
                            };
                            let targets = outer.pointers.get(&field_place).ok_or_else(|| {
                                error(
                                    installation,
                                    "handler pointer capture requires known provenance",
                                )
                            })?;
                            let targets = self
                                .guarded_request_targets(&capture, leaf, targets, outer, false)?;
                            self.stable_handler_pointees(outer, &targets, installation)?;
                            for target in &targets {
                                let ty = &outer.types[&target.root];
                                super::super::memory::bound_type(ty, &mut self.fuel)
                                    .map_err(|reason| error(installation, reason))?;
                                if owned_field_type(
                                    self.package,
                                    ty,
                                    &target.fields,
                                    &mut self.fuel,
                                    installation,
                                )? != leaf.pointee
                                {
                                    return Err(error(
                                        installation,
                                        "handler pointer target type mismatch",
                                    ));
                                }
                            }
                            pointer_captures
                                .entry(field_place)
                                .or_insert_with(BTreeSet::new)
                                .extend(targets);
                        }
                        capture_domains.insert(*binding, stable_domains);
                        if !outer.stable_handler_slots.contains(&place.root) {
                            if let Some(changed) = &outer.pointer_slot_exposures {
                                for mutation in changed
                                    .range(place.clone()..)
                                    .take_while(|mutation| mutation.root == place.root)
                                {
                                    check_capture_slot_mutation(
                                        mutation,
                                        place.root,
                                        &layout,
                                        &mut self.fuel,
                                    )
                                    .map_err(|reason| error(installation, reason))?;
                                }
                            } else {
                                let function = self.exit_contract.ok_or_else(|| {
                                    error(
                                        installation,
                                        "handler pointer slot lacks its complete lexical scope",
                                    )
                                })?;
                                // An alias created outside installation can survive
                                // into it; retain whole-function exposure checks.
                                nir::visit::expressions(function, &mut self.fuel, |node, fuel| {
                                    if matches!(node.kind, K::AddressOf(_)) {
                                        if let Some(mutation) = mutated_pointer_slot(node, fuel)? {
                                            check_capture_slot_mutation(
                                                &mutation, place.root, &layout, fuel,
                                            )?;
                                        }
                                    }
                                    Ok(())
                                })
                                .map_err(|reason| error(installation, reason))?;
                            }
                            // Defer writes until the arm's complete capture and
                            // callback evidence can prove its exit invariant.
                            for leaf in &layout {
                                super::super::memory::bound_type(&leaf.pointee, &mut self.fuel)
                                    .map_err(|reason| error(installation, reason))?;
                                let work = leaf.guards.iter().fold(
                                    leaf.input_fields
                                        .len()
                                        .saturating_add(leaf.storage_fields.len())
                                        .saturating_add(1),
                                    |work, (path, _)| {
                                        work.saturating_add(path.len()).saturating_add(1)
                                    },
                                );
                                self.fuel = self.fuel.checked_sub(work).ok_or_else(|| {
                                    error(installation, "handler deferred layout budget exhausted")
                                })?;
                            }
                            pointer_slot_checks.push((place.root, layout.clone()));
                        }
                    } else {
                        if code_paths.is_empty()
                            && (self.delivery)(ty).map_err(|reason| error(installation, reason))?
                                != Delivery::Copy
                        {
                            // Pointer-free owned data is borrowed from the installer.
                            // Preserve the complete responsibility on every exit,
                            // just as for a code-bearing environment.
                            borrowed_owner_roots.insert(*binding);
                        }
                        // Owned captures are borrowed, not delivered. Their
                        // complete environment must survive every handler exit;
                        // the post-analysis check below includes failed and
                        // suspended exits as well as ordinary completion.
                        if code_paths.is_empty() {
                            self.require_capture_value_layout(ty, installation, 0)?;
                        } else if !super::super::memory::effect_borrowed_code_layout_for(
                            self.package,
                            ty,
                            self.text_provenance,
                            &mut self.fuel,
                        )
                        .map_err(|reason| error(installation, reason))?
                        {
                            return Err(error(
                                installation,
                                "handler code aggregate requires a pointer-free capture layout",
                            ));
                        }
                    }
                    if !code_paths.is_empty() {
                        borrowed_code_roots.insert(*binding);
                        borrowed_owner_roots.insert(*binding);
                        let domains = self.stored_enum_domains(outer, &place, installation)?;
                        let stable_domains = capture_domains
                            .entry(*binding)
                            .or_insert_with(EnumDomains::new);
                        for fields in &code_paths {
                            // Retain only tags guarding code leaves. Data siblings
                            // may change across requests and supply no stable facts.
                            let mut position = 0;
                            while position + 1 < fields.len() {
                                self.fuel = self.fuel.checked_sub(1).ok_or_else(|| {
                                    error(installation, "handler code tag budget exhausted")
                                })?;
                                if fields[position] == VARIANT_PATH {
                                    let prefix = &fields[..position];
                                    if let Some(tags) = domains.get(prefix) {
                                        self.fuel = self
                                            .fuel
                                            .checked_sub(
                                                prefix
                                                    .len()
                                                    .saturating_add(tags.len())
                                                    .saturating_add(1),
                                            )
                                            .ok_or_else(|| {
                                                error(
                                                    installation,
                                                    "handler code tag copy budget exhausted",
                                                )
                                            })?;
                                        stable_domains.insert(prefix.to_vec(), tags.clone());
                                    }
                                    position += 2;
                                } else {
                                    position += 1;
                                }
                            }
                            if enum_path_excluded(fields, &domains) {
                                // Empty is an absence certificate, never unknown
                                // code. The stable ancestor tag above proves it.
                                capture_memory_code.insert(
                                    super::super::memory::CallablePlace {
                                        binding: *binding,
                                        fields: fields.clone(),
                                    },
                                    vec![],
                                );
                                continue;
                            }
                            let code_ty = self.field_type(ty, fields, installation)?;
                            if layout.is_empty() {
                                self.require_capture_value_layout(&code_ty, installation, 0)?;
                            }
                            let code_place = Place {
                                root: place.root,
                                fields: fields.clone(),
                            };
                            let callable = outer.callable_at(&code_place).ok_or_else(|| {
                                error(
                                    installation,
                                    "handler callable capture requires complete candidate evidence",
                                )
                            })?;
                            bound_callable_copy(callable, &mut self.fuel, installation, 0)?;
                            if let Some(named) =
                                named_memory_callees(callable, &mut self.fuel, installation)?
                            {
                                capture_memory_named.insert(
                                    super::super::memory::CallablePlace {
                                        binding: *binding,
                                        fields: fields.clone(),
                                    },
                                    named,
                                );
                            } else {
                                let definitions = memory_code_definitions(
                                    self.package,
                                    callable,
                                    &mut self.fuel,
                                    installation,
                                )?
                                .ok_or_else(|| {
                                    error(
                                        installation,
                                        "handler callable capture lacks memory evidence",
                                    )
                                })?;
                                let input = super::super::memory::CallableInput {
                                    parameter: 0,
                                    fields: vec![],
                                };
                                let mut owned = super::super::memory::own_code_inputs(
                                    &BTreeMap::from([(input.clone(), definitions)]),
                                    &[],
                                    &[],
                                    &mut self.fuel,
                                )
                                .map_err(|reason| error(installation, reason))?;
                                let owned_callable = owned.remove(&input).ok_or_else(|| {
                                    error(installation, "missing handler callable input")
                                })?;
                                capture_memory_code.insert(
                                    super::super::memory::CallablePlace {
                                        binding: *binding,
                                        fields: fields.clone(),
                                    },
                                    owned_callable,
                                );
                            }
                            capture_callables.insert(code_place, callable.clone());
                        }
                        if !outer.stable_handler_slots.contains(&place.root) {
                            let function = self.exit_contract.ok_or_else(|| {
                                error(
                                    installation,
                                    "handler callable capture lacks its complete lexical scope",
                                )
                            })?;
                            // Aliases may survive from outside this installation. Writes,
                            // however, only invalidate this snapshot while it is active.
                            nir::visit::expression_in_closure_environment(&function.body, &mut self.fuel, |node, fuel| {
                                if matches!(node.kind, K::AddressOf(_)) {
                                    if let Some(exposed) = mutated_pointer_slot(node, fuel)? {
                                        if exposed.root == place.root {
                                            return Err("handler callable capture rebinding or address exposure requires a writeback contract".into());
                                        }
                                    }
                                }
                                Ok(())
                            }).map_err(|reason| error(installation, reason))?;
                            nir::visit::expression_in_closure_environment(expression, &mut self.fuel, |node, fuel| {
                                if let Some(mutation) = mutated_pointer_slot(node, fuel)? {
                                    if mutation.root == place.root {
                                        // Data siblings may change without replacing code.
                                        // Address exposure is normalized to the whole root
                                        // above, so it still overlaps every code field.
                                        for fields in &code_paths {
                                            *fuel = fuel.checked_sub(mutation.fields.len().saturating_add(fields.len()).saturating_add(1))
                                                .ok_or("handler code overlap budget exhausted")?;
                                            if mutation.fields.starts_with(fields) || fields.starts_with(&mutation.fields) {
                                                return Err("handler callable capture rebinding or address exposure requires a writeback contract".into());
                                            }
                                        }
                                    }
                                }
                                Ok(())
                            }).map_err(|reason| error(installation, reason))?;
                        }
                    }
                    captures.push((*binding, ty.clone()));
                }
                if outer.memory_exposed && !free.is_empty() {
                    // Scalar Copy captures preserve ownership whether or not
                    // this arm also captures a pointer. All exposed targets
                    // still have to satisfy the same stable-storage contract.
                    self.fuel = self
                        .fuel
                        .checked_sub(pointer_captures.len().saturating_add(captures.len()))
                        .ok_or_else(|| {
                            error(installation, "handler capture root budget exhausted")
                        })?;
                    let pointer_roots: BTreeSet<_> =
                        pointer_captures.keys().map(|place| place.root).collect();
                    let scalar_roots: BTreeSet<_> = captures
                        .iter()
                        .filter(|(binding, _)| !pointer_roots.contains(&root(*binding)))
                        .map(|(binding, _)| root(*binding))
                        .collect();
                    for targets in outer.pointers.values() {
                        self.stable_handler_pointees(outer, targets, installation)?;
                        // A lexical scalar capture uses the unaliased capture
                        // contract. An unrelated exposed scalar is harmless,
                        // but aliasing this capture needs a different contract.
                        if targets
                            .iter()
                            .any(|target| scalar_roots.contains(&target.root))
                        {
                            return Err(error(
                                installation,
                                "handler lexical capture address exposure requires a memory contract",
                            ));
                        }
                    }
                }
                if !free.is_empty() {
                    // Copy scalar reads/writes preserve initialization. Taking
                    // an address could invalidate that invariant between two
                    // requests, including through subject arguments/closures.
                    if addressed_roots.is_none() {
                        let mut addressed = BTreeSet::new();
                        // LocalIds identify lexical bindings, not runtime storage:
                        // closure bodies use private capture cells, while capture
                        // initializers still evaluate in the installing scope.
                        let mut pending = vec![expression];
                        while let Some(scope) = pending.pop() {
                            nir::visit::expression_pruned(scope, &mut self.fuel, |node, fuel| {
                                match &node.kind {
                                    K::AddressOf(value) => {
                                        if let Some(place) = expression_place(value) {
                                            addressed.insert(place.root);
                                        }
                                    }
                                    K::Closure { captures, .. } => {
                                        *fuel = fuel
                                            .checked_sub(captures.len())
                                            .ok_or("handler capture traversal budget exhausted")?;
                                        pending.extend(
                                            captures
                                                .iter()
                                                .filter_map(|capture| capture.value.as_deref()),
                                        );
                                        return Ok(false);
                                    }
                                    K::Call {
                                        callee, arguments, ..
                                    } => {
                                        *fuel = fuel
                                            .checked_sub(arguments.len() + 1)
                                            .ok_or("handler call traversal budget exhausted")?;
                                        pending.push(callee);
                                        // Defaults observe the callee parameter environment.
                                        pending.extend(
                                            arguments
                                                .iter()
                                                .filter(|arg| !arg.is_default)
                                                .map(|arg| &arg.value),
                                        );
                                        return Ok(false);
                                    }
                                    _ => {}
                                }
                                Ok(true)
                            })
                            .map_err(|reason| error(installation, reason))?;
                        }
                        addressed_roots = Some(addressed);
                    }
                    if let Some(addressed) = addressed_roots.as_ref()
                        && free
                            .iter()
                            .any(|binding| addressed.contains(&root(*binding)))
                    {
                        return Err(error(
                            installation,
                            "handler lexical capture address exposure requires a memory contract",
                        ));
                    }
                }
                let parameter_summary =
                    super::super::memory::direct_handler_accesses_with_code_for(
                        self.package,
                        handler,
                        arm,
                        &captures,
                        &capture_memory_named,
                        &capture_memory_code,
                        &self.effect_memory_inputs,
                        effect_row,
                        self.text_provenance,
                        &mut self.fuel,
                    )
                    .map_err(|reason| error(installation, reason))?;
                let mut aggregate_borrow = false;
                for targets in pointer_captures.values() {
                    for target in targets {
                        let ty = owned_field_type(
                            self.package,
                            &outer.types[&target.root],
                            &target.fields,
                            &mut self.fuel,
                            installation,
                        )?;
                        aggregate_borrow |= !matches!(ty, Term::Primitive(_));
                    }
                }
                if aggregate_borrow {
                    let summary = parameter_summary.as_ref().ok_or_else(|| {
                        error(
                            installation,
                            "aggregate handler pointees require a complete field access summary",
                        )
                    })?;
                    // Pointer-free Copy fields can be read or replaced without
                    // rebinding aliases in the installer's state. Pointer-bearing
                    // Copy values can only be read, with stable origins below; the
                    // owner itself does not need Copy.
                    for (_, access) in &summary.capture_accesses {
                        if access.write {
                            super::super::memory::require_pointer_free_owned_for(
                                self.package,
                                &access.ty,
                                self.text_provenance,
                                &mut self.fuel,
                                0,
                            )
                            .map_err(|reason| error(installation, reason))?;
                        }
                        if (self.delivery)(&access.ty)
                            .map_err(|reason| error(installation, reason))?
                            != Delivery::Copy
                        {
                            return Err(error(
                                installation,
                                "borrowed handler field access requires Copy delivery",
                            ));
                        }
                    }
                }
                let stable_writes = match &parameter_summary {
                    Some(summary) => super::super::memory::stationary_handler_write_sites_for(
                        self.package,
                        arm,
                        parameters.len(),
                        &captures,
                        &summary.memory,
                        self.text_provenance,
                        &mut self.fuel,
                    )
                    .map_err(|reason| error(installation, reason))?,
                    None => BTreeSet::new(),
                };
                installation_stable_writes.extend(stable_writes);
                let outer_report = std::mem::take(&mut self.report);
                let outer_pending = std::mem::take(&mut self.pending);
                let outer_loops = std::mem::take(&mut self.loops);
                let outer_persistent = std::mem::take(&mut self.persistent_roots);
                let outer_captured = std::mem::take(&mut self.captured_roots);
                let outer_contract = self.exit_contract.take();
                let outer_handler = self.handler_result.replace((**result).clone());
                let outer_effect_return = std::mem::replace(&mut self.effect_return_enabled, false);
                let outer_return_values = std::mem::take(&mut self.effect_return_values);
                let outer_effect_loops = std::mem::take(&mut self.effect_loop_targets);
                let outer_completions = std::mem::take(&mut self.handler_completions);
                let mut frame = Flow {
                    pointer_slot_exposures: Some(self.pointer_slot_exposures(expression)?),
                    live: true,
                    ..Default::default()
                };
                self.predeclare_const_globals(&mut frame, arm.body.source)?;
                // Shared captures are observed at request time, not copied at
                // installation. They remain owned by the installing scope.
                let checked = self.in_temporary_scope(
                    arm.body.source,
                    TemporaryBoundary::Match,
                    &mut frame,
                    |this, frame| {
                        for (binding, ty) in &captures {
                            this.declare(frame, *binding, ty, installation)?;
                            // Captures refer to installer storage. An outer provider
                            // can mutate this same slot while this arm is suspended.
                            if outer.effect_mutable_roots.contains(&root(*binding)) {
                                frame.effect_mutable_roots.insert(root(*binding));
                            }
                            this.persistent_roots.insert(root(*binding));
                            if borrowed_code_roots.contains(binding) {
                                frame.stable_handler_slots.insert(root(*binding));
                            }
                            for (place, callable) in &capture_callables {
                                this.fuel = this
                                    .fuel
                                    .checked_sub(place.fields.len() + 1)
                                    .ok_or_else(|| {
                                        error(
                                            installation,
                                            "handler code field installation budget exhausted",
                                        )
                                    })?;
                                if place.root == root(*binding) {
                                    bound_callable_copy(callable, &mut this.fuel, installation, 0)?;
                                    frame.set_callable_at(place, callable.clone());
                                }
                            }
                            if let Some(domains) = capture_domains.get(binding) {
                                let domains =
                                    copy_enum_domains(domains, &mut this.fuel, installation)?;
                                this.install_enum_domains(
                                    frame,
                                    &Place {
                                        root: root(*binding),
                                        fields: vec![],
                                    },
                                    domains,
                                    installation,
                                )?;
                            }
                        }
                        for (place, targets) in &pointer_captures {
                            for target in targets {
                                if !frame.types.contains_key(&target.root) {
                                    let ty = &outer.types[&target.root];
                                    let shape = (this.shape)(ty)
                                        .map_err(|reason| error(installation, reason))?;
                                    frame
                                        .state
                                        .declare(target.root, &shape, true, &mut this.fuel)
                                        .map_err(|reason| {
                                            error(
                                                installation,
                                                format!("handler borrowed scalar: {reason:?}"),
                                            )
                                        })?;
                                    // Borrowed storage is not owned by the handler
                                    // and never enters its cleanup order.
                                    frame.types.insert(target.root, ty.clone());
                                }
                            }
                            // The full lexical installer has already excluded
                            // rebinding/address exposure of this slot. Nested
                            // handlers may reuse that proof, never synthesize it.
                            frame.stable_handler_slots.insert(place.root);
                            frame
                                .effect_borrows
                                .extend(targets.iter().map(|target| target.root));
                            frame.pointers.insert(place.clone(), targets.clone());
                            if let Some(qualified) = outer.pointer_guards.get(place) {
                                let mut retained = PointerTargetGuards::new();
                                for (target, guards) in qualified {
                                    this.charge_pointer_conditions(guards, installation)?;
                                    if targets.contains(target) {
                                        retained.insert(target.clone(), guards.clone());
                                    }
                                }
                                if !retained.is_empty() {
                                    frame.pointer_guards.insert(place.clone(), retained);
                                }
                            }
                        }
                        // Read-only pointer fields retain their installer origins.
                        // Import the reachable storage as borrowed, never owned;
                        // the access summary above still rejects pointer writes.
                        let mut reads_pointer_fields = false;
                        if let Some(summary) = &parameter_summary {
                            for (_, access) in &summary.capture_accesses {
                                reads_pointer_fields |= !access.target.through.is_empty()
                                    || !this
                                        .pointer_input_layout(&access.ty, installation)?
                                        .is_empty();
                            }
                        }
                        let mut pending: Vec<_> = if reads_pointer_fields {
                            frame.effect_borrows.iter().copied().collect()
                        } else {
                            Vec::new()
                        };
                        let mut imported = BTreeSet::new();
                        let mut imported_slots = BTreeSet::new();
                        while let Some(owner) = pending.pop() {
                            if !imported.insert(owner) {
                                continue;
                            }
                            // Only pointer-presence tags are stable. Ordinary data
                            // variants may still change while this handler is installed.
                            let owner_ty = outer.types[&owner].clone();
                            let layout = this.pointer_input_layout(&owner_ty, installation)?;
                            let mut stable_domains = EnumDomains::new();
                            for leaf in layout {
                                imported_slots.insert(Place {root: owner, fields: leaf.storage_fields});
                                let mut position = 0;
                                while position + 1 < leaf.input_fields.len() {
                                    this.fuel = this.fuel.checked_sub(1).ok_or_else(|| error(
                                        installation, "handler borrowed tag import budget exhausted"))?;
                                    if leaf.input_fields[position] == VARIANT_PATH {
                                        let path = &leaf.input_fields[..position];
                                        if let Some(tags) = outer.enum_domains.get(&owner).and_then(|domains| domains.get(path)) {
                                            this.fuel = this.fuel.checked_sub(path.len().saturating_add(tags.len()).saturating_add(1))
                                                .ok_or_else(|| error(installation, "handler borrowed tag copy budget exhausted"))?;
                                            stable_domains.insert(path.to_vec(), tags.clone());
                                        }
                                        position += 2;
                                    } else {
                                        position += 1;
                                    }
                                }
                            }
                            this.install_enum_domains(frame, &Place {root: owner, fields: vec![]}, stable_domains, installation)?;
                            let first = Place {root: owner, fields: vec![]};
                            for (slot, targets) in outer.pointers.range(first..)
                                .take_while(|(slot, _)| slot.root == owner)
                            {
                                this.fuel = this.fuel.checked_sub(slot.fields.len().saturating_add(1)).ok_or_else(|| {
                                    error(
                                        installation,
                                        "handler pointer field import budget exhausted",
                                    )
                                })?;
                                this.stable_handler_pointees(outer, targets, installation)?;
                                this.pointer_work(targets, installation)?;
                                for target in targets {
                                    if !frame.types.contains_key(&target.root) {
                                        let ty = &outer.types[&target.root];
                                        let shape = (this.shape)(ty)
                                            .map_err(|reason| error(installation, reason))?;
                                        frame
                                            .state
                                            .declare(target.root, &shape, true, &mut this.fuel)
                                            .map_err(|reason| {
                                                error(
                                                    installation,
                                                    format!(
                                                        "handler borrowed pointer field: {reason:?}"
                                                    ),
                                                )
                                            })?;
                                        frame.types.insert(target.root, ty.clone());
                                    }
                                    frame.effect_borrows.insert(target.root);
                                    pending.push(target.root);
                                }
                                imported_slots.insert(slot.clone());
                                frame.pointers.insert(slot.clone(), targets.clone());
                                if let Some(qualified) = outer.pointer_guards.get(slot) {
                                    let mut retained = PointerTargetGuards::new();
                                    for (target, guards) in qualified {
                                        this.charge_pointer_conditions(guards, installation)?;
                                        retained.insert(target.clone(), guards.clone());
                                    }
                                    frame.pointer_guards.insert(slot.clone(), retained);
                                }
                            }
                        }
                        if reads_pointer_fields {
                            let package = this.package;
                            let text_provenance = this.text_provenance;
                            let layout_cache = &mut this.layout_cache;
                            nir::visit::expression_in_closure_environment(expression, &mut this.fuel, |node, fuel| {
                                // Pointer writes through an alias require a request-time
                                // transition summary; an installation snapshot is insufficient.
                                if let K::WritePointer { value, .. } = &node.kind {
                                    if !layout_cache
                                        .as_mut()
                                        .pointer_input_layout_for(
                                            package,
                                            &value.ty,
                                            text_provenance,
                                            fuel,
                                        )?
                                        .is_empty()
                                    {
                                        return Err("handler borrowed pointer fields require stable storage during installation".into());
                                    }
                                }
                                if let Some(mutation) = mutated_pointer_slot(node, fuel)? {
                                    for slot in &imported_slots {
                                        *fuel = fuel.checked_sub(slot.fields.len().saturating_add(mutation.fields.len()).saturating_add(1))
                                            .ok_or("handler borrowed pointer stability budget exhausted")?;
                                        if mutation.root == slot.root &&
                                            (mutation.fields.starts_with(&slot.fields) || slot.fields.starts_with(&mutation.fields)) {
                                            return Err("handler borrowed pointer fields require stable storage during installation".into());
                                        }
                                    }
                                }
                                Ok(())
                            }).map_err(|reason| error(installation, reason))?;
                        }
                        this.predeclare_function_env_parameters(
                            frame,
                            outer,
                            false,
                            arm.body.source,
                        )?;
                        frame.memory_exposed |= !pointer_captures.is_empty();
                        let (pattern, mut guards) = outer_guards(&arm.pattern);
                        guards.extend(arm.guard.as_ref());
                        let mut parameter_origins = BTreeMap::new();
                        let mut parameter_guards = ValuePointerGuards::new();
                        if let Some(summary) = &parameter_summary {
                            let mut borrowed = BTreeSet::new();
                            for access in &summary.accesses {
                                this.fuel = this
                                    .fuel
                                    .checked_sub(access.input_fields.len() + 1)
                                    .ok_or_else(|| {
                                        error(installation, "handler input field budget exhausted")
                                    })?;
                                if !borrowed.insert((access.parameter, access.input_fields.clone()))
                                {
                                    continue;
                                }
                                let parameter = &parameters[access.parameter].ty;
                                let leaf = this
                                    .pointer_input_layout(parameter, installation)?
                                    .into_iter()
                                    .find(|leaf| leaf.input_fields == access.input_fields)
                                    .ok_or_else(|| {
                                        error(installation, "handler input field is not a pointer")
                                    })?;
                                if (this.delivery)(&leaf.pointee)
                                    .map_err(|reason| error(installation, reason))?
                                    != Delivery::Copy
                                {
                                    return Err(error(
                                        installation,
                                        "effect parameter access requires Copy scalar storage",
                                    ));
                                }
                                let mut borrowed_root = PlaceId {
                                    owner: u64::MAX - 1,
                                    local: u32::try_from(borrowed.len() - 1).map_err(|_| {
                                        error(installation, "effect borrowed field index overflow")
                                    })?,
                                };
                                // Captured pointers may already refer to virtual
                                // roots from the installer's borrowed parameters.
                                while frame.types.contains_key(&borrowed_root) {
                                    this.fuel = this.fuel.checked_sub(1).ok_or_else(|| {
                                        error(installation, "effect borrowed root budget exhausted")
                                    })?;
                                    borrowed_root.local =
                                        borrowed_root.local.checked_add(1).ok_or_else(|| {
                                            error(
                                                installation,
                                                "effect borrowed root index overflow",
                                            )
                                        })?;
                                }
                                let shape = (this.shape)(&leaf.pointee)
                                    .map_err(|reason| error(installation, reason))?;
                                frame
                                    .state
                                    .declare(borrowed_root, &shape, true, &mut this.fuel)
                                    .map_err(|reason| {
                                        error(
                                            installation,
                                            format!("effect parameter borrowed field: {reason:?}"),
                                        )
                                    })?;
                                frame.types.insert(borrowed_root, leaf.pointee.clone());
                                let mut path = vec![access.parameter];
                                path.extend(leaf.storage_fields);
                                // Distinct variants can share a physical slot.
                                // Keep all candidates rather than overwriting
                                // an earlier branch's conditional source.
                                if !leaf.guards.is_empty() {
                                    this.charge_pointer_conditions(&leaf.guards, installation)?;
                                    let guards = leaf
                                        .guards
                                        .into_iter()
                                        .map(|(fields, tag)| {
                                            (
                                                std::iter::once(access.parameter)
                                                    .chain(fields)
                                                    .collect(),
                                                tag,
                                            )
                                        })
                                        .collect();
                                    parameter_guards.entry(path.clone()).or_default().insert(
                                        Place {
                                            root: borrowed_root,
                                            fields: vec![],
                                        },
                                        guards,
                                    );
                                }
                                parameter_origins
                                    .entry(path)
                                    .or_insert_with(BTreeSet::new)
                                    .insert(Place {
                                        root: borrowed_root,
                                        fields: vec![],
                                    });
                                frame.memory_exposed = true;
                                frame.effect_borrows.insert(borrowed_root);
                                this.report.borrowed_roots.insert(
                                    borrowed_root,
                                    BorrowedRoot::Parameter {
                                        parameter: access.parameter,
                                        input_fields: access.input_fields.clone(),
                                        pointee: leaf.pointee,
                                    },
                                );
                            }
                        }
                        this.bind_pattern_with_pointer_guards(
                            pattern,
                            &input,
                            &parameter_origins,
                            &parameter_guards,
                            frame,
                            arm.body.source,
                            &mut vec![],
                            depth + 1,
                        )?;
                        for guard in guards {
                            this.observe_guard(guard, frame, depth + 1)?;
                            if constant_bool(guard, 0) == Some(false) {
                                frame.live = false;
                                return Ok(None);
                            }
                        }
                        let origins = this.evaluate_value_origins(&arm.body, frame, depth + 1)?;
                        let mut capturing_completion = None;
                        if frame.live {
                            this.check_return_origins(frame, &origins, arm.body.source)?;
                            if handler.abi == nir::effects::Abi::Capturing {
                                capturing_completion = Some(CapturingArmCompletion {
                                    origins,
                                    value_variants: frame.value_variants.clone(),
                                    value_callable: frame.value_callable.clone(),
                                    value_callables: frame.value_callables.clone(),
                                    value_captured_envs: frame.value_captured_envs.clone(),
                                    value_pointer_guards: frame.value_pointer_guards.clone(),
                                });
                            } else {
                                this.capture_handler_completion(frame, &origins, arm.body.source)?;
                            }
                            this.exit(frame, arm.body.source, CleanupReason::HandlerEnd)?;
                        }
                        Ok(capturing_completion)
                    },
                );
                let invocation = std::mem::replace(&mut self.report, outer_report);
                self.pending = outer_pending;
                self.loops = outer_loops;
                self.persistent_roots = outer_persistent;
                self.captured_roots = outer_captured;
                self.exit_contract = outer_contract;
                self.handler_result = outer_handler;
                self.effect_return_enabled = outer_effect_return;
                self.effect_return_values = outer_return_values;
                self.effect_loop_targets = outer_effect_loops;
                completions.extend(std::mem::replace(
                    &mut self.handler_completions,
                    outer_completions,
                ));
                if let Some(completion) = checked? {
                    capturing_completions.push(completion);
                }
                for state in invocation
                    .exits
                    .iter()
                    .chain(&invocation.failed_exits)
                    .chain(invocation.effect_exits.iter().map(|(_, state)| state))
                {
                    for targets in pointer_captures.values() {
                        for target in targets {
                            self.fuel = self.fuel.checked_sub(1).ok_or_else(|| {
                                error(
                                    installation,
                                    "handler borrowed storage preservation budget exhausted",
                                )
                            })?;
                            state.require_present(&Place {root: target.root, fields: vec![]})
                                .map_err(|_| error(installation,
                                    "borrowed handler pointee must remain complete on every exit"))?;
                        }
                    }
                    for binding in &borrowed_owner_roots {
                        self.fuel = self.fuel.checked_sub(1).ok_or_else(|| {
                            error(
                                installation,
                                "handler callable environment preservation budget exhausted",
                            )
                        })?;
                        state.require_present(&Place {root:root(*binding),fields:vec![]})
                            .map_err(|_| error(installation, if borrowed_code_roots.contains(binding) {
                                "borrowed handler callable environment must remain complete on every exit"
                            } else {
                                "borrowed handler data capture must remain complete on every exit"
                            }))?;
                    }
                }
                if let Some(summary) = parameter_summary {
                    local_accesses.extend(summary.accesses);
                }
                self.fuel = self
                    .fuel
                    .checked_sub(invocation.lexical_returns.len())
                    .ok_or_else(|| {
                        error(installation, "handler return summary budget exhausted")
                    })?;
                installation_returns.extend(invocation.lexical_returns.iter().cloned());
                self.fuel = self
                    .fuel
                    .checked_sub(invocation.lexical_loop_exits.len())
                    .ok_or_else(|| error(installation, "handler loop summary budget exhausted"))?;
                installation_loop_targets.extend(invocation.lexical_loop_exits.iter().copied());
                installation_may_reject |= handler.abi == nir::effects::Abi::DirectPassing
                    && !invocation.failed_exits.is_empty();
                self.report.handlers.push(HandlerReport {
                    installation,
                    handler: handler_index,
                    arm: arm_index,
                    definition: arm.clone(),
                    result: (**result).clone(),
                    invocation,
                });
            }
            let mut complete = handler.fallback.is_none();
            let mut fallback_parameter = None;
            let mut parameter_accesses = local_accesses;
            if let Some(slot) = handler.fallback {
                for input in &self.effect_result_inputs {
                    input.charge(&mut self.fuel, installation)?;
                    if input.slot == slot
                        && input.operation == handler.operation
                        && input.abi == handler.abi
                        && input.signature == handler.signature
                    {
                        completions.extend(input.values.iter().cloned());
                        fallback_parameter = input.forwarded_parameters.clone();
                        parameter_accesses.extend(input.parameter_accesses.iter().cloned());
                        complete = true;
                        break;
                    }
                }
            }
            if complete {
                for argument in &handler.operation.arguments {
                    crate::associated::charge_projection_copy(argument, &mut self.fuel)
                        .map_err(|e| error(installation, e))?;
                }
                self.fuel = self
                    .fuel
                    .checked_sub(completions.len() + 1)
                    .ok_or_else(|| {
                        error(installation, "handler result premise budget exhausted")
                    })?;
                let mut copy_parameters = BTreeSet::new();
                for (index, parameter) in parameters.iter().enumerate() {
                    self.fuel = self.fuel.checked_sub(1).ok_or_else(|| {
                        error(installation, "effect copy premise budget exhausted")
                    })?;
                    if (self.delivery)(&parameter.ty)
                        .map_err(|reason| error(installation, reason))?
                        == Delivery::Copy
                    {
                        copy_parameters.insert(index);
                    }
                }
                result_inputs.push(EffectResultInput {
                    owned_inputs: matches!(
                        handler.abi,
                        nir::effects::Abi::Direct | nir::effects::Abi::Async
                    )
                        && super::super::memory::effect_data_layout(
                            self.package,
                            result,
                            &mut self.fuel,
                            0,
                        )
                        .map_err(|reason| error(installation, reason))?,
                    parameter_accesses,
                    copy_parameters,
                    slot: handler_index,
                    operation: handler.operation.clone(),
                    abi: handler.abi,
                    signature: handler.signature.clone(),
                    values: completions,
                    forwarded_parameters: if matches!(
                        handler.abi,
                        nir::effects::Abi::Capturing | nir::effects::Abi::Async
                    ) {
                        None
                    } else {
                        let local = super::super::effect_transfer::forwarded_parameters_in(
                            handler,
                            &self.effect_memory_inputs,
                            &mut self.fuel,
                        )
                        .map_err(|reason| error(installation, reason))?;
                        if handler.fallback.is_some() {
                            super::super::effect_transfer::with_handler_fallback_in(
                                handler,
                                fallback_parameter.as_ref(),
                                &self.effect_memory_inputs,
                                &mut self.fuel,
                            )
                            .map_err(|reason| error(installation, reason))?
                        } else {
                            local
                        }
                    },
                });
            }
        }
        // Validate the installation only after every arm has supplied its own
        // proof. An arm cannot authorize an unproved write in another arm or in
        // the computation. Addresses retain the ordinary whole-scope checks.
        for (captured, layout) in &pointer_slot_checks {
            nir::visit::expression_in_closure_environment(
                expression,
                &mut self.fuel,
                |node, fuel| {
                    if !installation_stable_writes.contains(&(node as *const Expr as usize)) {
                        if let Some(mutation) = mutated_pointer_slot(node, fuel)? {
                            check_capture_slot_mutation(&mutation, *captured, layout, fuel)?;
                        }
                    }
                    Ok(())
                },
            )
            .map_err(|reason| error(installation, reason))?;
        }
        Ok((
            installation_may_reject,
            installation_returns,
            installation_loop_targets,
            result_inputs,
            capturing_completions,
        ))
    }
}

impl<'a, F: FnMut(&Term) -> Result<Delivery, String>, G: FnMut(&Term) -> Result<Shape, String>>
    Analyzer<'a, F, G>
{
    fn check_effect_memory_context(&mut self, expr: &Expr, flow: &Flow) -> Result<(), Error> {
        if !flow.memory_exposed {
            return Ok(());
        }
        let K::EffectRequest {
            operation,
            abi,
            signature,
            ..
        } = &expr.kind
        else {
            unreachable!()
        };
        let mut established = false;
        for input in &self.effect_memory_inputs {
            input
                .charge_parameter_accesses(&mut self.fuel)
                .map_err(|reason| error(expr.source, reason))?;
            self.fuel = self
                .fuel
                .checked_sub(1)
                .ok_or_else(|| error(expr.source, "effect memory premise budget exhausted"))?;
            if &input.operation == operation && input.abi == *abi && input.signature == **signature
            {
                established = true;
                break;
            }
        }
        if !established {
            if self.defer_unknown_calls {
                // A hypothetical closure body has no installer yet. Retain an
                // obligation; actual invocation must establish memory premises.
                self.report.deferred_calls.push(expr.source);
                return Ok(());
            }
            return Err(error(
                expr.source,
                "effect request with pointer dependencies requires a memory contract",
            ));
        }
        // The matched premise describes a value supplied at installation.
        // Reading a pointer-free direct-passing slot cannot enter handler code or
        // access its captures. Unrelated pointer/owner state need not satisfy
        // the stronger precondition for invoking an ordinary direct handler.
        if *abi == nir::effects::Abi::DirectPassing
            && super::super::memory::data_passing_signature(self.package, signature, &mut self.fuel)
                .map_err(|reason| error(expr.source, reason))?
        {
            return Ok(());
        }
        for targets in flow.pointers.values() {
            self.stable_handler_pointees(flow, targets, expr.source)?;
        }
        Ok(())
    }

    pub(super) fn authorize_effect_borrow(
        &mut self,
        caller: &Flow,
        targets: &BTreeSet<Place>,
        inner: &mut Flow,
        binding: LocalId,
        source: SourceRange,
    ) -> Result<(), Error> {
        self.stable_handler_pointees(caller, targets, source)?;
        let ty = inner
            .types
            .get(&root(binding))
            .ok_or_else(|| error(source, "closure borrowed binding type is missing"))?;
        let (pointer_depth, _) = self.pointer_representation(ty, source)?.ok_or_else(|| {
            error(
                source,
                "closure borrowed binding has no pointer representation",
            )
        })?;
        let borrowed = inner
            .pointers
            .get(&Place {
                root: root(binding),
                fields: vec![0; pointer_depth],
            })
            .ok_or_else(|| error(source, "closure borrowed frame is missing"))?;
        self.pointer_work(borrowed, source)?;
        inner
            .effect_borrows
            .extend(borrowed.iter().map(|place| place.root));
        Ok(())
    }

    pub(super) fn conditional_handler_borrows(
        &mut self,
        frame: &mut Flow,
        inputs: &BTreeMap<PlaceId, BorrowedRoot>,
        source: SourceRange,
    ) -> Result<(), Error> {
        // Like a function's borrowed scalar parameters, these are conditional
        // premises for a closure body. Its exported footprint must still be
        // checked against the actual capture/argument targets at every call.
        // Pointer-bearing storage cannot use this rule: a handler could change
        // hidden provenance which the scalar footprint does not describe.
        for input in inputs.keys() {
            self.fuel = self
                .fuel
                .checked_sub(1)
                .ok_or_else(|| error(source, "closure handler input budget exhausted"))?;
            let ty = frame
                .types
                .get(input)
                .ok_or_else(|| error(source, "closure handler input has no storage type"))?;
            if super::super::memory::effect_data_layout(self.package, ty, &mut self.fuel, 0)
                .map_err(|reason| error(source, reason))?
            {
                frame.effect_borrows.insert(*input);
            }
        }
        Ok(())
    }

    pub(super) fn copy_effect_memory_inputs(
        &mut self,
        source: SourceRange,
    ) -> Result<Vec<super::super::memory::EffectInput>, Error> {
        self.fuel = self
            .fuel
            .checked_sub(self.effect_memory_inputs.len())
            .ok_or_else(|| error(source, "effect memory premise copy budget exhausted"))?;
        for input in &self.effect_memory_inputs {
            input
                .charge_parameter_accesses(&mut self.fuel)
                .map_err(|reason| error(source, reason))?;
            self.fuel = self
                .fuel
                .checked_sub(
                    input
                        .forwarded_parameters
                        .as_ref()
                        .map_or(0, BTreeSet::len)
                        .saturating_add(input.copy_parameters.len()),
                )
                .ok_or_else(|| error(source, "effect transfer premise budget exhausted"))?;
            super::super::memory::bound_type(&input.signature, &mut self.fuel)
                .map_err(|e| error(source, e))?;
            for argument in &input.operation.arguments {
                super::super::memory::bound_type(argument, &mut self.fuel)
                    .map_err(|e| error(source, e))?;
            }
        }
        Ok(self.effect_memory_inputs.clone())
    }

    /// Called only after all installation arms have passed resource analysis.
    /// An established row may mutate stable captures. A proven identity transfer
    /// retains candidate operand origins. Completed direct handlers may also
    /// consume tracked owned inputs when their result has no escaping aliases.
    pub(super) fn installed_effect_memory_inputs(
        &mut self,
        handlers: &[nir::program::EffectHandler],
        outer: &[nir::effects::Operation],
        results: &[EffectResultInput],
        flow: &Flow,
        source: SourceRange,
    ) -> Result<Vec<super::super::memory::EffectInput>, Error> {
        let previous = self.copy_effect_memory_inputs(source)?;
        let mut inputs = vec![];
        // Resolve the complete outer row against the incoming installation,
        // before adding local providers. A local operation of the same name
        // must never manufacture evidence for its own fallback.
        for operation in outer {
            let mut found = None;
            for input in &previous {
                self.fuel = self
                    .fuel
                    .checked_sub(1)
                    .ok_or_else(|| error(source, "outer effect memory premise budget exhausted"))?;
                if &input.operation == operation {
                    super::super::memory::bound_type(&input.signature, &mut self.fuel)
                        .map_err(|e| error(source, e))?;
                    for argument in &input.operation.arguments {
                        super::super::memory::bound_type(argument, &mut self.fuel)
                            .map_err(|e| error(source, e))?;
                    }
                    found = Some(input.clone());
                    break;
                }
            }
            let Some(input) = found else {
                return Ok(vec![]);
            };
            inputs.push(input);
        }
        for (handler_index, handler) in handlers.iter().enumerate() {
            self.fuel = self
                .fuel
                .checked_sub(1)
                .ok_or_else(|| error(source, "effect memory installation budget exhausted"))?;
            let Term::Function { parameters, result } = &handler.signature else {
                return Ok(vec![]);
            };
            let mut forwarded = super::super::effect_transfer::forwarded_parameters_in(
                handler,
                &self.effect_memory_inputs,
                &mut self.fuel,
            )
            .map_err(|reason| error(source, reason))?;
            if let Some(slot) = handler.fallback {
                self.fuel = self
                    .fuel
                    .checked_sub(inputs.len())
                    .ok_or_else(|| error(source, "fallback memory premise budget exhausted"))?;
                let previous = inputs.iter().find(|input| {
                    input.operation == handler.operation
                        && input.abi == handler.abi
                        && input.signature == handler.signature
                });
                forwarded = super::super::effect_transfer::with_handler_fallback_in(
                    handler,
                    previous.and_then(|input| input.forwarded_parameters.as_ref()),
                    &self.effect_memory_inputs,
                    &mut self.fuel,
                )
                .map_err(|reason| error(source, reason))?;
                if outer.get(slot) != Some(&handler.operation)
                    || !inputs.iter().any(|input| {
                        input.operation == handler.operation
                            && input.abi == handler.abi
                            && input.signature == handler.signature
                    })
                {
                    return Ok(vec![]);
                }
            }
            if !matches!(
                handler.abi,
                nir::effects::Abi::Direct
                    | nir::effects::Abi::DirectPassing
                    | nir::effects::Abi::Capturing
                    | nir::effects::Abi::Async
            ) || handler.abi == nir::effects::Abi::DirectPassing
                && (!parameters.is_empty()
                    || !super::super::memory::effect_data_layout(
                        self.package,
                        result,
                        &mut self.fuel,
                        0,
                    )
                    .map_err(|reason| error(source, reason))?)
            {
                return Ok(vec![]);
            }
            let identity_transfer = (super::super::memory::effect_transfer_layout(
                self.package,
                result,
                &mut self.fuel,
            )
            .map_err(|reason| error(source, reason))?
                || super::super::memory::effect_data_layout(
                    self.package,
                    result,
                    &mut self.fuel,
                    0,
                )
                .map_err(|reason| error(source, reason))?)
                && forwarded.as_ref().is_some_and(|indices| {
                    !indices.is_empty()
                        && indices
                            .iter()
                            .all(|slot| parameters.get(*slot).is_some_and(|p| p.ty == **result))
                });
            let data_result =
                super::super::memory::effect_data_layout(self.package, result, &mut self.fuel, 0)
                    .map_err(|reason| error(source, reason))?;
            let capturing_result = handler.abi == nir::effects::Abi::Capturing
                && (**result == Term::Primitive(nir::Primitive::Never)
                    || **result == Term::Primitive(nir::Primitive::Continuation)
                    || super::super::memory::effect_transfer_layout(
                        self.package,
                        result,
                        &mut self.fuel,
                    )
                    .map_err(|reason| error(source, reason))?);
            if !identity_transfer && !data_result && !capturing_result {
                return Ok(vec![]);
            }
            self.fuel = self
                .fuel
                .checked_sub(results.len().saturating_add(1))
                .ok_or_else(|| error(source, "owned effect input admission budget exhausted"))?;
            let owned_input = matches!(
                handler.abi,
                nir::effects::Abi::Direct | nir::effects::Abi::Async
            )
                && data_result
                && results.iter().any(|result| {
                    result.owned_inputs
                        && result.slot == handler_index
                        && result.operation == handler.operation
                        && result.abi == handler.abi
                        && result.signature == handler.signature
                });
            let mut copy_parameters = BTreeSet::new();
            for (slot, parameter) in parameters.iter().enumerate() {
                if identity_transfer
                    && forwarded
                        .as_ref()
                        .is_some_and(|indices| indices.contains(&slot))
                {
                    continue;
                }
                if (self.delivery)(&parameter.ty).map_err(|reason| error(source, reason))?
                    == Delivery::Copy
                    && super::super::memory::effect_transfer_layout(
                        self.package,
                        &parameter.ty,
                        &mut self.fuel,
                    )
                    .map_err(|reason| error(source, reason))?
                {
                    copy_parameters.insert(slot);
                    continue;
                }
                if owned_input
                    && super::super::memory::effect_transfer_layout(
                        self.package,
                        &parameter.ty,
                        &mut self.fuel,
                    )
                    .map_err(|reason| error(source, reason))?
                {
                    continue;
                }
                if !super::super::memory::effect_data_layout(
                    self.package,
                    &parameter.ty,
                    &mut self.fuel,
                    0,
                )
                .map_err(|reason| error(source, reason))?
                {
                    return Ok(vec![]);
                }
            }
            crate::associated::charge_projection_copy(&handler.signature, &mut self.fuel)
                .map_err(|e| error(source, e))?;
            for argument in &handler.operation.arguments {
                crate::associated::charge_projection_copy(argument, &mut self.fuel)
                    .map_err(|e| error(source, e))?;
            }
            let mut parameter_accesses = BTreeSet::new();
            for result in results {
                result.charge(&mut self.fuel, source)?;
                if result.slot == handler_index
                    && result.operation == handler.operation
                    && result.abi == handler.abi
                    && result.signature == handler.signature
                {
                    parameter_accesses.extend(result.parameter_accesses.iter().cloned());
                }
            }
            inputs.push(super::super::memory::EffectInput {
                owned_inputs: owned_input,
                parameter_accesses,
                copy_parameters,
                forwarded_parameters: forwarded,
                operation: handler.operation.clone(),
                abi: handler.abi,
                signature: handler.signature.clone(),
            });
        }
        if flow.memory_exposed {
            for targets in flow.pointers.values() {
                self.stable_handler_pointees(flow, targets, source)?;
            }
        }
        Ok(inputs)
    }
}

impl<'a, F: FnMut(&Term) -> Result<Delivery, String>, G: FnMut(&Term) -> Result<Shape, String>>
    Analyzer<'a, F, G>
{
    pub(super) fn copy_effect_result_inputs(
        &mut self,
        source: SourceRange,
    ) -> Result<Vec<EffectResultInput>, Error> {
        for input in &self.effect_result_inputs {
            input.charge(&mut self.fuel, source)?;
        }
        Ok(self.effect_result_inputs.clone())
    }

    pub(super) fn capture_handler_completion(
        &mut self,
        flow: &Flow,
        origins: &ValueOrigins,
        source: SourceRange,
    ) -> Result<(), Error> {
        if !origins.is_empty() {
            return Err(error(
                source,
                "handler completion needs a pointer provenance contract",
            ));
        }
        let value = self.handler_value_evidence(flow, source)?;
        self.handler_completions.push(value);
        Ok(())
    }

    fn handler_value_evidence(
        &mut self,
        flow: &Flow,
        source: SourceRange,
    ) -> Result<std::sync::Arc<HandlerReturnValue>, Error> {
        self.fuel = self
            .fuel
            .checked_sub(1)
            .ok_or_else(|| error(source, "handler value evidence budget exhausted"))?;
        let callable = flow
            .value_callable
            .as_ref()
            .map(|value| export_callable_evidence(value, &mut self.fuel, 0))
            .transpose()?;
        let mut fields = BTreeMap::new();
        for (path, value) in &flow.value_callables {
            if path.is_empty() {
                continue;
            }
            self.fuel = self
                .fuel
                .checked_sub(path.len() + 1)
                .ok_or_else(|| error(source, "handler completion budget exhausted"))?;
            fields.insert(
                path.clone(),
                export_callable_evidence(value, &mut self.fuel, 0)?,
            );
        }
        let variants = copy_enum_domains(&flow.value_variants, &mut self.fuel, source)?;
        Ok(std::sync::Arc::new(HandlerReturnValue {
            source,
            origins: BTreeMap::new(),
            pointer_guards: BTreeMap::new(),
            callable,
            fields,
            variants,
        }))
    }

    fn restore_effect_result(
        &mut self,
        expression: &Expr,
        flow: &mut Flow,
        arguments: &[std::sync::Arc<HandlerReturnValue>],
    ) -> Result<bool, Error> {
        let K::EffectRequest {
            operation,
            abi,
            signature,
            allowed_index,
            ..
        } = &expression.kind
        else {
            unreachable!()
        };
        let source = expression.source;
        let mut values = None;
        for input in &self.effect_result_inputs {
            input.charge(&mut self.fuel, source)?;
            if input.slot == *allowed_index
                && &input.operation == operation
                && input.abi == *abi
                && input.signature == **signature
            {
                values = Some(if let Some(parameters) = &input.forwarded_parameters {
                    let mut values = Vec::new();
                    for parameter in parameters {
                        values.push(
                            arguments
                                .get(*parameter)
                                .ok_or_else(|| {
                                    error(source, "effect forwarded parameter is out of range")
                                })?
                                .clone(),
                        );
                    }
                    values
                } else {
                    input.values.clone()
                });
                break;
            }
        }
        let Some(values) = values else {
            return Ok(true);
        };
        if *abi == nir::effects::Abi::Capturing {
            let Term::Function { result, .. } = &**signature else {
                unreachable!()
            };
            return Ok(**result != Term::Primitive(nir::Primitive::Never));
        }
        if *abi == nir::effects::Abi::Async {
            return Ok(!values.is_empty());
        }
        if values.is_empty() {
            return Ok(false);
        }
        let mut first = true;
        for value in values {
            let callable = value
                .callable
                .as_ref()
                .map(|e| restore_callable_evidence(e, &mut self.fuel, 0))
                .transpose()?;
            let mut fields = BTreeMap::new();
            for (path, evidence) in &value.fields {
                self.fuel = self
                    .fuel
                    .checked_sub(path.len() + 1)
                    .ok_or_else(|| error(source, "effect result field budget exhausted"))?;
                fields.insert(
                    path.clone(),
                    restore_callable_evidence(evidence, &mut self.fuel, 0)?,
                );
            }
            if first {
                flow.value_callable = callable;
                flow.value_callables = fields;
                flow.value_variants = copy_enum_domains(&value.variants, &mut self.fuel, source)?;
                first = false;
            } else {
                flow.value_callable = match (&flow.value_callable, callable) {
                    (Some(previous), Some(next)) => {
                        merge_callable_provenance(previous, &next, &mut self.fuel, source, 0)?
                    }
                    _ => None,
                };
                flow.value_callables = join_guarded_callables(
                    &flow.value_callables,
                    &fields,
                    &flow.value_variants,
                    &value.variants,
                    &mut self.fuel,
                    source,
                )?;
                flow.value_variants = join_enum_domains(
                    &flow.value_variants,
                    &value.variants,
                    &mut self.fuel,
                    source,
                )?;
            }
        }
        Ok(true)
    }
}

/// Operations delivering callable storage require a call-specific resource
/// context, including when the function itself returns an ordinary scalar.
pub fn effect_result_slots(
    package: &Package,
    signature: &Term,
    fuel: &mut usize,
    source: SourceRange,
) -> Result<Vec<usize>, Error> {
    effect_result_slots_with_envs(package, signature, &[], fuel, source)
}

/// Include explicit and implicit pointer environment parameters when checking
/// whether an effectful operation requires call-specific handler premises.
pub fn effect_result_slots_with_envs(
    package: &Package,
    signature: &Term,
    env_parameter_types: &[Term],
    fuel: &mut usize,
    source: SourceRange,
) -> Result<Vec<usize>, Error> {
    let Term::Function { parameters, result } = signature.callable_signature() else {
        return Ok(vec![]);
    };
    let Term::Computation { effects, .. } = result.as_ref() else {
        return Ok(vec![]);
    };
    let mut pointer_context =
        contains_pointer_value(Some(package), completion_type(result), fuel, source, 0)?;
    for parameter in parameters {
        pointer_context |= contains_pointer_value(Some(package), &parameter.ty, fuel, source, 0)?;
    }
    for env_ty in env_parameter_types {
        pointer_context |= contains_pointer_value(Some(package), env_ty, fuel, source, 0)?;
    }
    let mut slots = vec![];
    for (slot, operation) in effects.iter().enumerate() {
        *fuel = fuel
            .checked_sub(package.effects.len() + 1)
            .ok_or_else(|| error(source, "effect result row budget exhausted"))?;
        let declaration = package
            .effects
            .iter()
            .find(|e| e.declaration == operation.declaration)
            .ok_or_else(|| error(source, "effect result operation is missing"))?;
        crate::associated::charge_projection_copy(&declaration.signature, fuel)
            .map_err(|e| error(source, e))?;
        for arg in &operation.arguments {
            crate::associated::charge_projection_copy(arg, fuel).map_err(|e| error(source, e))?;
        }
        let signature = declaration
            .instantiate_signature(&operation.arguments, fuel)
            .map_err(|e| error(source, e.to_string()))?;
        let Term::Function { parameters, result } = signature else {
            return Err(error(source, "effect result signature missing"));
        };
        let mut operation_context = contains_effect_value(Some(package), &result, fuel, source, 0)?;
        for parameter in &parameters {
            operation_context |=
                contains_pointer_value(Some(package), &parameter.ty, fuel, source, 0)?;
        }
        if pointer_context || operation_context {
            slots.push(slot);
        }
    }
    Ok(slots)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn effect_result_slots_with_body(
    package: &Package,
    declarations: &crate::declarations::Metadata<'_>,
    declaration_source: Option<::materialization::DeclarationSource<'_>>,
    methods: &mut crate::memory::MethodCallees,
    signature: &Term,
    env_parameter_types: &[Term],
    body: Option<&Expr>,
    uninstantiated: bool,
    fuel: &mut usize,
    source: SourceRange,
) -> Result<Vec<usize>, Error> {
    let mut slots =
        effect_result_slots_with_envs(package, signature, env_parameter_types, fuel, source)?;
    let Some(body) = body else {
        return Ok(slots);
    };
    let Term::Function { result, .. } = signature.callable_signature() else {
        return Ok(slots);
    };
    let Term::Computation { effects, .. } = result.as_ref() else {
        return Ok(slots);
    };
    if effects.is_empty() || slots.len() >= effects.len() {
        return Ok(slots);
    }
    let mut visited = BTreeSet::new();
    let exposed_ops = body_memory_exposed_effect_ops(
        package,
        declarations,
        declaration_source,
        methods,
        effects,
        body,
        uninstantiated,
        &mut visited,
        fuel,
        source,
        0,
    )?;
    if exposed_ops.is_empty() {
        return Ok(slots);
    }
    for (slot, operation) in effects.iter().enumerate() {
        if !slots.contains(&slot)
            && exposed_ops.iter().any(|op| {
                if uninstantiated {
                    op.declaration == operation.declaration
                } else {
                    *op == operation
                }
            })
        {
            slots.push(slot);
        }
    }
    slots.sort_unstable();
    Ok(slots)
}

#[allow(clippy::too_many_arguments)]
fn body_memory_exposed_effect_ops<'e>(
    package: &'e Package,
    declarations: &crate::declarations::Metadata<'e>,
    declaration_source: Option<::materialization::DeclarationSource<'e>>,
    methods: &mut crate::memory::MethodCallees,
    effects: &'e [nir::effects::Operation],
    body: &'e Expr,
    uninstantiated: bool,
    visited: &mut BTreeSet<(nir::DeclarationId, Vec<crate::memory::OrderedTerm>)>,
    fuel: &mut usize,
    source: SourceRange,
    depth: usize,
) -> Result<Vec<&'e nir::effects::Operation>, Error> {
    if depth >= 64 {
        return Err(error(
            source,
            "effect body memory traversal depth exhausted",
        ));
    }
    let mut has_address_of = false;
    let mut requested_ops = Vec::new();
    let mut calls: Vec<(Expr, Vec<nir::effects::Operation>)> = Vec::new();
    fn collect_scope<'a>(
        expr: &'a Expr,
        shadowed: &[nir::effects::Operation],
        has_address_of: &mut bool,
        requested_ops: &mut Vec<&'a nir::effects::Operation>,
        calls: &mut Vec<(Expr, Vec<nir::effects::Operation>)>,
        fuel: &mut usize,
    ) -> Result<(), String> {
        nir::visit::expression_pruned(expr, fuel, |node, fuel| match &node.kind {
            K::Closure { captures, .. } => {
                *fuel = fuel
                    .checked_sub(captures.len())
                    .ok_or("effect body capture traversal budget exhausted")?;
                for capture in captures {
                    if let Some(value) = &capture.value {
                        collect_scope(value, shadowed, has_address_of, requested_ops, calls, fuel)?;
                    }
                }
                Ok(false)
            }
            K::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                *fuel = fuel
                    .checked_sub(handlers.len().saturating_add(1))
                    .ok_or("effect handler scope traversal budget exhausted")?;
                let mut inner_shadowed = shadowed.to_vec();
                for handler in handlers {
                    if handler.fallback.is_none() && !inner_shadowed.contains(&handler.operation) {
                        inner_shadowed.push(handler.operation.clone());
                    }
                }
                collect_scope(
                    computation,
                    &inner_shadowed,
                    has_address_of,
                    requested_ops,
                    calls,
                    fuel,
                )?;
                Ok(false)
            }
            K::AddressOf(_) => {
                *has_address_of = true;
                Ok(true)
            }
            K::EffectRequest { operation, .. } => {
                if !shadowed.contains(operation) {
                    requested_ops.push(operation);
                }
                Ok(true)
            }
            K::Call { callee, .. } => {
                if matches!(
                    callee.kind,
                    K::Function(_) | K::FunctionInstance { .. } | K::TraitMethod { .. }
                ) {
                    calls.push((callee.as_ref().clone(), shadowed.to_vec()));
                }
                Ok(true)
            }
            _ => Ok(true),
        })
    }
    collect_scope(
        body,
        &[],
        &mut has_address_of,
        &mut requested_ops,
        &mut calls,
        fuel,
    )
    .map_err(|reason| error(source, reason))?;

    let mut needed = Vec::new();
    if has_address_of {
        for operation in requested_ops {
            if effects.iter().any(|outer| {
                if uninstantiated {
                    outer.declaration == operation.declaration
                } else {
                    outer == operation
                }
            }) {
                needed.push(operation);
            }
        }
    }

    for (callee, shadowed) in calls {
        let Term::Function { result, .. } = callee.ty.callable_signature() else {
            continue;
        };
        let Term::Computation {
            effects: callee_effects,
            ..
        } = result.as_ref()
        else {
            continue;
        };
        if callee_effects.is_empty() {
            continue;
        }
        let callee_effects = callee_effects.clone();
        let selected = if matches!(callee.kind, K::TraitMethod { .. }) {
            let mut domains = None;
            match methods.select_with_context(
                package,
                &callee,
                declaration_source,
                Some(declarations),
                &mut domains,
                fuel,
                true,
            ) {
                Ok(expr) => expr,
                Err(reason)
                    if reason.contains("budget exhausted")
                        || reason.contains("depth exhausted") =>
                {
                    return Err(error(source, reason));
                }
                Err(_) => continue,
            }
        } else {
            callee
        };
        let (decl, args): (nir::DeclarationId, Vec<Term>) = match &selected.kind {
            K::Function(decl) => (*decl, vec![]),
            K::FunctionInstance {
                declaration,
                arguments,
            } => (*declaration, arguments.clone()),
            _ => continue,
        };
        let key = (
            decl,
            args.iter()
                .cloned()
                .map(crate::memory::OrderedTerm)
                .collect::<Vec<_>>(),
        );
        if !visited.insert(key) {
            continue;
        }
        let (callee_fn, remaining_args) = match declarations.runtime_body_checked(decl, &args, fuel)
        {
            Ok(found) => found,
            Err(reason) if reason.contains("budget exhausted") => {
                return Err(error(source, reason));
            }
            Err(_) => continue,
        };
        let Term::Function {
            result: callee_fn_result,
            ..
        } = callee_fn.signature.callable_signature()
        else {
            continue;
        };
        let Term::Computation {
            effects: callee_fn_effects,
            ..
        } = callee_fn_result.as_ref()
        else {
            continue;
        };
        let callee_uninstantiated = !remaining_args.is_empty();
        let callee_needed = body_memory_exposed_effect_ops(
            package,
            declarations,
            declaration_source,
            methods,
            callee_fn_effects,
            &callee_fn.body,
            callee_uninstantiated,
            visited,
            fuel,
            source,
            depth + 1,
        )?;
        for (slot, fn_op) in callee_fn_effects.iter().enumerate() {
            let needs_slot = callee_needed.iter().any(|op| {
                if callee_uninstantiated {
                    op.declaration == fn_op.declaration
                } else {
                    *op == fn_op
                }
            });
            if !needs_slot {
                continue;
            }
            let Some(call_op) = callee_effects.get(slot) else {
                continue;
            };
            if shadowed.contains(call_op) {
                continue;
            }
            for outer in effects {
                let matches_outer = if uninstantiated {
                    outer.declaration == call_op.declaration
                } else {
                    outer == call_op
                };
                if matches_outer && !needed.contains(&outer) {
                    needed.push(outer);
                }
            }
        }
    }
    Ok(needed)
}

impl<'a, F: FnMut(&Term) -> Result<Delivery, String>, G: FnMut(&Term) -> Result<Shape, String>>
    Analyzer<'a, F, G>
{
    pub(super) fn effect_inputs_for(
        &mut self,
        signature: &Term,
        source: SourceRange,
    ) -> Result<Vec<EffectResultInput>, Error> {
        let Term::Function { result, .. } = signature.callable_signature() else {
            return Ok(vec![]);
        };
        let Term::Computation { effects, .. } = result.as_ref() else {
            return Ok(vec![]);
        };
        let mut selected = vec![];
        for input in &self.effect_result_inputs {
            input.charge(&mut self.fuel, source)?;
            if effects.get(input.slot) == Some(&input.operation) {
                selected.push(input.clone());
            }
        }
        Ok(selected)
    }
}
