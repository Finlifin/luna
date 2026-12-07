//! Reconstruct a completed value as typed NIR in the receiving source world.
//! All fields of one graph share closure bindings until its root is complete.
use super::*;
use comptime_interpretor::ClosureIdentity;
use std::collections::{BTreeMap, BTreeSet};

mod captures;

#[derive(Default)]
pub(super) struct ClosureRegistry {
    buckets: BTreeMap<u64, Vec<usize>>,
    identities: Vec<ClosureIdentity>,
}

impl ClosureRegistry {
    pub(super) fn intern(
        &mut self,
        closure: &std::sync::Arc<comptime_interpretor::Closure>,
    ) -> usize {
        let identity = ClosureIdentity::new(closure);
        let digest = closure_digest(closure);
        let bucket = self.buckets.entry(digest).or_default();
        if let Some(&id) = bucket.iter().find(|&&id| self.identities[id] == identity) {
            return id;
        }
        let id = self.identities.len();
        self.identities.push(identity);
        bucket.push(id);
        id
    }
}

fn closure_digest(closure: &comptime_interpretor::Closure) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    let mix = |hash: &mut u64, bytes: &[u8]| {
        for &byte in bytes {
            *hash ^= u64::from(byte);
            *hash = hash.wrapping_mul(0x100000001b3);
        }
    };
    mix(&mut hash, &closure.parameters().len().to_le_bytes());
    let body = closure.body();
    mix(&mut hash, &body.source.start.to_le_bytes());
    mix(&mut hash, &body.source.end.to_le_bytes());
    mix(&mut hash, closure.ty().to_string().as_bytes());
    let capture_count = closure.captured_values().count();
    mix(&mut hash, &capture_count.to_le_bytes());
    hash
}

#[derive(Default)]
pub(super) struct Materialization {
    // Generator arguments can contain callbacks anywhere in their owned graph.
    generator: bool,
    type_scope: BTreeSet<DeclarationId>,
    // Deterministic DFS discovery indices retain owning identities across this
    // snapshot; no addresses or randomized hashes enter keys or caches.
    closure_registry: ClosureRegistry,
    closures: BTreeMap<usize, (n::LocalId, Term)>,
    active: BTreeSet<usize>,
    pub(super) bindings: Vec<n::Expr>,
}

impl Checker<'_, '_> {
    pub(in crate::program) fn materialize_local_constant(
        &mut self,
        value: Value,
        ty: Term,
        span: Span,
    ) -> Result<n::Expr, Error> {
        let type_scope = self.local_constant_type_scope(span)?;
        self.materialize_local_constant_in_scope(&value, ty, span, type_scope)
    }

    fn materialize_local_constant_in_scope(
        &mut self,
        value: &Value,
        ty: Term,
        span: Span,
        type_scope: BTreeSet<DeclarationId>,
    ) -> Result<n::Expr, Error> {
        let snapshot = Materialization {
            type_scope,
            ..Materialization::default()
        };
        self.materialize_snapshot(value, ty, span, snapshot)
    }

    fn materialize_snapshot(
        &mut self,
        value: &Value,
        ty: Term,
        span: Span,
        mut snapshot: Materialization,
    ) -> Result<n::Expr, Error> {
        let value = self.constant_expression(value, ty, span, 0, &mut snapshot)?;
        if snapshot.bindings.is_empty() {
            return Ok(value);
        }
        Ok(n::Expr {
            source: super::source(span),
            ty: value.ty.clone(),
            kind: K::Block {
                statements: snapshot.bindings,
                result: Some(Box::new(value)),
            },
        })
    }

    /// Materialize the final argument graph together, after annotation effects.
    /// One sharing table spans all values, including sibling callback inputs.
    pub(in crate::program) fn materialize_call_values(
        &mut self,
        values: Vec<(Value, Term)>,
        span: Span,
    ) -> Result<(Vec<n::Expr>, Vec<n::Expr>), Error> {
        let mut snapshot = Materialization {
            type_scope: self.local_constant_type_scope(span)?,
            ..Materialization::default()
        };
        let values = values
            .into_iter()
            .map(|(value, ty)| self.constant_expression(&value, ty, span, 0, &mut snapshot))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((snapshot.bindings, values))
    }

    pub(in crate::program) fn materialize_generator_data(
        &mut self,
        value: Value,
        ty: Term,
        span: Span,
    ) -> Result<n::Expr, Error> {
        let snapshot = Materialization {
            generator: true,
            type_scope: self.local_constant_type_scope(span)?,
            ..Materialization::default()
        };
        self.materialize_snapshot(&value, ty, span, snapshot)
    }

    pub(in crate::program) fn freeze_dependency_input(
        &mut self,
        source: &Expr<'_>,
        input: n::Expr,
        bindings: Vec<(n::LocalId, Term, Term)>,
    ) -> Result<(n::Expr, Term), Error> {
        let (value, ty) = self.required_normal_input(source, input, bindings)?;
        self.freeze_completed_dependency(value, ty, source.span)
    }

    pub(in crate::program) fn freeze_closure_snapshot(
        &mut self,
        value: &Value,
        ty: Term,
        span: Span,
    ) -> Result<(n::Expr, Term), Error> {
        let type_scope = self.local_constant_type_scope(span)?;
        self.validate_closure_snapshot(
            value,
            span,
            0,
            &mut ClosureRegistry::default(),
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
            &type_scope,
        )?;
        let expression =
            self.materialize_local_constant_in_scope(value, ty.clone(), span, type_scope.clone())?;
        let factory = self.generated_functions.fresh_identity(span)?;
        let (requirements, capabilities) = self.snapshot_contract_in_scope(&type_scope, span)?;
        self.generated_functions.publish(n::Function {
            interface: nir::program::FunctionDeclaration {
                source: super::source(span),
                declaration: factory,
                name: "<closure-snapshot>".into(),
                phase: n::FunctionPhase::Comptime,
                inline: false,
                pure: false,
                is_unsafe: false,
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(ty),
                },
                parameters: vec![],
                env_parameters: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                entry_snapshots: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                type_parameters: type_scope.iter().copied().collect(),
                requirements,
                capabilities,
                defaults: vec![],
            },
            body: expression.clone(),
            runtime_deliveries: Default::default(),
        });
        Ok((
            expression,
            Term::ClosureSnapshot {
                factory,
                arguments: type_scope
                    .into_iter()
                    .map(|declaration| Term::Rigid {
                        declaration,
                        sort: Sort::Type,
                    })
                    .collect(),
            },
        ))
    }

    /// Reuse a value already evaluated by a packet or ordinary input producer.
    /// In particular, never re-evaluate a selected field outside its packet.
    pub(in crate::program) fn freeze_completed_dependency(
        &mut self,
        value: Value,
        ty: Term,
        span: Span,
    ) -> Result<(n::Expr, Term), Error> {
        // A call-site dependency may retain the caller's Type telescope. It is
        // not an exported, closed module constant; use the same scoped boundary
        // as normal-form inputs, after required evaluation restores those slots.
        if matches!(value, Value::Type(_) | Value::Description(_)) {
            if ty != p(P::Type) {
                return Err(error(span, "Type dependency requires a Type domain"));
            }
            let identity = type_data::CompletedType::from_value(value, span)?.identity(span)?;
            let symbol = self.required_normal_term(Value::Type(identity), span)?;
            let kind = K::TypeValue(symbol.clone());
            return Ok((
                n::Expr {
                    source: super::source(span),
                    ty,
                    kind,
                },
                symbol,
            ));
        }
        if let Value::Closure(_) = &value {
            return self.freeze_closure_snapshot(&value, ty, span);
        }
        let symbol = self.required_normal_term(value.clone(), span)?;
        let mut snapshot = Materialization::default();
        let value = self.constant_expression(&value, ty, span, 0, &mut snapshot)?;
        if !snapshot.bindings.is_empty() {
            return Err(error(
                span,
                "dependent input graph materialization is not yet supported",
            ));
        }
        Ok((value, symbol))
    }

    fn charge_constant_type_copy(&mut self, ty: &Term, span: Span) -> Result<(), Error> {
        let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let before = fuel;
        let checked = nir::type_computations::charge_term(ty, &mut fuel);
        self.required_steps -= (before - fuel) as u64;
        checked.map_err(|cause| error(span, cause.to_string()))
    }

    fn collect_contract_in_scope(
        &mut self,
        type_scope: &BTreeSet<DeclarationId>,
        require_scope_mention: bool,
        include_local_context_traits: bool,
        span: Span,
    ) -> Result<(Vec<n::TypePredicate>, Vec<n::TraitRequirement>), Error> {
        fn term_in_scope(
            term: &Term,
            type_scope: &BTreeSet<DeclarationId>,
            required_steps: &mut u64,
            span: Span,
        ) -> Result<(bool, bool), Error> {
            let mut fuel = usize::try_from(*required_steps).unwrap_or(usize::MAX);
            let before = fuel;
            let charged = nir::type_computations::charge_term(term, &mut fuel);
            *required_steps -= (before - fuel) as u64;
            charged.map_err(|cause| error(span, cause.to_string()))?;
            let rigids = term
                .rigid_parameters()
                .map_err(|cause| error(span, cause.to_string()))?;
            let mut mentions = false;
            for (id, sort) in rigids {
                if sort != Sort::Type || !type_scope.contains(&id) {
                    return Ok((false, false));
                }
                mentions = true;
            }
            Ok((true, mentions))
        }
        fn req_in_scope(
            req: &n::TraitRequirement,
            type_scope: &BTreeSet<DeclarationId>,
            require_scope_mention: bool,
            required_steps: &mut u64,
            span: Span,
        ) -> Result<bool, Error> {
            let (in_scope, mut mentions) =
                term_in_scope(&req.subject, type_scope, required_steps, span)?;
            if !in_scope {
                return Ok(false);
            }
            for arg in &req.interface_arguments {
                let (arg_in_scope, arg_mentions) =
                    term_in_scope(arg, type_scope, required_steps, span)?;
                if !arg_in_scope {
                    return Ok(false);
                }
                mentions |= arg_mentions;
            }
            Ok(!require_scope_mention || mentions)
        }
        fn pred_in_scope(
            root: &n::TypePredicate,
            type_scope: &BTreeSet<DeclarationId>,
            require_scope_mention: bool,
            required_steps: &mut u64,
            span: Span,
        ) -> Result<bool, Error> {
            let mut pending = vec![root];
            let mut mentions = false;
            while let Some(pred) = pending.pop() {
                *required_steps = required_steps
                    .checked_sub(1)
                    .ok_or_else(|| error(span, "snapshot contract inspection budget exhausted"))?;
                match pred {
                    n::TypePredicate::Bool(_) => {}
                    n::TypePredicate::Equal(left, right) => {
                        let (left_ok, left_mentions) =
                            term_in_scope(left, type_scope, required_steps, span)?;
                        let (right_ok, right_mentions) =
                            term_in_scope(right, type_scope, required_steps, span)?;
                        if !left_ok || !right_ok {
                            return Ok(false);
                        }
                        mentions |= left_mentions || right_mentions;
                    }
                    n::TypePredicate::IntLe(left, right) => {
                        for id in [left.variable, right.variable].into_iter().flatten() {
                            let (ok, var_mentions) = term_in_scope(
                                &Term::Rigid {
                                    declaration: id,
                                    sort: Sort::ComptimeValue,
                                },
                                type_scope,
                                required_steps,
                                span,
                            )?;
                            if !ok {
                                return Ok(false);
                            }
                            mentions |= var_mentions;
                        }
                    }
                    n::TypePredicate::Kind(ty, _)
                    | n::TypePredicate::NotSized(ty)
                    | n::TypePredicate::InUniverse(ty, _)
                    | n::TypePredicate::Qualified(ty, _)
                    | n::TypePredicate::HasSlot { subject: ty, .. } => {
                        let (ty_ok, ty_mentions) =
                            term_in_scope(ty, type_scope, required_steps, span)?;
                        if !ty_ok {
                            return Ok(false);
                        }
                        mentions |= ty_mentions;
                    }
                    n::TypePredicate::HasField { subject, field } => {
                        let (s_ok, s_mentions) =
                            term_in_scope(subject, type_scope, required_steps, span)?;
                        let (f_ok, f_mentions) =
                            term_in_scope(field, type_scope, required_steps, span)?;
                        if !s_ok || !f_ok {
                            return Ok(false);
                        }
                        mentions |= s_mentions | f_mentions;
                    }
                    n::TypePredicate::Matches {
                        subject, pattern, ..
                    } => {
                        let (s_ok, s_mentions) =
                            term_in_scope(subject, type_scope, required_steps, span)?;
                        if !s_ok {
                            return Ok(false);
                        }
                        mentions |= s_mentions;
                        let mut pat_stack = vec![pattern];
                        while let Some(pat) = pat_stack.pop() {
                            *required_steps = required_steps.checked_sub(1).ok_or_else(|| {
                                error(span, "snapshot contract inspection budget exhausted")
                            })?;
                            match pat {
                                nir::MatchPattern::Wild | nir::MatchPattern::Head(_) => {}
                                nir::MatchPattern::Exact(term) => {
                                    let (ok, t_mentions) =
                                        term_in_scope(term, type_scope, required_steps, span)?;
                                    if !ok {
                                        return Ok(false);
                                    }
                                    mentions |= t_mentions;
                                }
                                nir::MatchPattern::Tuple(items) | nir::MatchPattern::Or(items) => {
                                    pat_stack.extend(items);
                                }
                            }
                        }
                    }
                    n::TypePredicate::Compatible { left, right, .. }
                    | n::TypePredicate::Subtype {
                        sub: left,
                        sup: right,
                    }
                    | n::TypePredicate::BvUnsignedLe { left, right, .. }
                    | n::TypePredicate::BvSignedLe { left, right, .. }
                    | n::TypePredicate::RowSubset { left, right, .. }
                    | n::TypePredicate::RowDisjoint { left, right, .. } => {
                        let (l_ok, l_mentions) =
                            term_in_scope(left, type_scope, required_steps, span)?;
                        let (r_ok, r_mentions) =
                            term_in_scope(right, type_scope, required_steps, span)?;
                        if !l_ok || !r_ok {
                            return Ok(false);
                        }
                        mentions |= l_mentions | r_mentions;
                    }
                    n::TypePredicate::HasHeadShape { subject, .. } => {
                        let (ok, m) = term_in_scope(subject, type_scope, required_steps, span)?;
                        if !ok {
                            return Ok(false);
                        }
                        mentions |= m;
                    }
                    n::TypePredicate::IntCongruent { term, .. } => {
                        if let Some(id) = term.variable {
                            let rigid = Term::Rigid {
                                declaration: id,
                                sort: Sort::ComptimeValue,
                            };
                            let (ok, m) =
                                term_in_scope(&rigid, type_scope, required_steps, span)?;
                            if !ok {
                                return Ok(false);
                            }
                            mentions |= m;
                        }
                    }
                    n::TypePredicate::RowContains { row, label, .. } => {
                        let (ok, m) = term_in_scope(row, type_scope, required_steps, span)?;
                        if !ok {
                            return Ok(false);
                        }
                        mentions |= m;
                        let mut label_terms = Vec::new();
                        label.collect_terms(&mut label_terms);
                        for term in label_terms {
                            let (ok, m) = term_in_scope(term, type_scope, required_steps, span)?;
                            if !ok {
                                return Ok(false);
                            }
                            mentions |= m;
                        }
                    }
                    n::TypePredicate::PredicateCall { arguments, .. } => {
                        for arg in arguments {
                            let (arg_ok, arg_mentions) =
                                term_in_scope(arg, type_scope, required_steps, span)?;
                            if !arg_ok {
                                return Ok(false);
                            }
                            mentions |= arg_mentions;
                        }
                    }
                    n::TypePredicate::Trait(req) => {
                        let (subject_ok, subject_mentions) =
                            term_in_scope(&req.subject, type_scope, required_steps, span)?;
                        if !subject_ok {
                            return Ok(false);
                        }
                        mentions |= subject_mentions;
                        for arg in &req.interface_arguments {
                            let (arg_ok, arg_mentions) =
                                term_in_scope(arg, type_scope, required_steps, span)?;
                            if !arg_ok {
                                return Ok(false);
                            }
                            mentions |= arg_mentions;
                        }
                    }
                    n::TypePredicate::Not(inner) => pending.push(inner),
                    n::TypePredicate::And(parts) | n::TypePredicate::Or(parts) => {
                        *required_steps = required_steps
                            .checked_sub(parts.len() as u64)
                            .ok_or_else(|| {
                                error(span, "snapshot contract inspection budget exhausted")
                            })?;
                        pending.extend(parts);
                    }
                }
            }
            Ok(!require_scope_mention || mentions)
        }

        let mut candidate_requirements = Vec::new();
        if let Some(owner) = self.signature_owner {
            for req in self.definition_requirements(owner) {
                if !candidate_requirements.contains(&req) {
                    candidate_requirements.push(req);
                }
            }
            if let Some(parent_reqs) = self
                .self_containers
                .get(&owner)
                .and_then(|parent| self.requirements.get(parent))
                .cloned()
            {
                for req in parent_reqs {
                    if !candidate_requirements.contains(&req) {
                        candidate_requirements.push(req);
                    }
                }
            }
        }
        let mut requirements = Vec::new();
        for req in candidate_requirements {
            if pred_in_scope(
                &req,
                type_scope,
                require_scope_mention,
                &mut self.required_steps,
                span,
            )? && !requirements.contains(&req)
            {
                requirements.push(req);
            }
        }

        let candidate_capabilities = if include_local_context_traits {
            self.capability_assumptions()
        } else {
            let mut caps = self.open_instance_capabilities.clone().unwrap_or_default();
            if let Some(owner) = self.signature_owner {
                for cap in self.binder_assumptions(owner) {
                    if !caps.contains(&cap) {
                        caps.push(cap);
                    }
                }
            }
            if let Some(implementation) = self.initializer_implementation() {
                for cap in &implementation.capabilities {
                    if !caps.contains(cap) {
                        caps.push(cap.clone());
                    }
                }
            }
            caps
        };
        let mut capabilities = Vec::new();
        for cap in candidate_capabilities {
            if req_in_scope(
                &cap,
                type_scope,
                require_scope_mention,
                &mut self.required_steps,
                span,
            )? && !capabilities.contains(&cap)
            {
                capabilities.push(cap);
            }
        }
        Ok((requirements, capabilities))
    }

    pub(in crate::program) fn snapshot_contract_in_scope(
        &mut self,
        type_scope: &BTreeSet<DeclarationId>,
        span: Span,
    ) -> Result<(Vec<n::TypePredicate>, Vec<n::TraitRequirement>), Error> {
        self.collect_contract_in_scope(type_scope, false, true, span)
    }

    pub(in crate::program) fn caller_signature_contract_in_scope(
        &mut self,
        type_scope: &BTreeSet<DeclarationId>,
        span: Span,
    ) -> Result<(Vec<n::TypePredicate>, Vec<n::TraitRequirement>), Error> {
        if type_scope.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        self.collect_contract_in_scope(type_scope, true, false, span)
    }

    pub(super) fn constant_expression(
        &mut self,
        value: &Value,
        ty: Term,
        span: Span,
        depth: usize,
        snapshot: &mut Materialization,
    ) -> Result<n::Expr, Error> {
        if depth >= 128 || self.required_steps == 0 {
            return Err(error(span, "constant materialization budget exhausted"));
        }
        self.required_steps -= 1;
        let kind = match value {
            Value::Code(_) => {
                return Err(error(
                    span,
                    "contextual code cannot be materialized as ordinary data",
                ));
            }
            Value::List { ty: actual, values } => {
                if actual != &ty {
                    return Err(error(span, "constant list identity mismatch"));
                }
                let element = self
                    .list_element_type(&ty)
                    .ok_or_else(|| error(span, "constant list requires bound meta.List"))?;
                self.required_steps = self
                    .required_steps
                    .checked_sub(values.len() as u64)
                    .ok_or_else(|| error(span, "constant list budget exhausted"))?;
                K::TypeList(
                    values
                        .into_iter()
                        .map(|value| {
                            let domain = self.copy_alias_type(element, span)?;
                            self.constant_expression(value, domain, span, depth + 1, snapshot)
                        })
                        .collect::<Result<_, _>>()?,
                )
            }
            Value::Optional { ty: actual, value } => {
                if actual != &ty {
                    return Err(error(span, "constant optional identity mismatch"));
                }
                let Term::Optional(payload) = &ty else {
                    return Err(error(span, "constant optional type missing"));
                };
                match value {
                    None => K::OptionalAbsent,
                    Some(value) => K::OptionalPresent(Box::new(self.constant_expression(
                        value,
                        (**payload).clone(),
                        span,
                        depth + 1,
                        snapshot,
                    )?)),
                }
            }
            Value::AbstractValue { .. } => {
                return Err(error(
                    span,
                    "abstract comptime value is not a completed constant",
                ));
            }
            Value::ErrorResult {
                ty: actual,
                error: branch,
                value,
            } => {
                if actual != &ty {
                    return Err(error(span, "constant error result identity mismatch"));
                }
                let Term::ErrorResult { errors, result } = &ty else {
                    return Err(error(span, "constant error result type missing"));
                };
                let (conversion, payload) = match branch {
                    None => (nir::error_results::Conversion::Success, result.as_ref()),
                    Some(index) => (
                        nir::error_results::Conversion::Failure,
                        errors
                            .get(*index)
                            .ok_or_else(|| error(span, "constant error result tag invalid"))?,
                    ),
                };
                K::ErrorConvert {
                    conversion,
                    value: Box::new(self.constant_expression(
                        value,
                        payload.clone(),
                        span,
                        depth + 1,
                        snapshot,
                    )?),
                }
            }
            Value::Newtype { ty: actual, value } => {
                if actual != &ty {
                    return Err(error(span, "constant newtype identity mismatch"));
                }
                self.ensure_nominal_type(&ty, span)?;
                let Term::Nominal {
                    declaration,
                    arguments,
                } = &ty
                else {
                    return Err(error(span, "newtype constant requires a nominal type"));
                };
                let definition = self
                    .newtypes
                    .get(declaration)
                    .ok_or_else(|| error(span, "missing newtype descriptor"))?;
                let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                let before = fuel;
                let representation = definition.representation_budgeted(arguments, &[], &mut fuel);
                self.required_steps -= (before - fuel) as u64;
                let representation = representation.map_err(|e| error(span, e.to_string()))?;
                K::NewtypeConvert(Box::new(self.constant_expression(
                    value,
                    representation,
                    span,
                    depth + 1,
                    snapshot,
                )?))
            }
            Value::TypeParameter(declaration)
                if ty == p(P::Type) && snapshot.type_scope.contains(declaration) =>
            {
                K::TypeValue(Term::Rigid {
                    declaration: *declaration,
                    sort: Sort::Type,
                })
            }
            Value::TypeParameter(_) => {
                return Err(error(
                    span,
                    "abstract type input cannot be exported as a completed constant",
                ));
            }
            Value::AnonymousRecord(values) => {
                let shape = self.structural_type(&ty, span)?;
                let Term::Record(types) = shape else {
                    return Err(error(
                        span,
                        "anonymous record constant requires a record type",
                    ));
                };
                if values.len() != types.len()
                    || values
                        .iter()
                        .zip(&types)
                        .any(|((name, _), (expected, _))| name != expected)
                {
                    return Err(error(
                        span,
                        "anonymous record constant fields disagree with its type",
                    ));
                }
                let fields = values
                    .into_iter()
                    .zip(types)
                    .map(|((_, value), (_, ty))| {
                        self.constant_expression(value, ty, span, depth + 1, snapshot)
                    })
                    .collect::<Result<_, _>>()?;
                K::AnonymousRecord { fields }
            }
            Value::Object(object) => {
                if ty != p(P::Object) {
                    return Err(error(span, "Object constant identity mismatch"));
                }
                let entries = object.entries();
                self.required_steps = self
                    .required_steps
                    .checked_sub(entries.len() as u64)
                    .ok_or_else(|| error(span, "constant materialization budget exhausted"))?;
                let mut names = Vec::with_capacity(entries.len());
                let mut fields = Vec::with_capacity(entries.len());
                for entry in entries {
                    let (name, value) = match entry {
                        comptime_interpretor::ObjectEntry::Value(value) => (None, value),
                        comptime_interpretor::ObjectEntry::Property { key, value } => {
                            self.required_steps = self
                                .required_steps
                                .checked_sub(key.len() as u64)
                                .ok_or_else(|| {
                                    error(span, "constant materialization budget exhausted")
                                })?;
                            (Some(key.clone()), value)
                        }
                    };
                    names.push(name);
                    self.charge_constant_type_copy(&value.ty, span)?;
                    fields.push(self.constant_expression(
                        &value.value,
                        value.ty.clone(),
                        span,
                        depth + 1,
                        snapshot,
                    )?);
                }
                K::Object { names, fields }
            }
            Value::Pointer(_) => {
                return Err(error(
                    span,
                    "storage pointer cannot be materialized as a constant",
                ));
            }
            Value::ComptimeReference(_) => {
                return Err(error(
                    span,
                    "active comptime value reference cannot be materialized as a constant",
                ));
            }
            Value::Storage(_) => {
                return Err(error(
                    span,
                    "runtime storage cannot be materialized as a constant",
                ));
            }
            Value::Type(value) => {
                if ty != p(P::Type) || value.sort() != Sort::Type {
                    return Err(error(
                        span,
                        "Type data requires a type identity in the Type domain",
                    ));
                }
                self.charge_constant_type_copy(value, span)?;
                value
                    .check_scope(&self.call_input_frames())
                    .map_err(|cause| error(span, cause.to_string()))?;
                K::TypeValue(value.clone())
            }
            Value::NormalForm { term, ty: actual } => {
                if actual.as_ref() != &ty {
                    return Err(error(span, "constant normal form identity mismatch"));
                }
                self.charge_constant_type_copy(actual, span)?;
                self.charge_constant_type_copy(term, span)?;
                let frames = self.call_input_frames();
                actual
                    .check_scope(&frames)
                    .map_err(|cause| error(span, cause.to_string()))?;
                term.check_scope(&frames)
                    .map_err(|cause| error(span, cause.to_string()))?;
                K::ComptimeValue(term.as_ref().clone())
            }
            Value::Description(description) => {
                if ty != p(P::Type) {
                    return Err(error(span, "type description requires the Type domain"));
                }
                if !self.refinements.contains(description) {
                    return Err(error(
                        span,
                        "type description belongs to another declaration world",
                    ));
                }
                K::Literal(n::Literal::Description(description.clone()))
            }
            Value::Unit => {
                if !matches!(ty, Term::Primitive(P::Void | P::Unit)) {
                    return Err(error(span, "unit value requires a unit domain"));
                }
                K::Unit
            }
            scalar @ (Value::Bool(_)
            | Value::Char(_)
            | Value::Symbol(_)
            | Value::String(_)
            | Value::SignedInteger(_)
            | Value::UnsignedInteger(_)
            | Value::Float16(_)
            | Value::BFloat16(_)
            | Value::Float32(_)
            | Value::Float64(_)
            | Value::Float(_)
            | Value::Integer(_)
            | Value::BitVec(_)) => {
                let mut budget = comptime_runtime::Budget {
                    steps: usize::try_from(self.required_steps).unwrap_or(usize::MAX),
                    max_limbs: 4096,
                };
                let before = budget.steps;
                let literal = scalar.freeze_literal(&mut budget);
                self.required_steps -= (before - budget.steps) as u64;
                let literal = literal
                    .map_err(|e| error(span, e.to_string()))?
                    .expect("scalar value representation");
                if !literal.has_primitive_type_in(&ty, self.target) {
                    return Err(error(
                        span,
                        "completed scalar disagrees with its declared domain",
                    ));
                }
                K::Literal(literal)
            }
            Value::Array { ty: actual, values } => {
                if actual != &ty {
                    return Err(error(span, "constant array type mismatch"));
                }
                let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                let before = fuel;
                nir::type_computations::charge_term(&ty, &mut fuel)
                    .map_err(|_| error(span, "constant array type budget exhausted"))?;
                self.required_steps -= (before - fuel) as u64;
                let Some((element_ty, expected_len)) = self.array_element_and_len(&ty) else {
                    return Err(error(span, "constant value has an invalid array type"));
                };
                if values.len() != expected_len {
                    return Err(error(span, "constant array length mismatch"));
                }
                K::Array(
                    values
                        .into_iter()
                        .map(|value| {
                            self.constant_expression(
                                value,
                                element_ty.clone(),
                                span,
                                depth + 1,
                                snapshot,
                            )
                        })
                        .collect::<Result<_, _>>()?,
                )
            }
            Value::Tuple(values) => {
                let shape = self.structural_type(&ty, span)?;
                let Term::Tuple(types) = shape else {
                    return Err(error(span, "constant tuple type mismatch"));
                };
                if values.len() != types.len() {
                    return Err(error(span, "constant tuple arity mismatch"));
                }
                K::Tuple(
                    values
                        .into_iter()
                        .zip(types)
                        .map(|(value, ty)| {
                            self.constant_expression(value, ty, span, depth + 1, snapshot)
                        })
                        .collect::<Result<_, _>>()?,
                )
            }
            Value::Record {
                arguments,
                declaration,
                fields,
            } => {
                if !matches!(&ty, Term::Nominal {declaration: expected, arguments: inputs}
                    if expected == declaration && inputs == arguments)
                {
                    return Err(error(span, "constant record identity mismatch"));
                }
                let definition = self
                    .structs
                    .get(&declaration)
                    .ok_or_else(|| error(span, "constant record descriptor is missing"))?;
                let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                let before = fuel;
                let types = nir::normal_forms::instantiate_value_fields(
                    &definition.type_parameters,
                    &definition.parameter_types,
                    &arguments,
                    definition.fields.iter().map(|(_, ty)| ty),
                    &mut fuel,
                );
                self.required_steps -= (before - fuel) as u64;
                let types = types.ok_or_else(|| {
                    error(
                        span,
                        "constant record layout is invalid or exceeds the materialization budget",
                    )
                })?;
                if fields.len() != types.len() {
                    return Err(error(span, "constant record field count mismatch"));
                }
                K::Record {
                    declaration: *declaration,
                    fields: fields
                        .into_iter()
                        .zip(types)
                        .map(|(value, ty)| {
                            self.constant_expression(value, ty, span, depth + 1, snapshot)
                        })
                        .collect::<Result<_, _>>()?,
                }
            }
            Value::Variant {
                arguments,
                declaration,
                index,
                fields,
            } => {
                if !matches!(&ty, Term::Nominal {declaration: expected, arguments: inputs}
                    if expected == declaration && inputs == arguments)
                {
                    return Err(error(span, "constant enum identity mismatch"));
                }
                let definition = self
                    .enums
                    .get(&declaration)
                    .ok_or_else(|| error(span, "constant enum descriptor is missing"))?;
                let variant = definition
                    .variants
                    .get(*index)
                    .ok_or_else(|| error(span, "constant enum variant is missing"))?;
                if fields.len() != variant.fields.len() {
                    return Err(error(span, "constant enum field count mismatch"));
                }
                let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                let before = fuel;
                let types = nir::normal_forms::instantiate_value_fields(
                    &definition.type_parameters,
                    &definition.parameter_types,
                    &arguments,
                    variant.fields.iter(),
                    &mut fuel,
                );
                self.required_steps -= (before - fuel) as u64;
                let types = types.ok_or_else(|| {
                    error(
                        span,
                        "constant enum layout is invalid or exceeds the materialization budget",
                    )
                })?;
                K::Variant {
                    declaration: *declaration,
                    index: *index,
                    fields: fields
                        .into_iter()
                        .zip(types)
                        .map(|(value, ty)| {
                            self.constant_expression(value, ty, span, depth + 1, snapshot)
                        })
                        .collect::<Result<_, _>>()?,
                }
            }
            Value::Function(declaration) => K::Function(*declaration),
            Value::IirCallable(_) | Value::FunctionInstance { .. } => {
                let (declaration, arguments) = value.declaration_instance().unwrap();
                for argument in arguments {
                    self.charge_constant_type_copy(argument, span)?;
                }
                K::FunctionInstance {
                    declaration,
                    arguments: arguments.to_vec(),
                }
            }
            Value::RuntimeTraitMethod(identity) => {
                return self.materialized_trait_method(identity, &ty, span);
            }
            Value::Closure(closure) => {
                let identity = snapshot.closure_registry.intern(closure);
                if let Some((binding, previous_type)) = snapshot.closures.get(&identity) {
                    if previous_type != &ty {
                        return Err(error(span, "shared constant closure type mismatch"));
                    }
                    return Ok(n::Expr {
                        source: source(span),
                        ty,
                        kind: K::Local(*binding),
                    });
                }
                if snapshot.generator && snapshot.active.is_empty() {
                    self.validate_closure_snapshot(
                        value,
                        span,
                        depth,
                        &mut ClosureRegistry::default(),
                        &mut BTreeSet::new(),
                        &mut BTreeSet::new(),
                        &snapshot.type_scope,
                    )?;
                }
                if !snapshot.active.insert(identity) {
                    return Err(error(
                        span,
                        "cyclic closure environment cannot be materialized as a constant",
                    ));
                }
                let types: &[Term] = match &ty {
                    Term::Closure { environment, .. } => environment,
                    _ if ty.is_comptime_callable() => &[],
                    _ => {
                        return Err(error(
                            span,
                            "constant closure has no comptime callable type",
                        ));
                    }
                };
                if types.len() != closure.captured_values().len() {
                    return Err(error(span, "constant closure environment shape mismatch"));
                }
                let mut captures = Vec::new();
                for ((binding, value), capture_type) in closure.captured_values().zip(types) {
                    // Only owned capture cells can be snapshotted. Pointers
                    // and free runtime storage remain invalid constants.
                    self.charge_constant_type_copy(capture_type, span)?;
                    let expression = if let Value::Storage(cell) = value {
                        let mut steps = self.required_steps;
                        let checked = cell.inspect_owned(&mut steps, 128, |value, steps| {
                            self.required_steps = *steps;
                            let result = self.constant_expression(
                                value,
                                capture_type.clone(),
                                span,
                                depth + 1,
                                snapshot,
                            );
                            *steps = self.required_steps;
                            result
                        });
                        self.required_steps = steps;
                        checked.map_err(|e| {
                            error(span, format!("constant capture snapshot failed: {e:?}"))
                        })??
                    } else {
                        self.constant_expression(
                            value,
                            capture_type.clone(),
                            span,
                            depth + 1,
                            snapshot,
                        )?
                    };
                    captures.push(n::Capture {
                        binding,
                        ty: capture_type.clone(),
                        value: Some(Box::new(expression)),
                    });
                }
                let index = self.next_temporary_binding;
                self.next_temporary_binding = index
                    .checked_add(1)
                    .ok_or_else(|| error(span, "constant closure binding space exhausted"))?;
                let binding = n::LocalId {
                    owner: u32::MAX,
                    index,
                };
                let value = n::Expr {
                    source: source(span),
                    ty: ty.clone(),
                    kind: K::Closure {
                        parameters: closure.parameters().to_vec(),
                        captures,
                        // The body is immutable, already elaborated and specialized.
                        body: closure.body().clone(),
                    },
                };
                snapshot.bindings.push(n::Expr {
                    source: source(span),
                    ty: p(P::Void),
                    kind: K::Let {
                        binding,
                        value: Box::new(value),
                    },
                });
                snapshot.active.remove(&identity);
                snapshot.closures.insert(identity, (binding, ty.clone()));
                K::Local(binding)
            }
        };
        Ok(n::Expr {
            source: source(span),
            ty,
            kind,
        })
    }
}
