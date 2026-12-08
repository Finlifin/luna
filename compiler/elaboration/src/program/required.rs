//! Preparation and invocation of required computations during type formation.
//! Open signature captures retain unavailable staged inputs explicitly. Completed
//! invocation uses ordinary NIR comptime semantics without unfolding type heads.
use super::*;
use comptime_executor::{Cache, Context, KeyProtocol, QueryId, Scope};
use comptime_interpretor::{Budget, Interpreter, Value};
use std::cell::RefCell;
use std::collections::VecDeque;

mod capture;
mod data;

pub(super) use data::{MemberSources, independent_member_data};

mod dependencies;
pub(super) mod inputs;
pub(super) mod prepared;
mod publication;
mod restore;
mod scope;
mod source_closure;
mod trait_world;

pub(super) use dependencies::{Dependency, Discovery, Member};
use prepared::PreparedRequired;

/// Required expression evaluation can prepare a distinct clause packet at the
/// same source node. Query identity includes the operation, not just its site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum RootKind {
    AssociatedType,
    Expression,
    CallableInputs,
}

#[derive(Clone)]
pub(super) struct CachedRequiredFunction {
    signature: Term,
    type_parameters: Vec<DeclarationId>,
    requirements: Vec<n::TypePredicate>,
    capabilities: Vec<n::TraitRequirement>,
    result_guarantees: Option<(DeclarationId, Vec<n::TypePredicate>)>,
    function: n::Function,
    pending_type_uses: Vec<(Option<OwnerId>, bool, OwnerId, FormationInputs, Span)>,
    discovered_references: Option<(Vec<Dependency>, u64)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) struct RequiredWorldEpoch {
    interfaces_ready: bool,
    structs_ver: u64,
    enums_ver: u64,
    newtypes_ver: u64,
    alias_contracts_ver: u64,
    statics_ver: u64,
    impls_ver: u64,
    traits_ptr: usize,
    observed_assoc_len: usize,
    formed_nullary_len: usize,
    refinements_len: usize,
    def_attrs_sig: (u8, usize, usize),
    member_attrs_len: (usize, usize),
    volatile_len: (usize, usize),
    layout_align_len: (usize, usize),
}

#[derive(Clone, Default)]
struct RequiredHashBuildHasher;

impl std::hash::BuildHasher for RequiredHashBuildHasher {
    type Hasher = RequiredHashWriter;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        RequiredHashWriter::new()
    }
}

#[derive(Clone, PartialEq, Eq)]
struct AlphaMemoKey {
    ops: Vec<u32>,
    terms: Vec<Term>,
    strings: Vec<String>,
    inputs: Vec<(u32, Term, Option<Term>)>,
    result_type: Term,
}

impl std::hash::Hash for AlphaMemoKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.ops.hash(state);
        self.terms.hash(state);
        self.strings.hash(state);
        self.inputs.hash(state);
        self.result_type.hash(state);
    }
}

#[derive(Clone)]
struct PreWorldMemoEntry {
    result: (Value, Term),
    steps_spent: u64,
}

#[derive(Default)]
pub(super) struct SharedPreWorldMemo {
    epoch: RequiredWorldEpoch,
    entries: std::collections::HashMap<AlphaMemoKey, PreWorldMemoEntry, RequiredHashBuildHasher>,
}

impl SharedPreWorldMemo {
    pub(super) fn from_local(local: &PreWorldPureMemo) -> Self {
        Self {
            epoch: local.epoch,
            entries: local.entries.clone(),
        }
    }

    pub(super) fn merge_into_local(&self, local: &mut PreWorldPureMemo) {
        if self.entries.is_empty() {
            return;
        }
        if local.epoch != self.epoch {
            local.entries.clear();
            local.epoch = self.epoch;
        }
        for (key, entry) in &self.entries {
            if local.entries.len() >= 16_384 {
                break;
            }
            local
                .entries
                .entry(key.clone())
                .or_insert_with(|| entry.clone());
        }
    }
}

#[derive(Default)]
pub(super) struct PreWorldPureMemo {
    epoch: RequiredWorldEpoch,
    entries: std::collections::HashMap<AlphaMemoKey, PreWorldMemoEntry, RequiredHashBuildHasher>,
    shared: Option<std::sync::Arc<std::sync::RwLock<SharedPreWorldMemo>>>,
}

impl PreWorldPureMemo {
    pub(super) fn with_shared(
        shared: std::sync::Arc<std::sync::RwLock<SharedPreWorldMemo>>,
    ) -> Self {
        Self {
            epoch: RequiredWorldEpoch::default(),
            entries: std::collections::HashMap::with_hasher(RequiredHashBuildHasher),
            shared: Some(shared),
        }
    }

    pub(super) fn clear_local(&mut self) {
        self.entries.clear();
    }

    fn get(&mut self, epoch: RequiredWorldEpoch, key: &AlphaMemoKey) -> Option<PreWorldMemoEntry> {
        if self.epoch == epoch
            && let Some(entry) = self.entries.get(key)
        {
            return Some(entry.clone());
        }
        if let Some(shared) = &self.shared
            && let Ok(guard) = shared.read()
            && guard.epoch == epoch
            && let Some(entry) = guard.entries.get(key)
        {
            let cloned = entry.clone();
            if self.epoch != epoch {
                self.entries.clear();
                self.epoch = epoch;
            }
            if self.entries.len() < 16_384 {
                self.entries.insert(key.clone(), cloned.clone());
            }
            return Some(cloned);
        }
        None
    }

    fn insert(
        &mut self,
        epoch: RequiredWorldEpoch,
        key: AlphaMemoKey,
        result: (Value, Term),
        steps_spent: u64,
        allow_shared: bool,
    ) {
        if self.epoch != epoch {
            self.entries.clear();
            self.epoch = epoch;
        }
        let entry = PreWorldMemoEntry {
            result,
            steps_spent,
        };
        if allow_shared
            && let Some(shared) = &self.shared
            && let Ok(mut guard) = shared.write()
        {
            if guard.epoch != epoch {
                guard.entries.clear();
                guard.epoch = epoch;
            }
            if guard.entries.len() < 32_768 {
                guard.entries.insert(key.clone(), entry.clone());
            }
        }
        if self.entries.len() < 16_384 {
            self.entries.insert(key, entry);
        }
    }
}

// Preparing code for the VM also checks unentered branches and callable bodies.
// Only carry entry evidence along edges reached before any preceding computation.
fn entry_call(mut expr: &Expr<'_>, steps: &mut u64) -> Result<Option<(hir::HirId, Span)>, Error> {
    loop {
        *steps = steps
            .checked_sub(1)
            .ok_or_else(|| error(expr.span, "required entry observation budget exhausted"))?;
        expr = match expr.kind {
            H::Application(..) | H::ExtendedApplication(..) => {
                return Ok(Some((expr.hir_id, expr.span)));
            }
            H::Block(block) | H::UnsafeBlock(block) | H::ComptimeBlock(block) => {
                match block.stmts.first().or(block.expr) {
                    Some(first) => first,
                    None => return Ok(None),
                }
            }
            H::Let(decl) => match decl.init {
                Some(value) => value,
                None => return Ok(None),
            },
            H::If(condition, _, _)
            | H::Match(condition, _)
            | H::Binary(_, condition, _)
            | H::Unary(_, condition) => condition,
            _ => return Ok(None),
        };
    }
}

/// A prepared operation owns its selection world and live inputs. Its source
/// owner forms requested declarations in their original lexical environments.
pub(super) struct Invocation {
    prepared: PreparedRequired,
    values: Vec<(n::LocalId, Value)>,
    package: u64,
    identities: crate::definitions::DefinitionIdentities,
    span: Span,
}

pub(super) struct CompletedInvocation {
    result: (Value, Term),
    definitions: crate::definitions::PublishedDefinitions,
    local_defs: local_defs::PublishedLocalDefs,
    diagnostics: Vec<comptime_interpretor::EmittedDiagnostic>,
    span: Span,
}

impl Invocation {
    pub(super) fn execute(
        self,
        checker: &mut Checker<'_, '_>,
    ) -> Result<CompletedInvocation, Error> {
        let _t_exec = crate::timings::detail("inner.comptime_execute_total");
        let mut steps = std::mem::take(&mut checker.required_steps);
        let span = self.span;
        let owner = checker.member_sources.owner.clone();
        let supply_attributes = checker.attribute_demands.owns(
            &checker.definition_attributes,
            &self.prepared.world.package().definition_attributes,
        );
        let prepared = if checker.active_implicit_call_site.is_some() {
            self.prepared
        } else {
            match try_memoize_pure_invocation(
                self.prepared,
                &self.values,
                supply_attributes,
                &checker.protocols,
                &mut steps,
                span,
                self.package,
                &self.identities,
            )? {
                Ok((cached, definitions)) => {
                    checker.required_steps = steps;
                    return Ok(CompletedInvocation {
                        result: cached,
                        definitions,
                        local_defs: local_defs::PublishedLocalDefs::default(),
                        diagnostics: Vec::new(),
                        span: self.span,
                    });
                }
                Err(prepared) => prepared,
            }
        };
        let implicit_call_site = checker.active_implicit_call_site.clone();
        let _t_vm = crate::timings::detail("inner.comptime_vm_miss");
        let checker = std::cell::RefCell::new(checker);
        let source_failure = std::cell::Cell::new(None);
        let lookup = |implementation, member, remaining: &mut u64| {
            let mut checker = checker.borrow_mut();
            std::mem::swap(remaining, &mut checker.required_steps);
            let value = checker.required_member_data(implementation, member);
            std::mem::swap(remaining, &mut checker.required_steps);
            value.map_err(|failure| {
                let source = Some(failure.source);
                source_failure.set(Some(failure));
                comptime_interpretor::Error {
                    source,
                    kind: comptime_interpretor::ErrorKind::AssociatedSourceFailure,
                }
            })
        };
        let attributes = |target, known: &dyn Fn(DeclarationId) -> bool, remaining: &mut u64| {
            let mut checker = checker.borrow_mut();
            std::mem::swap(remaining, &mut checker.required_steps);
            let result = checker
                .demand_definition_attributes(target)
                .and_then(|value| {
                    let checker = &mut **checker;
                    checker.attribute_demands.layouts.deliver(
                        value,
                        known,
                        &mut checker.required_steps,
                        span,
                    )
                });
            std::mem::swap(remaining, &mut checker.required_steps);
            result.map_err(|failure| {
                let source = Some(failure.source);
                source_failure.set(Some(failure));
                comptime_interpretor::Error {
                    source,
                    kind: comptime_interpretor::ErrorKind::PendingDefinitionAttributes(target),
                }
            })
        };
        let local_def_preparer =
            |request: &comptime_interpretor::LocalDefBuildRequest,
             in_flight_nominals: &crate::definitions::PublishedDefinitions,
             in_flight_locals: &local_defs::PublishedLocalDefs,
             reserve_id: &dyn Fn(
                n::SourceRange,
            )
                -> Result<DeclarationId, comptime_interpretor::Error>,
             remaining: &mut u64| {
                let mut checker = checker.borrow_mut();
                std::mem::swap(remaining, &mut checker.required_steps);
                let result = checker.prepare_local_def_request(
                    request,
                    in_flight_nominals,
                    in_flight_locals,
                    reserve_id,
                );
                std::mem::swap(remaining, &mut checker.required_steps);
                result.map_err(|failure| {
                    let source = Some(failure.source);
                    source_failure.set(Some(failure));
                    comptime_interpretor::Error {
                        source,
                        kind: comptime_interpretor::ErrorKind::Type,
                    }
                })
            };
        let mut diagnostics = Vec::new();
        let result = prepared.invoke_publishing_collecting_diagnostics(
            self.values,
            &mut steps,
            span,
            self.package,
            self.identities,
            Some(data::Reader {
                owner: &owner,
                attributes: supply_attributes.then_some(&attributes),
                implicit_call_site: implicit_call_site.as_ref(),
                form: &lookup,
                local_defs: Some(&local_def_preparer),
            }),
            Some(&mut diagnostics),
        );
        checker.into_inner().required_steps = steps;
        if let Some(failure) = source_failure.take() {
            return Err(failure);
        }
        let (result, definitions, local_defs) = result?;
        Ok(CompletedInvocation {
            result,
            definitions,
            local_defs,
            diagnostics,
            span: self.span,
        })
    }
}

impl std::fmt::Display for Invocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(required-invocation (package {}) (source {}) (live-inputs",
            self.package,
            source(self.span)
        )?;
        for (binding, _) in &self.values {
            write!(f, " {binding}")?;
        }
        write!(f, ") {})", self.prepared)
    }
}

impl CompletedInvocation {
    /// Publish generated definitions in the receiving source world before the
    /// returned value or type can refer to them.
    pub(super) fn publish(self, checker: &mut Checker<'_, '_>) -> Result<(Value, Term), Error> {
        if checker.attribute_demands.tracks_publications() {
            checker.attribute_demands.layouts.charge_registration(
                &self.definitions,
                &mut checker.required_steps,
                self.span,
            )?;
        }
        if !self.definitions.structs.is_empty()
            || !self.definitions.enums.is_empty()
            || !self.definitions.newtypes.is_empty()
        {
            publication::Receiver {
                context: &mut checker.context,
                declared_nominals: &mut checker.declared_theory,
                structs: &mut checker.structs,
                enums: &mut checker.enums,
                newtypes: &mut checker.newtypes,
                implementation_index: &mut checker.implementation_index,
            }
            .register(&self.definitions, &mut checker.required_steps, self.span)?;
            checker.inherent_index.set_nominal_layouts(
                checker.structs.values_snapshot(),
                checker.enums.values_snapshot(),
                checker.newtypes.values_snapshot(),
            );
        }
        if !self.local_defs.is_empty() {
            for function in self.local_defs.functions {
                if checker
                    .generated_functions
                    .body(function.declaration)
                    .is_none()
                {
                    checker.generated_functions.publish(function);
                }
            }
            for (decl, owner) in self.local_defs.method_templates {
                checker.published_local_method_templates.insert(decl, owner);
            }
            for implementation in self.local_defs.implementations {
                checker.register_single_local_implementation(&implementation, self.span)?;
                checker.published_local_implementations.push(implementation);
            }
        }
        if checker.attribute_demands.tracks_publications() {
            checker
                .attribute_demands
                .layouts
                .register(&self.definitions);
        }
        for diagnostic in self.diagnostics {
            let message = if diagnostic.level == 2 {
                format!("note: {}", diagnostic.message)
            } else {
                diagnostic.message
            };
            checker.warnings.push(Warning {
                code: None,
                source: diagnostic.source,
                message,
            });
        }
        Ok(self.result)
    }
}

impl Checker<'_, '_> {
    // A comptime parameter may acquire a Type domain from an explicit type
    // equality in this declaration. Only already available type binders and
    // positive equality conjuncts participate; program predicates never do.
    pub(super) fn signature_parameter_domain(
        &mut self,
        owner: OwnerId,
        ty: Term,
        clauses: &[hir::clause::ClauseConstraint<'_>],
        span: Span,
    ) -> Result<Term, Error> {
        if ty == p(P::Type) {
            return Ok(ty);
        }
        fn collect<'h>(
            value: &Expr<'h>,
            out: &mut Vec<Expr<'h>>,
            depth: usize,
        ) -> Result<(), Error> {
            if depth >= 128 {
                return Err(error(
                    value.span,
                    "signature domain constraint depth exhausted",
                ));
            }
            match value.kind {
                H::Binary(BinOp::And, a, b) => {
                    collect(a, out, depth + 1)?;
                    collect(b, out, depth + 1)?;
                }
                H::Binary(BinOp::Eq, _, _) => out.push(value.clone()),
                _ => {}
            }
            Ok(())
        }
        let mut atoms = Vec::new();
        for clause in clauses {
            if let hir::clause::ClauseConstraintKind::Requires(value) = clause.kind {
                collect(value, &mut atoms, 0)?;
            }
        }
        let mut context = self.context.theory_in_scope(self.call_input_frames());
        for atom in atoms {
            self.required_steps = self
                .required_steps
                .checked_sub(1)
                .ok_or_else(|| error(span, "signature domain constraint budget exhausted"))?;
            let inputs = self.source_expression_inputs(owner, &atom)?;
            if !inputs
                .locals
                .iter()
                .all(|id| self.input_facts.type_identity(id).is_some())
                || self.program_requirement(&atom)?
            {
                continue;
            }
            context.assume(crate::ptc::Formula::from_predicate(
                &self.type_predicate(&atom)?,
            ));
        }
        if matches!(
            context.prove(
                crate::ptc::Formula::equal(ty.clone(), p(P::Type)),
                crate::ptc::Budget::default()
            ),
            crate::ptc::Outcome::Entailed(_)
        ) {
            Ok(p(P::Type))
        } else {
            Ok(ty)
        }
    }

    fn contract_parameter_is_type(&self, value: &Expr<'_>) -> bool {
        match value.kind {
            H::ResolvedFnParam(_, id) | H::ResolvedLocal(_, id) => {
                self.input_facts.type_identity(&local(id)).is_some()
            }
            H::ResolvedClauseParam(_, id) => self
                .trait_input_domain(DeclarationId {
                    package: semantic_package(&self.package_identities, id.pkg),
                    local: id.index,
                })
                .is_none_or(|domain| domain == p(P::Type)),
            _ => false,
        }
    }

    fn contract_parameter_is_ptc_integer(&self, value: &Expr<'_>) -> bool {
        match value.kind {
            H::ResolvedClauseParam(_, id) => {
                self.trait_input_domain(DeclarationId {
                    package: semantic_package(&self.package_identities, id.pkg),
                    local: id.index,
                }) == Some(p(P::Integer))
            }
            _ => false,
        }
    }

    fn contract_parameter_is_ptc_symbol(&self, value: &Expr<'_>) -> bool {
        match value.kind {
            H::ResolvedFnParam(_, id) | H::ResolvedLocal(_, id) => {
                self.locals.get(&local(id)) == Some(&p(P::Symbol))
            }
            H::ResolvedClauseParam(_, id) => {
                self.trait_input_domain(DeclarationId {
                    package: semantic_package(&self.package_identities, id.pkg),
                    local: id.index,
                }) == Some(p(P::Symbol))
            }
            _ => false,
        }
    }

    pub(super) fn program_requirement(&mut self, value: &Expr<'_>) -> Result<bool, Error> {
        // Program predicates need not mention an ordinary parameter: a
        // completed associated Boolean can be the whole condition. Classify
        // before elaborating; a failed type proof must never trigger fallback
        // interpretation under a different meaning.
        fn classify(
            checker: &mut Checker<'_, '_>,
            value: &Expr<'_>,
            depth: usize,
        ) -> Result<bool, Error> {
            if depth >= 128 {
                return Err(error(
                    value.span,
                    "program precondition classification depth exhausted",
                ));
            }
            if checker.type_predicate_not_sized_call(value)?.is_some()
                || checker.type_predicate_kind_call(value)?.is_some()
                || checker.type_predicate_qualifier_call(value)?.is_some()
                || checker.type_predicate_eq_call(value)?.is_some()
                || checker.type_predicate_has_field_call(value)?.is_some()
                || matches!(value.kind, H::TraitBound(..))
            {
                return Ok(false);
            }
            match &value.kind {
                H::Unary(UnOp::Not, inner) => classify(checker, inner, depth + 1),
                H::Binary(BinOp::And | BinOp::Or | BinOp::Implies, left, right) => {
                    Ok(classify(checker, left, depth + 1)? || classify(checker, right, depth + 1)?)
                }
                _ if checker.ptc_integer_comparison(value).is_some() => {
                    mentions_value_parameter(value, 0, &|v| {
                        checker.contract_parameter_is_type(v)
                            || checker.contract_parameter_is_ptc_integer(v)
                            || checker.contract_parameter_is_ptc_symbol(v)
                    })
                }
                H::Binary(BinOp::Eq | BinOp::Ne, left, right)
                    if !matches!(left.kind, H::Lit(_))
                        && !matches!(right.kind, H::Lit(_))
                        && !checker
                            .contract_projection_domain(left)?
                            .is_some_and(|ty| ty != p(P::Type))
                        && !checker
                            .contract_projection_domain(right)?
                            .is_some_and(|ty| ty != p(P::Type)) =>
                {
                    mentions_value_parameter(value, 0, &|v| {
                        checker.contract_parameter_is_type(v)
                            || checker.contract_parameter_is_ptc_integer(v)
                            || checker.contract_parameter_is_ptc_symbol(v)
                    })
                }
                H::Lit(hir::Lit {
                    kind: hir::LitKind::Bool(_),
                    ..
                }) => Ok(false),
                _ => Ok(true),
            }
        }
        classify(self, value, 0)
    }

    pub(super) fn ensure_contract(&mut self, owner: OwnerId, span: Span) -> Result<(), Error> {
        if self.requirements.contains_key(&owner) {
            return Ok(());
        }
        if self.active_contracts.len() >= 64 || !self.active_contracts.insert(owner) {
            return Err(error(
                span,
                "cyclic or excessively deep declaration contract dependency",
            ));
        }
        let checked = self.in_declaration_scope(owner, |this| this.form_contract(owner, span));
        self.active_contracts.remove(&owner);
        checked
    }

    fn form_contract(&mut self, owner: OwnerId, span: Span) -> Result<(), Error> {
        self.checking_contract = true;
        let saved_pending = self.pending_type_uses.replace(Vec::new());
        let saved_capabilities = self.capabilities.get(&owner).cloned();
        // A required invocation can request this contract after a nested
        // signature check restored its caller's input environment. Rebuild
        // declaration inputs from checked domains, never from that caller.
        let domains = self
            .open_functions
            .get(&owner)
            .map(|definition| definition.input_domains())
            .or_else(|| {
                self.signatures
                    .get(&owner)
                    .or_else(|| self.interface_signatures.get(&owner))
                    .and_then(|signature| match signature.callable_signature() {
                        Term::Function { parameters, .. } => Some(
                            parameters
                                .iter()
                                .map(|p| (p.sort, Some(p.ty.clone())))
                                .collect(),
                        ),
                        _ => None,
                    })
            })
            .or_else(|| self.signature_domains.get(&owner).cloned());
        let mut contract_scope = Vec::new();
        if let Some(domains) = domains {
            if let ItemKind::Fn(sig, _)
            | ItemKind::Case(sig, _)
            | ItemKind::FnDeclaration(sig)
            | ItemKind::Effect(sig, _) = &self.package.item(owner).unwrap().kind
            {
                if !domains.is_empty() {
                    contract_scope.push(domains.iter().map(|(sort, _)| *sort).collect());
                }
                for (index, (parameter, (sort, domain))) in
                    sig.params.iter().zip(domains).enumerate()
                {
                    if let Some(domain) = domain {
                        let binding = local(parameter.hir_id);
                        self.input_facts
                            .parameters
                            .bind(binding, index, sort, &domain);
                        self.locals.insert(binding, domain);
                    }
                }
            }
        }
        let base = self.binder_context(owner);
        self.context = if contract_scope.is_empty() {
            base
        } else {
            let mut context = base.theory_in_scope(contract_scope);
            for assumption in base.assumptions() {
                context.assume(assumption.clone());
            }
            context
        };
        let result = (|| {
            let clauses = match &self.package.item(owner).unwrap().kind {
                ItemKind::Fn(sig, _)
                | ItemKind::Case(sig, _)
                | ItemKind::FnDeclaration(sig)
                | ItemKind::Effect(sig, _) => sig.clause_constraints,
                ItemKind::EffectGroup(group) => group.clause_constraints,
                ItemKind::TypeAlias(_, _, constraints) | ItemKind::Newtype(_, _, constraints) => {
                    *constraints
                }
                ItemKind::Struct(def) => def.clause_constraints,
                ItemKind::Enum(def) => def.clause_constraints,
                ItemKind::Impl(def) => def.clause_constraints,
                ItemKind::Deriver(def) => def.clause_constraints,
                ItemKind::Derive(req) => req.clause_constraints,
                ItemKind::Trait(def) => def.clause_constraints,
                ItemKind::Associated(def) => def.clause_constraints,
                // Lexical const initializers and explicit template-instance inputs
                // have no declaration clauses of their own. The selected
                // template contract is checked after preparing its inputs.
                ItemKind::Const(..)
                | ItemKind::Static(..)
                | ItemKind::TestTemplateInstance { .. } => &[],
                _ => return Err(error(span, "declaration does not have a type contract")),
            };
            let lexical_parent = matches!(
                self.package.item(owner).map(|item| &item.kind),
                Some(ItemKind::Fn(..) | ItemKind::FnDeclaration(..))
            )
            .then(|| self.package.lexical_parents.get(&owner).copied())
            .flatten();
            let mut requirements =
                if let Some(parent) = self.effect_parents.get(&owner).copied().or(lexical_parent) {
                    self.ensure_contract(parent, span)?;
                    if lexical_parent == Some(parent) {
                        self.requirements[&parent]
                            .iter()
                            .map(|requirement| {
                                map_requirement(
                                    requirement,
                                    &mut |ty| self.lift_lexical_type(parent, ty, span),
                                    span,
                                    0,
                                )
                            })
                            .collect::<Result<Vec<_>, _>>()?
                    } else {
                        self.requirements[&parent].clone()
                    }
                } else {
                    Vec::new()
                };
            // Admission uses the same prerequisite discipline as signatures.
            // Only positive type atoms may become declaration assumptions.
            let mut pending_capabilities = Vec::new();
            let mut assumed_constraints = BTreeSet::new();
            self.assume_ready_signature_constraints(
                owner,
                clauses,
                &BTreeSet::new(),
                &mut assumed_constraints,
            )?;
            for clause in clauses {
                if let hir::clause::ClauseConstraintKind::Requires(value) = &clause.kind {
                    if !self.program_requirement(value)? {
                        signature_capability_atoms(value, &mut pending_capabilities, 0)?;
                    }
                }
            }
            self.ready_signature_capabilities(owner, &mut pending_capabilities, true)?;
            let type_result_binding = match &self.package.item(owner).unwrap().kind {
                ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig)
                    if !sig.modifiers.is_normal_form_head =>
                {
                    sig.return_binding.and_then(|binding| {
                        let returns_type = match self.signatures.get(&owner) {
                            Some(signature) => matches!(
                                signature.callable_signature(),
                                Term::Function { result, .. } if **result == p(P::Type)
                            ),
                            None => match sig.return_ty {
                                Some(ret_ty) if !matches!(ret_ty.kind, H::Defer(_)) => {
                                    self.completed_type(ret_ty)
                                        .ok()
                                        .and_then(|ct| ct.identity(ret_ty.span).ok())
                                        == Some(p(P::Type))
                                }
                                _ => false,
                            },
                        };
                        returns_type.then_some((binding, sig.span))
                    })
                }
                _ => None,
            };
            let mut program_requirements = Vec::new();
            let mut postconditions = Vec::new();
            let mut decreases_clauses = Vec::new();
            let mut outcome_clause: Option<(hir::OutcomeExpr<'_>, Span)> = None;
            let mut result_binder: Option<(n::LocalId, DeclarationId)> = None;
            let mut result_guarantees = Vec::new();
            let clause_result = (|| -> Result<(), Error> {
                for clause in clauses {
                    if let hir::clause::ClauseConstraintKind::Ensures(value) = &clause.kind {
                        if matches!(&self.package.item(owner).unwrap().kind, ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig) if !sig.modifiers.is_normal_form_head)
                        {
                            if let Some((ret_hir, ret_span)) = type_result_binding {
                                let ret_local = local(ret_hir);
                                if result_binder.is_none() {
                                    let binder = self.fresh_type_binder(owner, ret_span)?;
                                    self.input_facts.types.insert(
                                        ret_local,
                                        Term::Rigid {
                                            declaration: binder.declaration,
                                            sort: binder.sort,
                                        },
                                    );
                                    self.input_facts.derived.insert(ret_local);
                                    self.locals.insert(ret_local, p(P::Type));
                                    result_binder = Some((ret_local, binder.declaration));
                                }
                                if !self.program_requirement(value)? {
                                    let predicate = self.type_predicate(value)?;
                                    result_guarantees.push(predicate);
                                    continue;
                                }
                            }
                            if let Some(label) = clause.label {
                                self.safety_contracts
                                    .predicate_labels
                                    .insert(source(value.span), label.name.as_str().to_string());
                            }
                            postconditions.push(*value);
                            continue;
                        }
                    }
                    if let hir::clause::ClauseConstraintKind::Decreases(value) = &clause.kind {
                        if !matches!(&self.package.item(owner).unwrap().kind, ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig) if !sig.modifiers.is_normal_form_head)
                        {
                            return Err(error(
                                clause.span,
                                "decreases clauses are only supported on functions",
                            ));
                        }
                        decreases_clauses.push(*value);
                        continue;
                    }
                    if let hir::clause::ClauseConstraintKind::Outcome(outcome) = &clause.kind {
                        if !matches!(&self.package.item(owner).unwrap().kind, ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig) if !sig.modifiers.is_normal_form_head)
                        {
                            return Err(error(
                                clause.span,
                                "outcomes clauses are only supported on functions",
                            ));
                        }
                        if outcome_clause.is_some() {
                            return Err(error(
                                clause.span,
                                "duplicate `outcomes` clause on the same function",
                            ));
                        }
                        if let Some(label) = clause.label {
                            self.safety_contracts
                                .predicate_labels
                                .insert(source(clause.span), label.name.as_str().to_string());
                        }
                        outcome_clause = Some((*outcome, clause.span));
                        continue;
                    }
                    let hir::clause::ClauseConstraintKind::Requires(value) = &clause.kind else {
                        return Err(error(
                            clause.span,
                            "program specification elaboration is not implemented",
                        ));
                    };
                    if self.program_requirement(value)? {
                        let item_kind = &self.package.item(owner).unwrap().kind;
                        if !matches!(
                            item_kind,
                            ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig)
                                if !sig.modifiers.is_normal_form_head
                        ) && !matches!(item_kind, ItemKind::Deriver(_))
                        {
                            return Err(error(
                                clause.span,
                                "program specifications are not handled by PTC; this declaration cannot yet carry program preconditions",
                            ));
                        }
                        if let Some(label) = clause.label {
                            self.safety_contracts
                                .predicate_labels
                                .insert(source(value.span), label.name.as_str().to_string());
                        }
                        program_requirements.push(*value);
                    } else {
                        self.positive_type_requirements(owner, value, &mut requirements, 0)?;
                    }
                }
                Ok(())
            })();
            if let Some((ret_local, binder_decl)) = result_binder {
                self.input_facts.types.remove(&ret_local);
                self.input_facts.derived.remove(&ret_local);
                self.locals.remove(&ret_local);
                if clause_result.is_ok() && !result_guarantees.is_empty() {
                    self.result_guarantees
                        .insert(owner, (binder_decl, result_guarantees));
                }
            }
            clause_result?;
            self.program_requirements
                .insert(owner, program_requirements);
            self.program_postconditions.insert(owner, postconditions);
            self.program_decreases.insert(owner, decreases_clauses);
            if let Some(oc) = outcome_clause {
                self.program_outcomes.insert(owner, oc);
            } else {
                self.program_outcomes.remove(&owner);
            }
            Ok(requirements)
        })();
        let uses = std::mem::replace(&mut self.pending_type_uses, saved_pending).unwrap();
        if result.is_err() {
            match saved_capabilities {
                Some(capabilities) => {
                    self.capabilities.insert(owner, capabilities);
                }
                None => {
                    self.capabilities.remove(&owner);
                }
            }
        }
        let requirements = result?;
        self.signature_type_uses.extend(uses.iter().cloned());
        self.contract_uses.insert(owner, uses);
        if let Some(def) =
            self.structs
                .get_mut(&declaration(self.package, &self.package_identities, owner))
        {
            def.requirements = requirements.clone();
            def.capabilities = self.capabilities.get(&owner).cloned().unwrap_or_default();
        }
        if let Some(def) =
            self.enums
                .get_mut(&declaration(self.package, &self.package_identities, owner))
        {
            def.requirements = requirements.clone();
            def.capabilities = self.capabilities.get(&owner).cloned().unwrap_or_default();
        }
        if let Some(def) =
            self.newtypes
                .get_mut(&declaration(self.package, &self.package_identities, owner))
        {
            def.requirements = requirements.clone();
            def.capabilities = self.capabilities.get(&owner).cloned().unwrap_or_default();
        }
        self.requirements.insert(owner, requirements);
        Ok(())
    }

    pub(super) fn prepare_parameter_capabilities(
        &mut self,
        owner: OwnerId,
        parameters: &[hir::clause::ClauseParam<'_>],
    ) -> Result<(), Error> {
        self.prepare_parameter_capabilities_prefix(owner, parameters, true)
    }

    pub(super) fn prepare_parameter_capabilities_prefix(
        &mut self,
        owner: OwnerId,
        parameters: &[hir::clause::ClauseParam<'_>],
        complete: bool,
    ) -> Result<(), Error> {
        let subjects = parameter_capability_subjects(parameters)?;
        let mut pending = Vec::new();
        for (subject, bound) in &subjects {
            let atom = Expr {
                kind: H::TraitBound(subject, bound),
                ..subject.clone()
            };
            let mut atoms = Vec::new();
            signature_capability_atoms(&atom, &mut atoms, 0)?;
            pending.extend(atoms.into_iter().map(|atom| (atom, false)));
        }
        let constraints = match &self.package.item(owner).unwrap().kind {
            ItemKind::TypeAlias(_, _, constraints) | ItemKind::Newtype(_, _, constraints) => {
                *constraints
            }
            ItemKind::Struct(def) => def.clause_constraints,
            ItemKind::Enum(def) => def.clause_constraints,
            ItemKind::Impl(def) => def.clause_constraints,
            ItemKind::Deriver(def) => def.clause_constraints,
            ItemKind::Derive(req) => req.clause_constraints,
            ItemKind::Trait(def) => def.clause_constraints,
            ItemKind::EffectGroup(group) => group.clause_constraints,
            _ => &[],
        };
        for constraint in constraints {
            if let hir::clause::ClauseConstraintKind::Requires(value) = &constraint.kind {
                let mut atoms = Vec::new();
                signature_capability_atoms(value, &mut atoms, 0)?;
                pending.extend(atoms.into_iter().map(|atom| (atom, true)));
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        self.ready_signature_capabilities_entries(owner, &mut pending, complete, true)
    }

    // Positive capability conjuncts share the existing trait evidence path.
    // Never extract an atom from beneath not/or: that would strengthen the
    // declaration or turn failure to select into negative evidence.
    /// Publish each ready positive bound once, keeping later inputs pending.
    pub(super) fn ready_signature_capabilities<'h>(
        &mut self,
        owner: OwnerId,
        pending: &mut Vec<Expr<'h>>,
        complete: bool,
    ) -> Result<(), Error> {
        // During signature construction clause domains are published as a
        // telescope prefix. Do not inspect bounds that read later inputs.
        let check_clauses = self.normal_input_prefixes.contains_key(&owner);
        self.ready_signature_capabilities_with_clauses(owner, pending, complete, check_clauses)
    }

    pub(super) fn ready_signature_capabilities_with_clauses<'h>(
        &mut self,
        owner: OwnerId,
        pending: &mut Vec<Expr<'h>>,
        complete: bool,
        check_clauses: bool,
    ) -> Result<(), Error> {
        let mut entries: Vec<(Expr<'h>, bool)> = std::mem::take(pending)
            .into_iter()
            .map(|e| (e, true))
            .collect();
        let result =
            self.ready_signature_capabilities_entries(owner, &mut entries, complete, check_clauses);
        *pending = entries.into_iter().map(|(e, _)| e).collect();
        result
    }

    pub(super) fn ready_signature_capabilities_entries<'h>(
        &mut self,
        owner: OwnerId,
        pending: &mut Vec<(Expr<'h>, bool)>,
        complete: bool,
        check_clauses: bool,
    ) -> Result<(), Error> {
        loop {
            let mut progress = false;
            let mut waiting = None;
            for (value, from_constraint) in std::mem::take(pending) {
                self.required_steps = self.required_steps.checked_sub(1).ok_or_else(|| {
                    error(
                        value.span,
                        "signature capability preparation budget exhausted",
                    )
                })?;
                let ready = if complete {
                    true
                } else {
                    let inputs = self.source_expression_inputs(owner, &value)?;
                    inputs
                        .locals
                        .iter()
                        .all(|id| self.input_facts.has_identity(id))
                        && inputs.declarations.iter().all(|id| {
                            !check_clauses
                                || self.type_clause_params(owner).iter().any(|parameter| {
                                    parameter.definition.is_some_and(|definition| {
                                        DeclarationId {
                                            package: semantic_package(
                                                &self.package_identities,
                                                definition.pkg,
                                            ),
                                            local: definition.index,
                                        } == *id
                                    }) && matches!(
                                        parameter.kind.unquoted(),
                                        hir::clause::ClauseParamKind::Type(_)
                                            | hir::clause::ClauseParamKind::TraitBound(..)
                                    )
                                })
                                || self.trait_input_domain(*id).is_some()
                        })
                };
                if !ready {
                    pending.push((value, from_constraint));
                    continue;
                }
                // A failed atom must not publish partial assumptions or uses.
                // Completed declaration caches remain reusable across retries.
                let capabilities = self.capabilities.get(&owner).cloned();
                let context = self.context.clone();
                let pending_len = self.pending_type_uses.as_ref().map(Vec::len);
                // This atom is still being formed. Constraint atoms cannot
                // demand the enclosing `requires` contract as a premise, while
                // clause parameter bounds may rely on prior telescope facts.
                let saved_checking =
                    from_constraint.then(|| std::mem::replace(&mut self.checking_contract, true));
                let checked = self.positive_type_requirements(owner, &value, &mut Vec::new(), 0);
                if let Some(saved) = saved_checking {
                    self.checking_contract = saved;
                }
                match checked {
                    Ok(()) => {
                        /*
                         * Unknown remains an error in the current world. Only
                         * newly established premises justify another attempt
                         * at the deferred atoms; a duplicate or a successfully
                         * parsed non-capability predicate supplies no progress.
                         */
                        progress |= self.capabilities.get(&owner).map_or(0, Vec::len)
                            > capabilities.as_ref().map_or(0, Vec::len);
                    }
                    Err(failure) => {
                        self.context = context;
                        match capabilities {
                            Some(capabilities) => {
                                self.capabilities.insert(owner, capabilities);
                            }
                            None => {
                                self.capabilities.remove(&owner);
                            }
                        }
                        if let (Some(uses), Some(len)) = (&mut self.pending_type_uses, pending_len)
                        {
                            uses.truncate(len);
                        }
                        if !failure.retry_after_capability_progress {
                            return Err(failure);
                        }
                        waiting.get_or_insert(failure);
                        pending.push((value, from_constraint));
                    }
                }
            }
            if pending.is_empty() {
                break;
            }
            if !progress {
                if complete {
                    if let Some(failure) = waiting {
                        return Err(failure);
                    }
                }
                break;
            }
        }
        Ok(())
    }

    fn positive_type_requirements(
        &mut self,
        owner: OwnerId,
        value: &Expr<'_>,
        requirements: &mut Vec<n::TypePredicate>,
        depth: usize,
    ) -> Result<(), Error> {
        if depth >= 128 {
            return Err(error(value.span, "type requirement depth exhausted"));
        }
        match value.kind {
            H::Binary(BinOp::And, left, right) => {
                self.positive_type_requirements(owner, left, requirements, depth + 1)?;
                self.positive_type_requirements(owner, right, requirements, depth + 1)
            }
            H::TraitBound(subject, bound) => {
                let subject = self.type_expr(subject)?;
                for interface in self.parent_interfaces_for(bound, &subject)? {
                    let requirement = n::TraitRequirement {
                        interface: interface.declaration,
                        interface_arguments: interface.arguments,
                        subject: subject.clone(),
                    };
                    let capabilities = self.capabilities.entry(owner).or_default();
                    if !capabilities.contains(&requirement) {
                        capabilities.push(requirement);
                    }
                }
                Ok(())
            }
            _ => {
                requirements.push(self.type_predicate(value)?);
                Ok(())
            }
        }
    }

    // The predicate consumer needs the proved Boolean view, while the binding
    // and function signature retain their original dependent type identities.
    pub(super) fn boolean_predicate(&mut self, value: &Expr<'_>) -> Result<n::Expr, Error> {
        let mut expression = self.expr(value, Some(&p(P::Bool)))?;
        if !is_never(&expression.ty) {
            self.require(&expression.ty, &p(P::Bool), value.span)?;
            expression.ty = p(P::Bool);
        }
        Ok(expression)
    }

    pub(super) fn program_predicate_shape(
        &mut self,
        expression: &n::Expr,
        calls: bool,
        span: Span,
    ) -> Result<bool, Error> {
        let before = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
        let mut fuel = before;
        let result = if calls {
            n::predicate_call_candidate(expression, &mut fuel)
        } else {
            n::checkable_predicate(expression, &mut fuel)
        };
        self.required_steps -= (before - fuel) as u64;
        result.map_err(|reason| error(span, reason.to_string()))
    }

    pub(super) fn program_preconditions(&mut self, owner: OwnerId) -> Result<Vec<n::Expr>, Error> {
        let values = self
            .program_requirements
            .get(&owner)
            .cloned()
            .unwrap_or_default();
        self.with_program_predicate(|this| {
            let mut result = Vec::new();
            for value in values {
                let expression = this.boolean_predicate(value)?;
                if !this.program_predicate_shape(&expression, false, value.span)?
                    && !(this.program_predicate_shape(&expression, true, value.span)?
                        && this.validate_spec_body(&expression, value.span).is_ok())
                {
                    return Err(error(
                        value.span,
                        "requires needs a supported effect-free program predicate",
                    ));
                }
                result.push(expression);
            }
            Ok(result)
        })
    }

    pub(super) fn program_decreases(&mut self, owner: OwnerId) -> Result<Vec<n::Expr>, Error> {
        let values = self
            .program_decreases
            .get(&owner)
            .cloned()
            .unwrap_or_default();
        self.with_program_predicate(|this| {
            let mut result = Vec::new();
            for value in values {
                let metric = this.integer_metric_expression(value)?;
                result.push(metric);
            }
            Ok(result)
        })
    }

    pub(super) fn integer_metric_expression(&mut self, value: &Expr<'_>) -> Result<n::Expr, Error> {
        let metric = self.expr(value, None)?;
        let is_integer = matches!(
            &metric.ty,
            Term::Primitive(primitive)
                if primitive.fixed_integer_layout().is_some()
                    || matches!(primitive, P::Usize | P::Isize | P::Integer)
        );
        if !is_integer {
            return Err(error(
                value.span,
                "decreases metric must be an integer expression",
            ));
        }
        let check = n::Expr {
            source: metric.source,
            ty: p(P::Bool),
            kind: K::ScalarGreaterEqual(Box::new(metric.clone()), Box::new(metric.clone())),
        };
        if !self.program_predicate_shape(&check, false, value.span)? {
            return Err(error(
                value.span,
                "decreases metric must be an effect-free integer expression",
            ));
        }
        Ok(metric)
    }

    pub(super) fn program_postconditions(
        &mut self,
        owner: OwnerId,
        binding: Option<n::LocalId>,
        ty: &Term,
    ) -> Result<(Vec<n::Expr>, Vec<n::EntrySnapshot>), Error> {
        self.program_postconditions_with_result(owner, binding.map(|binding| (binding, ty)))
    }

    /// Ordinary open definitions may not know their result Type. An absent
    /// binding supplies no result evidence, while predicates over known inputs
    /// can still be checked without inventing a placeholder Type.
    pub(super) fn program_postconditions_with_result(
        &mut self,
        owner: OwnerId,
        result: Option<(n::LocalId, &Term)>,
    ) -> Result<(Vec<n::Expr>, Vec<n::EntrySnapshot>), Error> {
        let values = self
            .program_postconditions
            .get(&owner)
            .cloned()
            .unwrap_or_default();
        self.program_postcondition_values(owner, result, values)
    }

    pub(super) fn program_postcondition_values(
        &mut self,
        owner: OwnerId,
        result: Option<(n::LocalId, &Term)>,
        values: Vec<&Expr<'_>>,
    ) -> Result<(Vec<n::Expr>, Vec<n::EntrySnapshot>), Error> {
        let result = result.map(|(binding, ty)| {
            let ty = if let Term::Computation { result, .. } = ty {
                result.as_ref()
            } else {
                ty
            };
            (binding, ty)
        });
        let old_scope = self.old_scope.replace(OldScope {
            owner,
            active: false,
            bindings: BTreeMap::new(),
        });
        let binding = result.map(|(binding, _)| binding);
        let previous = result.and_then(|(binding, ty)| self.locals.insert(binding, ty.clone()));
        let result: Result<Vec<n::Expr>, Error> = self.with_program_predicate(|this| {
            values
                .into_iter()
                .map(|value| {
                    let expr = this.boolean_predicate(value)?;
                    if !this.program_predicate_shape(&expr, false, value.span)?
                        && !(this.program_predicate_shape(&expr, true, value.span)?
                            && this.validate_spec_body(&expr, value.span).is_ok())
                    {
                        return Err(error(
                            value.span,
                            "ensures needs a supported effect-free program predicate",
                        ));
                    }
                    Ok(expr)
                })
                .collect()
        });
        if let Some(binding) = binding {
            if let Some(previous) = previous {
                self.locals.insert(binding, previous);
            } else {
                self.locals.remove(&binding);
            }
        }
        let scope = std::mem::replace(&mut self.old_scope, old_scope).unwrap();
        let snapshots = scope
            .bindings
            .into_iter()
            .map(|(parameter, binding)| {
                self.locals.remove(&binding);
                n::EntrySnapshot { parameter, binding }
            })
            .collect();
        result.map(|predicates| (predicates, snapshots))
    }

    pub(super) fn required_value(&mut self, expr: &Expr<'_>, target: P) -> Result<Value, Error> {
        self.required_expression(expr, Some(&p(target)))
    }

    pub(super) fn required_expression(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
    ) -> Result<Value, Error> {
        self.required_typed_expression(expr, expected)
            .map(|(value, _)| value)
    }

    pub(super) fn required_typed_expression(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
    ) -> Result<(Value, Term), Error> {
        if self.data_consumer_call(expr)?.is_some() {
            return self.required_data_consumer(expr, expected);
        }
        self.required_expression_with_inputs(expr, expected, None, Vec::new())
    }

    pub(super) fn required_normal_input(
        &mut self,
        source: &Expr<'_>,
        root: n::Expr,
        inputs: Vec<(n::LocalId, Term, Term)>,
    ) -> Result<(Value, Term), Error> {
        self.required_live_input(source, root, inputs, Vec::new())
    }
}

enum PreparedOrCached<C> {
    Cached((Value, Term), C),
    Prepared(PreparedRequired, Option<(AlphaMemoKey, RequiredWorldEpoch, u64)>, C),
}

impl Checker<'_, '_> {
    pub(super) fn required_world_epoch(&self) -> RequiredWorldEpoch {
        let def_attrs_sig = match &self.definition_attributes {
            n::DefinitionAttributes::Empty => (0, 0, 0),
            n::DefinitionAttributes::Pending(arc) => {
                (1, std::sync::Arc::as_ptr(arc) as usize, arc.len())
            }
            n::DefinitionAttributes::Frozen(arc) => {
                (2, std::sync::Arc::as_ptr(arc) as usize, arc.len())
            }
        };
        RequiredWorldEpoch {
            interfaces_ready: self.interfaces_ready,
            structs_ver: self.structs.version(),
            enums_ver: self.enums.version(),
            newtypes_ver: self.newtypes.version(),
            alias_contracts_ver: self.alias_contracts.version(),
            statics_ver: self.statics.version(),
            impls_ver: self.checked_implementations.version(),
            traits_ptr: std::sync::Arc::as_ptr(&self.checked_traits) as usize,
            observed_assoc_len: self.observed_associated_types.len(),
            formed_nullary_len: self.declared_theory.formed_nullary_nominals().len(),
            refinements_len: self.refinements.len(),
            def_attrs_sig,
            member_attrs_len: (
                self.member_attributes.struct_fields.len(),
                self.member_attributes.enum_variants.len(),
            ),
            volatile_len: (
                self.volatile_storage.declarations.len(),
                self.volatile_storage.fields.len(),
            ),
            layout_align_len: (
                self.layout_alignments.declarations.len(),
                self.layout_alignments.fields.len(),
            ),
        }
    }

    fn settle_required_type_uses(
        &mut self,
        pending_start: usize,
        signature_start: usize,
    ) -> Result<(), Error> {
        let pending_len = self.pending_type_uses.as_ref().map_or(0, Vec::len);
        let sig_len = self.signature_type_uses.len();
        if pending_len <= pending_start && sig_len <= signature_start {
            return Ok(());
        }
        let uses: Vec<_> = self
            .pending_type_uses
            .as_ref()
            .unwrap()[pending_start..]
            .iter()
            .cloned()
            .chain(self.signature_type_uses[signature_start..].iter().cloned())
            .collect();
        let saved_context = self.context.clone();
        let saved_owner = self.signature_owner;
        let checked = (|| {
            let mut queue = VecDeque::from(uses);
            let mut contracts = BTreeSet::new();
            let mut signature_cursor = self.signature_type_uses.len();
            while let Some((scope, assume_requirements, owner, arguments, span)) =
                queue.pop_front()
            {
                let staged_pending = scope.is_some_and(|scope| {
                    self.active_signatures.contains(&scope)
                        && self
                            .package
                            .item(scope)
                            .is_some_and(|item| match &item.kind {
                                ItemKind::Fn(sig, _)
                                | ItemKind::Case(sig, _)
                                | ItemKind::FnDeclaration(sig) => {
                                    let ready =
                                        self.signature_domains.get(&scope).map_or(0, Vec::len);
                                    sig.params
                                        .iter()
                                        .skip(ready)
                                        .any(|parameter| parameter.ty.is_comptime())
                                }
                                _ => false,
                            })
                });
                let premise_owner = if assume_requirements && !staged_pending {
                    scope
                } else {
                    None
                };
                for dependency in [Some(owner), premise_owner].into_iter().flatten() {
                    if !matches!(
                        self.package.item(dependency).map(|i| &i.kind),
                        Some(ItemKind::Const(..))
                    ) {
                        self.ensure_contract(dependency, span)?;
                        if contracts.insert(dependency) {
                            queue.extend(
                                self.contract_uses
                                    .get(&dependency)
                                    .into_iter()
                                    .flatten()
                                    .cloned(),
                            );
                        }
                    }
                }
                queue.extend(self.signature_type_uses[signature_cursor..].iter().cloned());
                signature_cursor = self.signature_type_uses.len();
                if !self.interfaces_ready
                    && premise_owner.is_none()
                    && self.capabilities.get(&owner).is_some_and(|c| !c.is_empty())
                {
                    return Err(error(
                        span,
                        "required comptime evaluation is waiting for the trait implementation world",
                    ));
                }
                self.signature_owner = scope;
                self.context = match scope {
                    Some(o) if premise_owner == Some(o) => self.definition_context(o),
                    Some(o) => self.binder_context(o),
                    None => self.nominal_context(),
                };
                self.check_formation_requirements(owner, &arguments, span)?;
                self.validate_bit_packed_type_application(owner, &arguments.terms, span)?;
            }
            Ok(())
        })();
        self.context = saved_context;
        self.signature_owner = saved_owner;
        checked
    }

    fn evaluate_required_with_pre_memo(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        checked: Option<n::Expr>,
        inputs: Vec<(n::LocalId, Term, Term)>,
        live: Vec<(n::LocalId, Term, Value)>,
    ) -> Result<(Value, Term), Error> {
        match self.prepare_required_root_or_cached(
            expr,
            RootKind::Expression,
            inputs,
            false,
            &live,
            true,
            |checker| {
                checked
                    .map(Ok)
                    .unwrap_or_else(|| checker.expr(expr, expected))
                    .map(|root| (root, ()))
            },
        )? {
            PreparedOrCached::Cached(result, ()) => Ok(result),
            PreparedOrCached::Prepared(prepared, pre_memo_candidate, ()) => {
                let (pure_and_closed, share_l2) = if pre_memo_candidate.is_some()
                    && prepared.scope.scoped_parameters.is_empty()
                    && prepared.scope.abstract_parameters.is_empty()
                    && prepared.scope.abstract_value_parameters.is_empty()
                    && prepared.scope.invocation_assumptions.is_empty()
                    && !self.attribute_demands.owns(
                        &self.definition_attributes,
                        &prepared.world.package().definition_attributes,
                    ) {
                    let pkg = prepared.world.package();
                    let pure = is_pure_cacheable_package(pkg, prepared.entry, false);
                    let no_gen = pure && is_pure_cacheable_package(pkg, prepared.entry, true);
                    (pure, no_gen)
                } else {
                    (false, false)
                };
                let selected_values = if live.is_empty() {
                    Vec::new()
                } else {
                    let selected: BTreeSet<_> = prepared
                        .inputs
                        .iter()
                        .map(|(binding, _, _)| *binding)
                        .collect();
                    live.into_iter()
                        .filter(|(binding, _, _)| selected.contains(binding))
                        .map(|(binding, _, value)| (binding, value))
                        .collect()
                };
                let completed = self
                    .required_invocation(prepared, selected_values, expr.hir_id.owner, expr.span)
                    .execute(self)?;
                let can_store = pure_and_closed
                    && completed.definitions.is_empty()
                    && completed.local_defs.is_empty()
                    && completed.diagnostics.is_empty()
                    && is_exportable_memo_result(&completed.result.0);
                let published = completed.publish(self)?;
                if can_store
                    && let Some((key, epoch, steps_before)) = pre_memo_candidate
                    && self.required_world_epoch() == epoch
                {
                    let steps_spent = steps_before.saturating_sub(self.required_steps);
                    self.pre_world_pure_memo
                        .insert(epoch, key, published.clone(), steps_spent, share_l2);
                }
                Ok(published)
            }
        }
    }

    fn required_expression_with_inputs(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        checked: Option<n::Expr>,
        inputs: Vec<(n::LocalId, Term, Term)>,
    ) -> Result<(Value, Term), Error> {
        self.evaluate_required_with_pre_memo(expr, expected, checked, inputs, Vec::new())
    }

    pub(super) fn invoke_required_publishing(
        &mut self,
        prepared: PreparedRequired,
        values: Vec<(n::LocalId, Value)>,
        owner: OwnerId,
        span: Span,
    ) -> Result<(Value, Term), Error> {
        self.required_invocation(prepared, values, owner, span)
            .execute(self)?
            .publish(self)
    }

    pub(super) fn required_invocation(
        &self,
        prepared: PreparedRequired,
        values: Vec<(n::LocalId, Value)>,
        owner: OwnerId,
        span: Span,
    ) -> Invocation {
        Invocation {
            prepared,
            values,
            package: declaration(self.package, &self.package_identities, owner).package,
            identities: self.definition_identities.clone(),
            span,
        }
    }

    pub(super) fn prepare_required_expression(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        checked: Option<n::Expr>,
        inputs: Vec<(n::LocalId, Term, Term)>,
        defer_inputs: bool,
    ) -> Result<PreparedRequired, Error> {
        self.prepare_required_expression_with_live_inputs(
            expr,
            expected,
            checked,
            inputs,
            defer_inputs,
            &[],
        )
    }

    /// Complete an already checked source computation with invocation-local
    /// graph inputs. Preparation captures domains and dependencies, never values.
    pub(super) fn required_live_input(
        &mut self,
        source: &Expr<'_>,
        root: n::Expr,
        inputs: Vec<(n::LocalId, Term, Term)>,
        live: Vec<(n::LocalId, Term, Value)>,
    ) -> Result<(Value, Term), Error> {
        self.evaluate_required_with_pre_memo(source, None, Some(root), inputs, live)
    }

    pub(super) fn required_expression_with_live_inputs(
        &mut self,
        source: &Expr<'_>,
        expected: Option<&Term>,
        live: Vec<(n::LocalId, Term, Value)>,
    ) -> Result<(Value, Term), Error> {
        self.evaluate_required_with_pre_memo(source, expected, None, Vec::new(), live)
    }

    pub(super) fn invoke_required_with_live_inputs(
        &mut self,
        prepared: PreparedRequired,
        live: Vec<(n::LocalId, Term, Value)>,
        source: &Expr<'_>,
    ) -> Result<(Value, Term), Error> {
        if live.is_empty() {
            return self.invoke_required_publishing(
                prepared,
                Vec::new(),
                source.hir_id.owner,
                source.span,
            );
        }
        let selected: BTreeSet<_> = prepared
            .inputs
            .iter()
            .map(|(binding, _, _)| *binding)
            .collect();
        self.invoke_required_publishing(
            prepared,
            live.into_iter()
                .filter(|(binding, _, _)| selected.contains(binding))
                .map(|(binding, _, value)| (binding, value))
                .collect(),
            source.hir_id.owner,
            source.span,
        )
    }

    pub(super) fn prepare_required_expression_with_live_inputs(
        &mut self,
        expr: &Expr<'_>,
        expected: Option<&Term>,
        checked: Option<n::Expr>,
        inputs: Vec<(n::LocalId, Term, Term)>,
        defer_inputs: bool,
        live: &[(n::LocalId, Term, Value)],
    ) -> Result<PreparedRequired, Error> {
        self.prepare_required_root_with_live_inputs(
            expr,
            RootKind::Expression,
            inputs,
            defer_inputs,
            live,
            |checker| {
                checked
                    .map(Ok)
                    .unwrap_or_else(|| checker.expr(expr, expected))
                    .map(|root| (root, ()))
            },
        )
        .map(|(prepared, ())| prepared)
    }

    /// Construct a required root inside the same isolated checking context as
    /// source expressions. Callers must not precheck staged producers in the
    /// runtime caller's return, loop, or capture context.
    /// The consumer travels with the checked root until its world is prepared.
    /// It belongs to the caller and does not enter the frozen invocation world.
    pub(super) fn prepare_required_root_with_live_inputs<C>(
        &mut self,
        expr: &Expr<'_>,
        kind: RootKind,
        inputs: Vec<(n::LocalId, Term, Term)>,
        defer_inputs: bool,
        live: &[(n::LocalId, Term, Value)],
        build: impl FnOnce(&mut Self) -> Result<(n::Expr, C), Error>,
    ) -> Result<(PreparedRequired, C), Error> {
        match self.prepare_required_root_or_cached(
            expr,
            kind,
            inputs,
            defer_inputs,
            live,
            false,
            build,
        )? {
            PreparedOrCached::Prepared(prepared, _, consumer) => Ok((prepared, consumer)),
            PreparedOrCached::Cached(..) => unreachable!("pre-memo disabled"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_required_root_or_cached<C>(
        &mut self,
        expr: &Expr<'_>,
        kind: RootKind,
        inputs: Vec<(n::LocalId, Term, Term)>,
        defer_inputs: bool,
        live: &[(n::LocalId, Term, Value)],
        allow_pre_memo: bool,
        build: impl FnOnce(&mut Self) -> Result<(n::Expr, C), Error>,
    ) -> Result<PreparedOrCached<C>, Error> {
        let _t_req = crate::timings::detail("inner.prepare_required_root");
        let mut supplied: BTreeSet<_> = inputs.iter().map(|(binding, _, _)| *binding).collect();
        for (binding, _, _) in live {
            if !supplied.insert(*binding) {
                return Err(error(expr.span, "duplicate required comptime input"));
            }
        }
        let entry = if kind == RootKind::AssociatedType {
            None
        } else {
            entry_call(expr, &mut self.required_steps)?
        };
        let query = (local(expr.hir_id), kind);
        if self.active_required.len() >= 32 || !self.active_required.insert(query) {
            return Err(error(
                expr.span,
                "cyclic or excessively deep required comptime dependency",
            ));
        }
        let saved_entry = std::mem::replace(&mut self.required_entry_call, entry);
        let saved_control = std::mem::take(&mut self.control);
        let saved_captures = std::mem::take(&mut self.captures);
        let saved_code = std::mem::replace(&mut self.in_code_body, false);
        let saved_unsafe = std::mem::replace(&mut self.unsafe_depth, 0);
        let saved_mode = std::mem::replace(&mut self.in_required_comptime, true);
        let saved_numeric = std::mem::replace(&mut self.numeric_defaults, true);
        let saved_pending = self.pending_type_uses.replace(Vec::new());
        let signature_start = self.signature_type_uses.len();
        let saved_value_locals = self.locals.clone();
        let saved_value_bindings = self.normal_default_bindings.clone();
        let saved_input_scope = self.input_facts.supplied.clone();
        let saved_input_immutable = self.immutable.clone();
        let result = (|| {
            let mut inputs = inputs;
            // Nested checks may use supplied input evidence from this region,
            // while pending defaults and live storage remain unavailable.
            self.input_facts.supplied = self.input_facts.supplied.child(
                &inputs,
                live,
                &mut self.required_steps,
                expr.span,
            )?;
            let mut abstract_value_parameters = Vec::new();
            let visible = self.visible_comptime_parameters(expr.span)?;
            for id in visible {
                let Some(domain) = self.trait_input_domain(id) else {
                    continue;
                };
                if Sort::of_comptime_domain(&domain) == Sort::Runtime {
                    if self.alias_substitution.get(&id).is_none() {
                        let domain = self.substituted_trait_domain(&domain, expr.span)?;
                        abstract_value_parameters.push((id, domain));
                    }
                    continue;
                }
                if Sort::of_comptime_domain(&domain) != Sort::ComptimeValue {
                    continue;
                }
                // Generator clauses already have local identities. Reuse the
                // live binding when capturing an invocation instead of
                // treating its presence as evidence that a value was supplied.
                // Other prepared defaults may still be pending and must not
                // acquire an invented abstract value here.
                let existing = self
                    .normal_default_bindings
                    .get(&id)
                    .map(|(binding, _)| *binding);
                if let Some(binding) = existing {
                    if !self.generator_data.contains_key(&binding)
                        || !self.locals.contains_key(&binding)
                        || supplied.contains(&binding)
                    {
                        continue;
                    }
                }
                let domain = self.substituted_trait_domain(&domain, expr.span)?;
                let value = self
                    .alias_substitution
                    .get(&id)
                    .cloned()
                    .unwrap_or(Term::Rigid {
                        declaration: id,
                        sort: Sort::ComptimeValue,
                    });
                let binding = match existing {
                    Some(binding) => binding,
                    None => self.spread_binding(expr.span)?,
                };
                self.locals.insert(binding, domain.clone());
                self.immutable.insert(binding);
                self.normal_default_bindings
                    .insert(id, (binding, domain.clone()));
                if value
                    == (Term::Rigid {
                        declaration: id,
                        sort: Sort::ComptimeValue,
                    })
                {
                    abstract_value_parameters.push((id, domain.clone()));
                }
                // Publish the completed prefix before forming the next domain.
                self.input_facts.supplied.supply(
                    binding,
                    &domain,
                    &value,
                    &mut self.required_steps,
                    expr.span,
                )?;
                supplied.insert(binding);
                inputs.push((binding, domain, value));
            }
            let (mut root, consumer) = {
                let _t = crate::timings::detail("req.1_build_root");
                build(self).map_err(|mut e| {
                    if e.message == "local binding is unavailable in this scope" {
                        e.message =
                            "required comptime input is not yet available in this definition".into();
                    }
                    e
                })?
            };
            if let Some((parameters, arguments)) = self.initializer_substitution() {
                // The selected initializer specializes its entire invocation
                // frame, including lexical value captures. Substituting only
                // the body leaves those inputs abstract or in the wrong domain.
                let domains = parameters
                    .iter()
                    .map(|id| self.trait_input_domain(*id).unwrap_or_else(|| p(P::Type)))
                    .collect::<Vec<_>>();
                let mut fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
                let before = fuel;
                let specialized = (|| {
                    let substitution = nir::DeclarationSubstitution::bounded(
                        parameters,
                        &domains,
                        arguments,
                        &[],
                        &mut fuel,
                    )
                    .map_err(|e| error(expr.span, e.to_string()))?;
                    root = substitution
                        .instantiate_expression_bounded(&root, &mut fuel)
                        .map_err(|e| error(expr.span, e.to_string()))?;
                    for (_, domain, value) in &mut inputs {
                        *domain = substitution
                            .instantiate_bounded(domain, &mut fuel)
                            .map_err(|e| error(expr.span, e.to_string()))?;
                        *value = substitution
                            .instantiate_bounded(value, &mut fuel)
                            .map_err(|e| error(expr.span, e.to_string()))?;
                    }
                    for (_, domain) in &mut abstract_value_parameters {
                        *domain = substitution
                            .instantiate_bounded(domain, &mut fuel)
                            .map_err(|e| error(expr.span, e.to_string()))?;
                    }
                    Ok::<_, Error>(())
                })();
                self.required_steps -= (before - fuel) as u64;
                specialized?;
            }
            let result_type = root.ty.clone();
            // The root is structurally stable after initializer substitution.
            // Later staged-slot rebinding changes Bound terms to rigid identities,
            // not lexical LocalIds. These reads locate outer bindings. The entry
            // telescope below additionally closes over their dependent domains.
            let mut capture_fuel = usize::try_from(self.required_steps).unwrap_or(usize::MAX);
            let before = capture_fuel;
            let capture_body =
                nir::type_computations::CaptureBody::analyze(root, &mut capture_fuel);
            self.required_steps -= (before - capture_fuel) as u64;
            let mut root = capture_body.map_err(|message| error(expr.span, message))?;
            let free = root.reads();
            for input in &self.input_facts.specialized {
                if supplied.insert(input.0) {
                    inputs.push(input.clone());
                }
            }
            if !self.checking_code_generator
                && !self.generator_data.is_empty()
                && !self.input_facts.partial.is_empty()
            {
                for binding in free.iter().copied() {
                    if supplied.contains(&binding) {
                        continue;
                    }
                    let captured = self.with_observation_budget(expr.span, |this, budget| {
                        this.observed_generator_input(binding)
                            .map(|(domain, value)| {
                                Ok((
                                    nir::copy_budget::clone_term(domain, &mut budget.steps)?,
                                    nir::copy_budget::clone_term(value, &mut budget.steps)?,
                                ))
                            })
                            .transpose()
                    })?;
                    if let Some((domain, value)) = captured {
                        supplied.insert(binding);
                        inputs.push((binding, domain, value));
                    }
                }
            }
            // Retain only referenced outer inputs, including dependencies in
            // type annotations. This transports existing evidence; it does not
            // evaluate a producer to fill a missing capture.
            if !self.input_facts.supplied.is_empty() {
                for binding in free.iter().copied() {
                    if supplied.contains(&binding)
                        || !self.locals.contains_key(&binding)
                        || !self.immutable.contains(&binding)
                    {
                        continue;
                    }
                    if let Some((domain, Some(value))) = self.input_facts.supplied.lookup(
                        binding,
                        &mut self.required_steps,
                        expr.span,
                    )? {
                        let domain = inputs::copy(domain, &mut self.required_steps, expr.span)?;
                        let value = inputs::copy(value, &mut self.required_steps, expr.span)?;
                        supplied.insert(binding);
                        inputs.push((binding, domain, value));
                    }
                }
            }
            let mut scoped_parameters = Vec::new();
            let mut scoped_arguments = Vec::new();
            let input_frames = self.call_input_frames();
            let mut caller_mapping = None;
            // Reify the caller's staged slots for this invocation. Their
            // identities can occur in a type without computing their values.
            if let Some(owner) = self.default_input_owner.or(self.signature_owner)
                && !defer_inputs
                && let Some(frame) = input_frames.last()
                && (frame.iter().any(|sort| *sort != Sort::Runtime)
                    || self.input_facts.parameters.has_runtime_identities())
            {
                self.required_steps = self
                    .required_steps
                    .checked_sub(frame.len() as u64)
                    .ok_or_else(|| error(expr.span, "scoped input preparation budget exhausted"))?;
                let mut mapping = frame
                    .iter()
                    .enumerate()
                    .map(|(index, sort)| Term::Bound {
                        depth: 0,
                        index,
                        sort: *sort,
                    })
                    .collect::<Vec<_>>();
                let type_domain = p(P::Type);
                let owner = owner.def_id.raw();
                let bindings = n::LocalId { owner, index: 0 }..=n::LocalId {
                    owner,
                    index: u32::MAX,
                };
                let staged = self
                    .input_facts
                    .types
                    .range(bindings.clone())
                    .map(|(binding, symbol)| (binding, symbol, &type_domain))
                    .chain(
                        self.input_facts
                            .values
                            .range(bindings)
                            .map(|(binding, (symbol, domain))| (binding, symbol, domain)),
                    )
                    .chain(self.input_facts.parameters.identities().filter_map(
                        |(binding, (symbol, domain))| {
                            (binding.owner == owner
                                && !self.input_facts.types.contains_key(binding)
                                && !self.input_facts.values.contains_key(binding))
                            .then_some((binding, symbol, domain))
                        },
                    ))
                    .chain(self.input_facts.parameters.runtime_identities().filter_map(
                        |(binding, (symbol, domain))| {
                            (binding.owner == owner
                                && !self.input_facts.types.contains_key(binding)
                                && !self.input_facts.values.contains_key(binding))
                            .then_some((binding, symbol, domain))
                        },
                    ));
                for (binding, symbol, domain) in staged {
                    self.required_steps = self.required_steps.checked_sub(1).ok_or_else(|| {
                        error(expr.span, "scoped input preparation budget exhausted")
                    })?;
                    let Term::Bound {
                        depth: 0,
                        index,
                        sort,
                    } = symbol
                    else {
                        continue;
                    };
                    if frame.get(*index) != Some(sort) {
                        continue;
                    }
                    let local = u32::try_from(*index)
                        .ok()
                        .filter(|i| *i != u32::MAX)
                        .ok_or_else(|| error(expr.span, "too many scoped inputs"))?;
                    let declaration = DeclarationId {
                        package: u64::MAX,
                        local,
                    };
                    if matches!(mapping[*index], Term::Bound { .. }) {
                        mapping[*index] = Term::Rigid {
                            declaration,
                            sort: *sort,
                        };
                        scoped_parameters.push(nir::DeclarationParameter {
                            declaration,
                            sort: *sort,
                        });
                        scoped_arguments.push(symbol.clone());
                        if matches!(*sort, Sort::ComptimeValue | Sort::Runtime) {
                            abstract_value_parameters.push((
                                declaration,
                                inputs::copy(domain, &mut self.required_steps, expr.span)?,
                            ));
                        }
                    }
                    if free.contains(binding) && supplied.insert(*binding) {
                        inputs.push((
                            *binding,
                            inputs::copy(domain, &mut self.required_steps, expr.span)?,
                            mapping[*index].clone(),
                        ));
                    }
                }
                if !scoped_parameters.is_empty() {
                    let mut rebind = |ty: &Term| {
                        scope::rebind_input(ty, &mapping, &mut self.required_steps, expr.span)
                    };
                    root = root.rewrite_types(&mut rebind)?;
                    for (_, ty, value) in &mut inputs {
                        *ty = rebind(ty)?;
                        *value = rebind(value)?;
                    }
                    caller_mapping = Some(mapping);
                }
            }
            let capture = self.capture_required_entry(root, inputs, live, expr.span)?;
            let mut pre_memo_candidate = None;
            let mut settled_pending_cursor = 0usize;
            let mut settled_sig_cursor = signature_start;
            if allow_pre_memo
                && self.interfaces_ready
                && scoped_parameters.is_empty()
                && abstract_value_parameters.is_empty()
                && self.active_implicit_call_site.is_none()
                && self.initializer_implementation().is_none()
                && !self.attribute_demands.tracks_publications()
            {
                let cur_pending = self.pending_type_uses.as_ref().map_or(0, Vec::len);
                let cur_sig = self.signature_type_uses.len();
                if cur_pending > 0 || cur_sig > signature_start {
                    self.settle_required_type_uses(0, signature_start)?;
                    settled_pending_cursor = self.pending_type_uses.as_ref().map_or(0, Vec::len);
                    settled_sig_cursor = self.signature_type_uses.len();
                }
                if let Some(key) = build_alpha_memo_key(
                    &capture.function.body,
                    &capture.inputs,
                    |id| live.iter().find(|(b, _, _)| *b == id).map(|(_, _, v)| v),
                    &result_type,
                    None,
                ) {
                    let epoch = self.required_world_epoch();
                    if let Some(hit) = self.pre_world_pure_memo.get(epoch, &key)
                        && self.required_steps >= hit.steps_spent
                    {
                        self.required_steps -= hit.steps_spent;
                        let result = hit.result;
                        let _t = crate::timings::detail("memo.pre_world_hit");
                        return Ok(PreparedOrCached::Cached(result, consumer));
                    }
                    pre_memo_candidate = Some((key, epoch, self.required_steps));
                }
            }
            let mut observed = capture.observe(
                Discovery::Required(&self.implementation_index, &self.member_sources),
                &mut self.required_steps,
                expr.span,
            )?;
            let mut closure_roots = std::mem::take(&mut observed.code);
            let mut used_runtime_ids = BTreeSet::new();
            let mut extra_param_owners = BTreeSet::new();
            let include_context_owners = !self.interfaces_ready
                || !self.active_signatures.is_empty()
                || !self.lexical_input_domains.is_empty()
                || !self.nominal_input_prefixes.is_empty();
            let collect_rigids = !include_context_owners;
            for (_, ty, value) in &capture.inputs {
                collect_term_runtimes_and_rigids(
                    ty,
                    &mut used_runtime_ids,
                    collect_rigids,
                    &self.parameter_domain_owners,
                    &mut extra_param_owners,
                );
                if let Some(val) = value {
                    collect_term_runtimes_and_rigids(
                        val,
                        &mut used_runtime_ids,
                        collect_rigids,
                        &self.parameter_domain_owners,
                        &mut extra_param_owners,
                    );
                }
            }
            collect_term_runtimes_and_rigids(
                &capture.function.signature,
                &mut used_runtime_ids,
                collect_rigids,
                &self.parameter_domain_owners,
                &mut extra_param_owners,
            );
            let collect_expr_runtimes =
                |target_expr: &n::Expr,
                 ids: &mut BTreeSet<nir::RuntimeId>,
                 param_owners: &std::collections::HashMap<DeclarationId, OwnerId>,
                 owners: &mut BTreeSet<OwnerId>,
                 steps: &mut u64|
                 -> Result<(), Error> {
                    let before = usize::try_from(*steps).unwrap_or(usize::MAX);
                    let mut fuel = before;
                    let res = nir::visit::expression_checked(target_expr, &mut fuel, |sub, _| {
                        collect_term_runtimes_and_rigids(
                            &sub.ty,
                            ids,
                            collect_rigids,
                            param_owners,
                            owners,
                        );
                        match &sub.kind {
                            K::TypeValue(t) | K::ComptimeValue(t) | K::StagedValue(t) => {
                                collect_term_runtimes_and_rigids(
                                    t,
                                    ids,
                                    collect_rigids,
                                    param_owners,
                                    owners,
                                );
                            }
                            K::FunctionInstance { arguments, .. } => {
                                for arg in arguments {
                                    collect_term_runtimes_and_rigids(
                                        arg,
                                        ids,
                                        collect_rigids,
                                        param_owners,
                                        owners,
                                    );
                                }
                            }
                            K::TraitMethod {
                                interface_arguments,
                                subject,
                                method_arguments,
                                ..
                            } if collect_rigids => {
                                collect_rigid_param_owners(subject, param_owners, owners);
                                for arg in interface_arguments.iter().chain(method_arguments) {
                                    collect_rigid_param_owners(arg, param_owners, owners);
                                }
                            }
                            K::AssociatedValue {
                                interface, subject, ..
                            } if collect_rigids => {
                                collect_rigid_param_owners(subject, param_owners, owners);
                                for arg in &interface.arguments {
                                    collect_rigid_param_owners(arg, param_owners, owners);
                                }
                            }
                            K::EffectRequest { signature, .. } => {
                                collect_term_runtimes_and_rigids(
                                    signature,
                                    ids,
                                    collect_rigids,
                                    param_owners,
                                    owners,
                                );
                            }
                            K::BitUpdate { storage_type, .. }
                            | K::BitAssign { storage_type, .. } => {
                                collect_term_runtimes_and_rigids(
                                    storage_type,
                                    ids,
                                    collect_rigids,
                                    param_owners,
                                    owners,
                                );
                            }
                            _ => {}
                        }
                        Ok::<(), nir::visit::Error>(())
                    });
                    *steps = steps.saturating_sub((before - fuel) as u64);
                    res.map_err(|err| error(expr.span, err.to_string()))
                };
            collect_expr_runtimes(
                &capture.function.body,
                &mut used_runtime_ids,
                &self.parameter_domain_owners,
                &mut extra_param_owners,
                &mut self.required_steps,
            )?;
            let source_closure::SourceClosure {
                mut functions,
                mut runtime_function_identities,
                mut retained,
            } = {
                let _t = crate::timings::detail("req.2_source_closure");
                self.required_source_closure(closure_roots.clone(), expr.span)?
            };
            // Include transitive global runtime delivery origins referenced by the
            // captured invocation and fold any dependencies they reference into closure_roots.
            let mut seen_deliveries = BTreeSet::new();
            let mut extra_closure_added = false;
            loop {
                for f in &functions {
                    collect_term_runtimes_and_rigids(
                        &f.signature,
                        &mut used_runtime_ids,
                        collect_rigids,
                        &self.parameter_domain_owners,
                        &mut extra_param_owners,
                    );
                    for (&rid, delivery) in &f.runtime_deliveries {
                        used_runtime_ids.insert(rid);
                        collect_expr_runtimes(
                            delivery,
                            &mut used_runtime_ids,
                            &self.parameter_domain_owners,
                            &mut extra_param_owners,
                            &mut self.required_steps,
                        )?;
                    }
                    collect_expr_runtimes(
                        &f.body,
                        &mut used_runtime_ids,
                        &self.parameter_domain_owners,
                        &mut extra_param_owners,
                        &mut self.required_steps,
                    )?;
                }
                let pending_deliveries: Vec<nir::RuntimeId> = used_runtime_ids
                    .difference(&seen_deliveries)
                    .copied()
                    .collect();
                if pending_deliveries.is_empty() {
                    break;
                }
                let mut new_roots = false;
                for rid in pending_deliveries {
                    seen_deliveries.insert(rid);
                    if let Some(delivery) = self.global_runtime_deliveries.get(&rid).cloned() {
                        collect_expr_runtimes(
                            &delivery,
                            &mut used_runtime_ids,
                            &self.parameter_domain_owners,
                            &mut extra_param_owners,
                            &mut self.required_steps,
                        )?;
                        let refs =
                            Discovery::Required(&self.implementation_index, &self.member_sources)
                                .references(&delivery, &mut self.required_steps)
                                .map_err(|failure| error(expr.span, failure.to_string()))?;
                        for dep in refs {
                            if closure_roots.insert(dep) {
                                new_roots = true;
                            }
                        }
                    }
                }
                if !new_roots {
                    break;
                }
                extra_closure_added = true;
                let refreshed = self.required_source_closure(closure_roots.clone(), expr.span)?;
                functions = refreshed.functions;
                runtime_function_identities = refreshed.runtime_function_identities;
                retained = refreshed.retained;
            }
            let _ = extra_closure_added;
            self.retain_bounded_stack_targets(
                &capture.function.body,
                &retained,
                &mut functions,
                &mut runtime_function_identities,
                expr.span,
            )?;
            let capture::Entry {
                function,
                inputs,
                parameter_slots,
                ..
            } = capture;
            let entry = function.declaration;
            // Signature formation may have produced obligations independently of
            // this expression's speculative queue. Settle both before execution.
            self.settle_required_type_uses(settled_pending_cursor, settled_sig_cursor)?;
            if !self.interfaces_ready
                && self.pending_refinements.iter().any(|pending| {
                    let id = declaration(self.package, &self.package_identities, pending.owner);
                    retained.contains(&Dependency::Definition(id))
                        || retained.contains(&Dependency::InterfaceMember(Member::Method(id)))
                })
            {
                return Err(error(
                    expr.span,
                    "required comptime evaluation is waiting for a signature type refinement",
                ));
            }
            functions.push(function);
            let trait_world::TraitWorld {
                traits,
                implementations,
                method_links,
            } = {
                let _t = crate::timings::detail("req.3_trait_world");
                self.required_trait_world(&retained, expr.span)?
            };
            let _t_pkg_build = crate::timings::detail("req.4_pkg_build_and_inherit");
            let normal_forms = self.normal_form_metadata();
            let mut keep_param_decls = BTreeSet::new();
            for f in &functions {
                keep_param_decls.insert(f.declaration);
                for &tp in &f.interface.type_parameters {
                    if let Some(&owner) = self.parameter_domain_owners.get(&tp) {
                        extra_param_owners.insert(owner);
                    }
                }
            }
            if !include_context_owners {
                for &id in observed.types.iter().chain(observed.values.iter()) {
                    if let Some(&owner) = self.parameter_domain_owners.get(&id) {
                        extra_param_owners.insert(owner);
                    }
                }
                for (id, domain) in &abstract_value_parameters {
                    if let Some(&owner) = self.parameter_domain_owners.get(id) {
                        extra_param_owners.insert(owner);
                    }
                    collect_rigid_param_owners(
                        domain,
                        &self.parameter_domain_owners,
                        &mut extra_param_owners,
                    );
                }
            }
            for id in &runtime_function_identities {
                keep_param_decls.insert(id.declaration);
            }
            for link in &method_links {
                keep_param_decls.insert(link.declaration);
            }
            for nf in &normal_forms {
                keep_param_decls.insert(nf.declaration);
            }
            for dep in &retained {
                match dep {
                    Dependency::Definition(id)
                    | Dependency::Callable(id)
                    | Dependency::InterfaceMember(Member::Method(id) | Member::Associated(id))
                    | Dependency::ImplementationMember {
                        member: Member::Method(id) | Member::Associated(id),
                        ..
                    } => {
                        keep_param_decls.insert(*id);
                    }
                }
            }
            let function_parameters = intern_function_parameters(
                self.function_parameter_metadata_for_owners(
                    &keep_param_decls,
                    &extra_param_owners,
                    include_context_owners,
                ),
            );
            let mut safety_contracts = n::SafetyContracts::default();
            let mut needs_predicate_meta = false;
            for func in &functions {
                let id = func.interface.declaration;
                if let Some(&level) = self.safety_contracts.levels.get(&id) {
                    safety_contracts.levels.insert(id, level);
                }
                if let Some(decreases) = self.safety_contracts.decreases.get(&id) {
                    safety_contracts.decreases.insert(id, decreases.clone());
                }
                if self
                    .source_declarations
                    .owner(id)
                    .is_some_and(|owner| self.is_spec_function(owner))
                {
                    safety_contracts.levels.insert(id, n::SafetyLevel::Spec);
                    needs_predicate_meta = true;
                }
                if !func.interface.preconditions.is_empty()
                    || !func.interface.postconditions.is_empty()
                {
                    needs_predicate_meta = true;
                }
            }
            if needs_predicate_meta {
                if !self.safety_contracts.predicate_roles.is_empty() {
                    safety_contracts.predicate_roles =
                        self.safety_contracts.predicate_roles.clone();
                }
                if !self.safety_contracts.predicate_labels.is_empty() {
                    safety_contracts.predicate_labels =
                        self.safety_contracts.predicate_labels.clone();
                }
            }
            let mut package = n::Package {
                formed_nullary_nominals: self.declared_theory.formed_nullary_nominals().clone(),
                builtin_implementation_packages: self
                    .protocols
                    .builtin_implementation_packages
                    .clone(),
                package_metadata: (*self.package_metadata).clone(),
                declaration_paths: self.declaration_paths().clone(),
                refinements: self.refinements.clone(),
                definition_identity_cursor: self.definition_identities.next(),
                target: self.target,
                method_links,
                runtime_function_identities,
                traits,
                implementations,
                normal_forms,
                function_parameters,
                functions: functions.into(),
                structs: self.structs.values_snapshot(),
                newtypes: self.newtypes.values_snapshot(),
                alias_contracts: self.alias_contracts.values_snapshot(),
                enums: self.enums.values_snapshot(),
                statics: self.statics.values_snapshot(),
                definition_attributes: self.definition_attributes.clone(),
                member_attributes: (*self.member_attributes).clone(),
                volatile_storage: self.volatile_storage.clone(),
                layout_alignments: self.layout_alignments.clone(),
                runtime_domains: self
                    .runtime_domains
                    .iter()
                    .filter(|(id, _)| {
                        used_runtime_ids.contains(id)
                            || self.global_runtime_deliveries.contains_key(id)
                    })
                    .map(|(id, ty)| (*id, ty.clone()))
                    .collect(),
                safety_contracts,
                global_runtime_deliveries: self
                    .global_runtime_deliveries
                    .iter()
                    .filter(|(id, _)| used_runtime_ids.contains(id))
                    .map(|(id, expr)| (*id, expr.clone()))
                    .collect(),
                ..Default::default()
            };
            crate::verification::contracts::inherit(&mut package, &mut self.next_temporary_binding)
                .map_err(|mut failure| {
                    failure.source = failure
                        .source
                        .original(&self.expansion_sources)
                        .unwrap_or(failure.source);
                    error(expr.span, failure.to_string())
                })?;
            let mut verified = crate::verification::flow::VerifiedUpstream::default();
            let mut newly_verified_functions = Vec::new();
            for f in &package.functions {
                if self.source_declarations.owner(f.declaration).is_some() {
                    if self
                        .verified_upstream_packages
                        .contains(&f.declaration.package)
                        || (self.interfaces_ready
                            && self
                                .flow_verified_required_functions
                                .contains(&f.declaration))
                    {
                        verified.functions.insert(f.declaration);
                    } else if self.interfaces_ready {
                        newly_verified_functions.push(f.declaration);
                    }
                }
            }
            if !self.verified_upstream_packages.is_empty() {
                for row in &package.implementations {
                    if !row.associated_initializers.is_empty()
                        && self
                            .verified_upstream_packages
                            .contains(&row.declaration.package)
                        && self.source_declarations.owner(row.declaration).is_some()
                    {
                        verified.implementations.insert(row.declaration);
                    }
                }
            }
            let jobs = self
                .incremental_jobs
                .unwrap_or_else(crate::verification::flow::default_verification_jobs);
            drop(_t_pkg_build);
            let world = prepared::RequiredWorld::capture(
                package,
                &mut self.required_steps,
                expr.span,
                &self.expansion_sources,
                &self.member_sources.owner,
                &verified,
                jobs,
            )?;
            if !newly_verified_functions.is_empty() {
                self.flow_verified_required_functions
                    .extend(newly_verified_functions);
            }
            // The snapshot contains demanded layouts only. Nominal identities
            // are admitted from source declarations even when no value/layout
            // of that type is needed by this comptime invocation.
            let type_context = if self.initializer_implementation().is_some() {
                self.context.clone()
            } else {
                self.nominal_context()
            };
            // A binder in the enclosing declaration is available to the
            // invocation only if its code, captures or their domains need it.
            // An unrelated open binder must not turn closed work abstract.
            let mut available_types: BTreeSet<_> = self
                .signature_owner
                .map(|owner| self.declaration_or_enclosing_impl_type_parameters(owner))
                .into_iter()
                .flatten()
                .copied()
                .filter(|id| {
                    !self.alias_substitution.contains_key(id)
                        && self
                            .trait_input_domain(*id)
                            .is_none_or(|domain| Sort::of_comptime_domain(&domain) == Sort::Type)
                })
                .collect();
            available_types.extend(
                scoped_parameters
                    .iter()
                    .filter(|p| p.sort == Sort::Type)
                    .map(|p| p.declaration),
            );
            // Substitution RHSs can introduce caller binders. They supply a
            // lexical directory; only retained inputs are live roots.
            let mut forwarded = BTreeSet::new();
            for (term, retained) in self
                .alias_substitution
                .values()
                .map(|ty| (ty, false))
                .chain(inputs.iter().flat_map(|(_, domain, value)| {
                    std::iter::once((domain, true)).chain(value.iter().map(|v| (v, true)))
                }))
            {
                let uses =
                    input_observation::term_inputs(term, &mut self.required_steps, expr.span)?;
                for (id, sort) in uses.declarations {
                    match sort {
                        Sort::Type => {
                            available_types.insert(id);
                            if retained {
                                observed.types.insert(id);
                            }
                        }
                        Sort::ComptimeValue | Sort::Runtime => {
                            forwarded.insert(id);
                            if retained {
                                observed.values.insert(id);
                            }
                        }
                    }
                }
            }
            if !forwarded.is_empty() {
                let local: BTreeSet<_> = abstract_value_parameters
                    .iter()
                    .map(|(id, _)| *id)
                    .chain(
                        self.callable_type_inputs
                            .values()
                            .flatten()
                            .map(|slot| slot.declaration),
                    )
                    .collect();
                for &id in forwarded.difference(&local) {
                    let domain = self.trait_input_domain(id).ok_or_else(|| {
                        error(
                            expr.span,
                            "forwarded value input lacks declaration domain evidence",
                        )
                    })?;
                    abstract_value_parameters.push((id, domain));
                }
            }
            abstract_value_parameters
                .extend(available_types.into_iter().map(|id| (id, p(P::Type))));
            let (lexical_types, abstract_value_parameters) = scope::select_abstract_inputs(
                &abstract_value_parameters,
                &self.callable_type_inputs,
                caller_mapping.as_deref(),
                &world,
                &observed,
                &mut self.required_steps,
                expr.span,
            )?;
            observed.types.extend(lexical_types);
            let abstract_parameters: Vec<_> = observed.types.into_iter().collect();
            let mut raw_assumptions = Vec::new();
            if let Some(implementation) = self.initializer_implementation() {
                raw_assumptions.extend(implementation.capabilities.iter().cloned());
            }
            if !abstract_parameters.is_empty() {
                let abstract_type_set: BTreeSet<DeclarationId> =
                    abstract_parameters.iter().copied().collect();
                let abstract_value_set: BTreeSet<DeclarationId> = abstract_value_parameters
                    .iter()
                    .map(|(id, _)| *id)
                    .collect();
                for cap in self.capability_assumptions() {
                    if !world.package().traits.iter().any(|t| {
                        t.declaration == cap.interface
                            && t.type_parameters.len() == cap.interface_arguments.len()
                    }) {
                        continue;
                    }
                    let in_scope = std::iter::once(&cap.subject)
                        .chain(&cap.interface_arguments)
                        .all(|term| {
                            term.check_scope(&[]).is_ok()
                                && term.rigid_parameters().is_ok_and(|rigids| {
                                    rigids.into_iter().all(|(id, sort)| match sort {
                                        Sort::Type => abstract_type_set.contains(&id),
                                        Sort::ComptimeValue => abstract_value_set.contains(&id),
                                        Sort::Runtime => false,
                                    })
                                })
                        });
                    if in_scope && !raw_assumptions.contains(&cap) {
                        raw_assumptions.push(cap);
                    }
                }
            }
            let invocation_assumptions = if raw_assumptions.is_empty() {
                vec![]
            } else {
                crate::capabilities::capability_sources(
                    &world.package().traits,
                    &raw_assumptions,
                    crate::ptc::Budget::default(),
                )
                .map_err(|message| error(expr.span, message))?
            };
            // This is checked source for an invocation, not a concrete dispatch
            // closure. The private VM resolves demanded members in RequiredWorld;
            // unrelated concrete implementations must not be selected here.
            // Equality observations of opaque caller Type inputs need their
            // declaration facts. These facts are supplied only to this invocation.
            let invocation_type_context = if abstract_parameters.is_empty() {
                &type_context
            } else {
                &self.context
            };
            let prepared = PreparedRequired {
                world,
                entry,
                inputs,
                result_type,
                scope: std::sync::Arc::new(prepared::InvocationScope {
                    parameter_slots,
                    scoped_parameters,
                    scoped_arguments,
                    input_frames,
                    invocation_assumptions,
                    abstract_parameters,
                    abstract_value_parameters,
                    context: invocation_type_context.clone(),
                    in_signature: self
                        .signature_owner
                        .is_some_and(|owner| self.active_signatures.contains(&owner)),
                }),
            };
            Ok(PreparedOrCached::Prepared(
                prepared,
                pre_memo_candidate,
                consumer,
            ))
        })();
        let pending = std::mem::replace(&mut self.pending_type_uses, saved_pending).unwrap();
        if let Some(uses) = &mut self.pending_type_uses {
            uses.extend(pending);
        }
        self.locals = saved_value_locals;
        self.normal_default_bindings = saved_value_bindings;
        self.input_facts.supplied = saved_input_scope;
        self.immutable = saved_input_immutable;
        self.control = saved_control;
        self.captures = saved_captures;
        self.in_code_body = saved_code;
        self.unsafe_depth = saved_unsafe;
        self.in_required_comptime = saved_mode;
        self.numeric_defaults = saved_numeric;
        self.required_entry_call = saved_entry;
        self.active_required.remove(&query);
        result
    }

    pub(super) fn required_function(
        &mut self,
        owner: OwnerId,
        span: Span,
    ) -> Result<n::Function, Error> {
        self.required_function_with_refs(owner, span)
            .map(|(function, _)| function)
    }

    pub(super) fn required_function_with_refs(
        &mut self,
        owner: OwnerId,
        span: Span,
    ) -> Result<(n::Function, Option<Vec<Dependency>>), Error> {
        let item = self.package.item(owner).unwrap();
        let (is_pattern_fn, sig) = match &item.kind {
            ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) => (false, sig),
            ItemKind::FnDeclaration(sig)
                if self
                    .package
                    .owner_definition(owner)
                    .is_some_and(|def| self.package.has_pattern_fn_arms(def)) =>
            {
                (true, sig)
            }
            _ => return Err(error(span, "required comptime call needs a function body")),
        };
        if !sig.modifiers.is_comptime || sig.modifiers.is_normal_form_head {
            return Err(error(
                span,
                "required comptime evaluation cannot execute a runtime function or normal-form head",
            ));
        }
        if is_pattern_fn {
            return self
                .check_and_cache_pattern_function(owner, span)
                .map(|f| (f, None));
        }
        self.ensure_signature(owner, span)?;
        self.ensure_contract(owner, span)?;
        let signature = self
            .declared_signature(owner)
            .map(|sig| sig.into_owned())
            .ok_or_else(|| {
                error(
                    span,
                    "required comptime function signature still needs invocation inputs",
                )
            })?;
        // A top-level or impl-member comptime function whose own/enclosing parameters
        // and captures are not bound by the caller's temporary substitution maps is
        // independent of unrelated caller substitutions (such as generic caller params).
        let param_unbound = |id: &DeclarationId| {
            !self.alias_substitution.contains_key(id)
                && !self.alias_value_bindings.contains_key(id)
                && !self.forbidden_default_inputs.contains(id)
                && !self.normal_default_bindings.contains_key(id)
        };
        let can_cache = !self.comptime_fn_local_owners.contains(&owner)
            && !self.package.lexical_parents.contains_key(&owner)
            && self
                .type_parameters
                .get(&owner)
                .is_none_or(|params| params.iter().all(param_unbound))
            && self
                .declaration_or_enclosing_impl_type_parameters(owner)
                .iter()
                .all(param_unbound)
            && self.nominal_capture_ids(owner).iter().all(param_unbound);
        let cache_key = (owner, self.interfaces_ready, self.in_required_comptime);
        if can_cache
            && let Some(cached) = self.checked_required_functions.get(&cache_key)
            && cached.signature == signature
            && cached.type_parameters == self.type_parameters[&owner]
            && cached.requirements == self.definition_requirements(owner)
            && cached.capabilities.as_slice()
                == self.capabilities.get(&owner).map_or(&[][..], Vec::as_slice)
            && cached.result_guarantees.as_ref() == self.result_guarantees.get(&owner)
        {
            let cloned =
                nir::copy_budget::clone_function(&cached.function, &mut self.required_steps)
                    .map_err(|_| error(span, "required function snapshot budget exhausted"))?;
            if let Some(pending) = self.pending_type_uses.as_mut()
                && !cached.pending_type_uses.is_empty()
            {
                pending.extend(cached.pending_type_uses.iter().cloned());
            }
            let cached_refs = if let Some((refs, cost)) = &cached.discovered_references {
                self.required_steps = self.required_steps.checked_sub(*cost).ok_or_else(|| {
                    error(span, "required comptime dependency discovery budget exhausted")
                })?;
                Some(refs.clone())
            } else {
                None
            };
            return Ok((cloned, cached_refs));
        }
        let pending_before = self.pending_type_uses.as_ref().map_or(0, Vec::len);
        let checked = if can_cache
            && (!self.alias_substitution.is_empty()
                || !self.alias_value_bindings.is_empty()
                || !self.normal_default_bindings.is_empty()
                || !self.forbidden_default_inputs.is_empty())
        {
            let saved_alias_sub = std::mem::take(&mut self.alias_substitution);
            let saved_alias_vals = std::mem::take(&mut self.alias_value_bindings);
            let saved_normal_defaults = std::mem::take(&mut self.normal_default_bindings);
            let saved_forbidden = std::mem::take(&mut self.forbidden_default_inputs);
            let res = self.check_source_function(
                owner,
                signature.clone(),
                function_bodies::SourceBody::Required,
                span,
            );
            self.alias_substitution = saved_alias_sub;
            self.alias_value_bindings = saved_alias_vals;
            self.normal_default_bindings = saved_normal_defaults;
            self.forbidden_default_inputs = saved_forbidden;
            res?
        } else {
            self.check_source_function(
                owner,
                signature.clone(),
                function_bodies::SourceBody::Required,
                span,
            )?
        };
        if can_cache {
            let added_pending = self
                .pending_type_uses
                .as_ref()
                .map(|pending| {
                    if pending.len() > pending_before {
                        pending[pending_before..].to_vec()
                    } else {
                        Vec::new()
                    }
                })
                .unwrap_or_default();
            let discovered_references = if self.interfaces_ready {
                let steps_before = self.required_steps;
                let found = Discovery::Required(&self.implementation_index, &self.member_sources)
                    .function_references(&checked, &mut self.required_steps)
                    .map_err(|failure| error(span, failure.to_string()))?;
                let cost = steps_before.saturating_sub(self.required_steps);
                Some((found.into_iter().collect::<Vec<_>>(), cost))
            } else {
                None
            };
            let ret_refs = discovered_references
                .as_ref()
                .map(|(refs, _)| refs.clone());
            let entry = CachedRequiredFunction {
                signature,
                type_parameters: self.type_parameters[&owner].clone(),
                requirements: self.definition_requirements(owner),
                capabilities: self.capabilities.get(&owner).cloned().unwrap_or_default(),
                result_guarantees: self.result_guarantees.get(&owner).cloned(),
                function: checked.clone(),
                pending_type_uses: added_pending,
                discovered_references,
            };
            self.checked_required_functions.insert(cache_key, entry);
            return Ok((checked, ret_refs));
        }
        Ok((checked, None))
    }

    fn retain_bounded_stack_targets(
        &mut self,
        entry_body: &n::Expr,
        retained: &BTreeSet<dependencies::Dependency>,
        functions: &mut Vec<n::Function>,
        runtime_function_identities: &mut Vec<n::RuntimeFunctionIdentity>,
        span: Span,
    ) -> Result<(), Error> {
        fn expr_uses_bounded_stack_bytes(
            expr: &n::Expr,
            steps: &mut u64,
            span: Span,
        ) -> Result<bool, Error> {
            let before = usize::try_from(*steps).unwrap_or(usize::MAX);
            let mut fuel = before;
            let mut found = false;
            let res = nir::visit::expression_checked(expr, &mut fuel, |sub, _| {
                if matches!(sub.kind, K::BoundedStackBytes(_)) {
                    found = true;
                }
                Ok::<(), nir::visit::Error>(())
            });
            *steps = steps.saturating_sub((before - fuel) as u64);
            res.map_err(|err| error(span, err.to_string()))?;
            Ok(found)
        }

        let mut uses_query =
            expr_uses_bounded_stack_bytes(entry_body, &mut self.required_steps, span)?;
        if !uses_query {
            for function in functions.iter() {
                if expr_uses_bounded_stack_bytes(&function.body, &mut self.required_steps, span)? {
                    uses_query = true;
                    break;
                }
            }
        }
        if !uses_query {
            return Ok(());
        }

        let mut present: BTreeSet<DeclarationId> =
            functions.iter().map(|f| f.declaration).collect();
        let mut work = VecDeque::new();
        let mut queued = BTreeSet::new();
        for dep in retained {
            match dep {
                dependencies::Dependency::Callable(id)
                | dependencies::Dependency::Definition(id) => {
                    if queued.insert(*id) {
                        work.push_back(*id);
                    }
                }
                _ => {}
            }
        }
        let collect_callees = |body: &n::Expr,
                               queued: &mut BTreeSet<DeclarationId>,
                               work: &mut VecDeque<DeclarationId>,
                               steps: &mut u64|
         -> Result<(), Error> {
            let before = usize::try_from(*steps).unwrap_or(usize::MAX);
            let mut fuel = before;
            let res = nir::visit::expression_checked(body, &mut fuel, |sub, _| {
                match &sub.kind {
                    K::Function(id) => {
                        if queued.insert(*id) {
                            work.push_back(*id);
                        }
                    }
                    K::FunctionInstance {
                        declaration,
                        arguments,
                    } if arguments.is_empty() => {
                        if queued.insert(*declaration) {
                            work.push_back(*declaration);
                        }
                    }
                    _ => {}
                }
                Ok::<(), nir::visit::Error>(())
            });
            *steps = steps.saturating_sub((before - fuel) as u64);
            res.map_err(|err| error(span, err.to_string()))
        };
        collect_callees(entry_body, &mut queued, &mut work, &mut self.required_steps)?;
        for function in functions.iter() {
            collect_callees(
                &function.body,
                &mut queued,
                &mut work,
                &mut self.required_steps,
            )?;
        }

        while let Some(decl_id) = work.pop_front() {
            if present.contains(&decl_id) {
                continue;
            }
            let Some(owner) = self.source_declarations.owner(decl_id) else {
                continue;
            };
            if self.active_source_bodies.contains(&owner)
                || self.open_functions.contains_key(&owner)
            {
                continue;
            }
            let Some(item) = self.package.item(owner) else {
                continue;
            };
            let is_plain_runtime = match &item.kind {
                ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) => {
                    !sig.modifiers.is_comptime
                        && !sig.modifiers.is_normal_form_head
                        && !sig.modifiers.is_function_template
                }
                _ => false,
            };
            if !is_plain_runtime {
                continue;
            }
            let function = if let Some(cached) = self.checked_runtime_functions.get(&owner) {
                (**cached).clone()
            } else if let Some(cached) =
                incremental::try_hydrate_cached_runtime_function_for_required(self, owner, decl_id)
            {
                (*cached).clone()
            } else {
                self.ensure_signature(owner, span)?;
                self.ensure_contract(owner, span)?;
                let Some(signature) = self.declared_signature(owner).map(|sig| sig.into_owned())
                else {
                    continue;
                };
                let checked = self.check_source_function(
                    owner,
                    signature,
                    function_bodies::SourceBody::Package,
                    item.span,
                )?;
                self.checked_runtime_functions
                    .insert(owner, std::sync::Arc::new(checked.clone()));
                checked
            };
            present.insert(decl_id);
            collect_callees(
                &function.body,
                &mut queued,
                &mut work,
                &mut self.required_steps,
            )?;
            functions.push(function);
        }
        runtime_function_identities.retain(|identity| !present.contains(&identity.declaration));
        Ok(())
    }
}

// Classification follows resolved value binders, never a failed PTC attempt.
// Unsupported mixed/specification forms retain their diagnostic rather than
// silently acquiring a different solver meaning.
pub(super) fn mentions_value_parameter(
    value: &Expr<'_>,
    depth: usize,
    is_type: &impl Fn(&Expr<'_>) -> bool,
) -> Result<bool, Error> {
    if depth >= 128 {
        return Err(error(
            value.span,
            "program precondition classification depth exhausted",
        ));
    }
    Ok(match &value.kind {
        H::ResolvedFnParam(..) | H::ResolvedClauseParam(..) => !is_type(value),
        H::SelfValue => true,
        // Normal-form applications retain an opaque type identity even when
        // indexed by comptime values. Their formation is checked on the type
        // path; those indices do not turn a trait bound into a program test.
        H::NFApplication(..) => false,
        H::Application(callee, arguments) | H::ExtendedApplication(callee, arguments) => {
            let mut found = mentions_value_parameter(callee, depth + 1, is_type)?;
            for argument in *arguments {
                let (Arg::Positional(value)
                | Arg::Named(_, value)
                | Arg::Expand(value)
                | Arg::Implicit(value)
                | Arg::PostLambda(value)) = argument;
                found |= mentions_value_parameter(value, depth + 1, is_type)?;
            }
            found
        }
        H::Tuple(elements) | H::List(elements) => {
            let mut found = false;
            for element in *elements {
                found |= mentions_value_parameter(element, depth + 1, is_type)?;
            }
            found
        }
        H::Block(block) | H::UnsafeBlock(block) | H::ComptimeBlock(block) => {
            let mut found = false;
            for expression in block.stmts.iter().chain(block.expr) {
                found |= mentions_value_parameter(expression, depth + 1, is_type)?;
            }
            found
        }
        H::If(condition, block, otherwise) => {
            let mut found = mentions_value_parameter(condition, depth + 1, is_type)?;
            for expression in block.stmts.iter().chain(block.expr).chain(*otherwise) {
                found |= mentions_value_parameter(expression, depth + 1, is_type)?;
            }
            found
        }
        H::When(arms) => {
            let mut found = false;
            for arm in *arms {
                if let Some(condition) = arm.cond {
                    found |= mentions_value_parameter(condition, depth + 1, is_type)?;
                }
                found |= mentions_value_parameter(arm.body, depth + 1, is_type)?;
            }
            found
        }
        H::Match(subject, arms) => {
            let mut found = mentions_value_parameter(subject, depth + 1, is_type)?;
            for arm in *arms {
                found |= pattern_mentions_value_parameter(&arm.pat, depth + 1, is_type)?;
                if let Some(guard) = arm.guard {
                    found |= mentions_value_parameter(guard, depth + 1, is_type)?;
                }
                found |= mentions_value_parameter(arm.body, depth + 1, is_type)?;
            }
            found
        }
        H::Let(binding) => {
            let mut found = pattern_mentions_value_parameter(&binding.pattern, depth + 1, is_type)?;
            for expression in binding
                .init
                .into_iter()
                .chain(binding.guard)
                .chain(binding.otherwise)
            {
                found |= mentions_value_parameter(expression, depth + 1, is_type)?;
            }
            found
        }
        H::RefinedType { requirement, base } => {
            mentions_value_parameter(requirement, depth + 1, is_type)?
                || mentions_value_parameter(base, depth + 1, is_type)?
        }
        H::Binary(_, a, b) | H::Cast(a, b) | H::TraitBound(a, b) => {
            mentions_value_parameter(a, depth + 1, is_type)?
                || mentions_value_parameter(b, depth + 1, is_type)?
        }
        H::Index(a, args) => {
            let mut found = mentions_value_parameter(a, depth + 1, is_type)?;
            for arg in *args {
                match arg {
                    hir::common::Arg::Positional(v)
                    | hir::common::Arg::Named(_, v)
                    | hir::common::Arg::Expand(v)
                    | hir::common::Arg::Implicit(v)
                    | hir::common::Arg::PostLambda(v) => {
                        found |= mentions_value_parameter(v, depth + 1, is_type)?;
                    }
                }
            }
            found
        }
        H::TakeOld(value)
        | H::Deref(value)
        | H::Ref(value)
        | H::MultiDeref(value)
        | H::TakeBitVec(value)
        | H::TakeTagName(value)
        | H::TakeAttribute(value)
        | H::TakeIntrinsic(value)
        | H::TakeTupleEnumerate(value)
        | H::TakeTupleIndexed(value)
        | H::Defer(value)
        | H::InlineControl(value)
        | H::Unary(_, value)
        | H::Projection(value, _)
        | H::LiteralConversion { literal: value, .. } => {
            mentions_value_parameter(value, depth + 1, is_type)?
        }
        _ => false,
    })
}

fn pattern_mentions_value_parameter(
    pattern: &hir::pattern::Pattern<'_>,
    depth: usize,
    is_type: &impl Fn(&Expr<'_>) -> bool,
) -> Result<bool, Error> {
    if depth >= 128 {
        return Err(error(
            pattern.span,
            "program precondition classification depth exhausted",
        ));
    }
    use hir::pattern::PatternKind as P;
    let mut patterns = Vec::new();
    let mut expressions = Vec::new();
    match &pattern.kind {
        P::Then(first, value, next) => {
            patterns.extend([*first, *next]);
            expressions.push(*value);
        }
        P::Guard(inner, condition) => {
            patterns.push(*inner);
            expressions.push(*condition);
        }
        P::Const(value) | P::Comptime(value) => expressions.push(*value),
        P::Binding(_, _, inner) => patterns.extend(*inner),
        P::Projection(inner, _)
        | P::OptionSome(inner)
        | P::ErrorOk(inner)
        | P::ErrorErr(inner)
        | P::Not(inner)
        | P::Ref(inner) => patterns.push(*inner),
        P::Tuple(fields) | P::Or(fields) => patterns.extend(fields.iter()),
        P::List(fields, rest) => {
            patterns.extend(fields.iter());
            patterns.extend(*rest);
        }
        P::AppTuple(head, fields) => {
            patterns.push(*head);
            patterns.extend(fields.iter());
        }
        P::Struct(head, fields, _) | P::AppStruct(head, fields) => {
            patterns.push(*head);
            patterns.extend(fields.iter().map(|field| &field.pat));
        }
        P::NormalForm(head, arguments) => {
            expressions.push(*head);
            patterns.extend(arguments.iter().map(|argument| &argument.pattern));
        }
        P::Range(start, end, _) => {
            expressions.extend(*start);
            expressions.extend(*end);
        }
        P::BitVec { segments, .. } => {
            for segment in segments {
                match segment {
                    hir::pattern::BitSegment::Typed { pattern, ty } => {
                        patterns.push(*pattern);
                        expressions.push(*ty);
                    }
                    hir::pattern::BitSegment::Computed(value) => expressions.push(*value),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    for value in expressions {
        if mentions_value_parameter(value, depth + 1, is_type)? {
            return Ok(true);
        }
    }
    for pattern in patterns {
        if pattern_mentions_value_parameter(pattern, depth + 1, is_type)? {
            return Ok(true);
        }
    }
    Ok(false)
}

// Only conjunction exposes individual positive capabilities. Do not extract
// assumptions from beneath negation or disjunction.
pub(super) fn signature_capability_atoms<'h>(
    value: &Expr<'h>,
    pending: &mut Vec<Expr<'h>>,
    depth: usize,
) -> Result<(), Error> {
    if depth >= 128 {
        return Err(error(value.span, "signature capability depth exhausted"));
    }
    match value.kind {
        H::Binary(BinOp::And, left, right) => {
            signature_capability_atoms(left, pending, depth + 1)?;
            signature_capability_atoms(right, pending, depth + 1)?;
        }
        H::TraitBound(subject, bound) => {
            if let H::Binary(BinOp::Add, left, right) = bound.kind {
                for bound in [left, right] {
                    let atom = Expr {
                        kind: H::TraitBound(subject, bound),
                        ..value.clone()
                    };
                    signature_capability_atoms(&atom, pending, depth + 1)?;
                }
            } else {
                pending.push(value.clone());
            }
        }
        _ => {}
    }
    Ok(())
}

/// Own the synthetic subjects while atoms borrow their declaration identities.
pub(super) fn parameter_capability_subjects<'h>(
    parameters: &[hir::clause::ClauseParam<'h>],
) -> Result<Vec<(Expr<'h>, &'h Expr<'h>)>, Error> {
    let mut subjects = Vec::new();
    for parameter in parameters {
        if let hir::clause::ClauseParamKind::TraitBound(_, bound) = parameter.kind {
            let id = parameter
                .definition
                .ok_or_else(|| error(parameter.span, "missing clause parameter identity"))?;
            subjects.push((
                Expr {
                    hir_id: parameter.hir_id,
                    span: parameter.span,
                    kind: H::ResolvedClauseParam(parameter.name.name, id),
                },
                bound,
            ));
        }
    }
    Ok(subjects)
}

/// Predicate terms remain type propositions, including Type-valued ordinary inputs.
pub(super) fn requirement_terms<'a>(
    value: &'a n::TypePredicate,
    span: Span,
) -> Result<Vec<&'a Term>, Error> {
    let mut pending = vec![(value, 0usize)];
    let mut terms = Vec::new();
    let mut fuel = 10_000usize;
    while let Some((value, depth)) = pending.pop() {
        if depth >= 128 || fuel == 0 {
            return Err(error(span, "type requirement traversal budget exhausted"));
        }
        fuel -= 1;
        match value {
            n::TypePredicate::Bool(_) | n::TypePredicate::IntLe(..) => {}
            n::TypePredicate::Trait(r) => {
                terms.push(&r.subject);
                terms.extend(&r.interface_arguments);
            }
            n::TypePredicate::Equal(a, b) => {
                terms.push(a);
                terms.push(b);
            }
            n::TypePredicate::Kind(ty, _)
            | n::TypePredicate::NotSized(ty)
            | n::TypePredicate::InUniverse(ty, _)
            | n::TypePredicate::Qualified(ty, _)
            | n::TypePredicate::HasSlot { subject: ty, .. } => terms.push(ty),
            n::TypePredicate::HasField { subject, field } => {
                terms.push(subject);
                terms.push(field);
            }
            n::TypePredicate::Matches {
                subject, pattern, ..
            } => {
                terms.push(subject);
                let mut pat_stack = vec![(pattern, depth + 1)];
                while let Some((pat, pat_depth)) = pat_stack.pop() {
                    if pat_depth >= 128 || fuel == 0 {
                        return Err(error(span, "type requirement traversal budget exhausted"));
                    }
                    fuel -= 1;
                    match pat {
                        nir::MatchPattern::Wild | nir::MatchPattern::Head(_) => {}
                        nir::MatchPattern::Exact(term) => terms.push(term),
                        nir::MatchPattern::Tuple(items) | nir::MatchPattern::Or(items) => {
                            pat_stack.extend(items.iter().map(|item| (item, pat_depth + 1)));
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
                terms.push(left);
                terms.push(right);
            }
            n::TypePredicate::HasHeadShape { subject, .. } => terms.push(subject),
            n::TypePredicate::IntCongruent { .. } => {}
            n::TypePredicate::RowContains { row, label, .. } => {
                terms.push(row);
                label.collect_terms(&mut terms);
            }
            n::TypePredicate::PredicateCall { arguments, .. } => {
                terms.extend(arguments);
            }
            n::TypePredicate::Not(p) => pending.push((p, depth + 1)),
            n::TypePredicate::And(ps) | n::TypePredicate::Or(ps) => {
                pending.extend(ps.iter().map(|p| (p, depth + 1)))
            }
        }
    }
    Ok(terms)
}

pub(super) fn map_requirement(
    value: &n::TypePredicate,
    map: &mut impl FnMut(&Term) -> Result<Term, Error>,
    span: Span,
    depth: usize,
) -> Result<n::TypePredicate, Error> {
    use n::TypePredicate as Q;
    if depth >= 128 {
        return Err(error(span, "type requirement mapping depth exhausted"));
    }
    Ok(match value {
        Q::Bool(v) => Q::Bool(*v),
        Q::Trait(r) => Q::Trait(n::TraitRequirement {
            interface: r.interface,
            subject: map(&r.subject)?,
            interface_arguments: r
                .interface_arguments
                .iter()
                .map(&mut *map)
                .collect::<Result<_, _>>()?,
        }),
        Q::Equal(a, b) => Q::Equal(map(a)?, map(b)?),
        Q::IntLe(a, b) => Q::IntLe(
            a.try_map_rigid(map, || {
                error(
                    span,
                    "integer difference term cannot be represented in i128 after substitution",
                )
            })?,
            b.try_map_rigid(map, || {
                error(
                    span,
                    "integer difference term cannot be represented in i128 after substitution",
                )
            })?,
        ),
        Q::Kind(ty, kind) => Q::Kind(map(ty)?, *kind),
        Q::NotSized(ty) => Q::NotSized(map(ty)?),
        Q::InUniverse(ty, universe) => Q::InUniverse(map(ty)?, *universe),
        Q::Qualified(ty, qualifier) => Q::Qualified(map(ty)?, *qualifier),
        Q::HasSlot { subject, slot } => Q::HasSlot {
            subject: map(subject)?,
            slot: slot.clone(),
        },
        Q::HasField { subject, field } => Q::HasField {
            subject: map(subject)?,
            field: map(field)?,
        },
        Q::Matches {
            domain,
            subject,
            pattern,
        } => {
            fn map_pattern(
                pattern: &nir::MatchPattern,
                map: &mut impl FnMut(&Term) -> Result<Term, Error>,
                span: Span,
                depth: usize,
            ) -> Result<nir::MatchPattern, Error> {
                if depth >= 128 {
                    return Err(error(span, "type requirement mapping depth exhausted"));
                }
                Ok(match pattern {
                    nir::MatchPattern::Wild => nir::MatchPattern::Wild,
                    nir::MatchPattern::Head(decl) => nir::MatchPattern::Head(*decl),
                    nir::MatchPattern::Exact(term) => nir::MatchPattern::Exact(map(term)?),
                    nir::MatchPattern::Tuple(items) => nir::MatchPattern::Tuple(
                        items
                            .iter()
                            .map(|item| map_pattern(item, map, span, depth + 1))
                            .collect::<Result<_, _>>()?,
                    ),
                    nir::MatchPattern::Or(items) => nir::MatchPattern::Or(
                        items
                            .iter()
                            .map(|item| map_pattern(item, map, span, depth + 1))
                            .collect::<Result<_, _>>()?,
                    ),
                })
            }
            Q::Matches {
                domain: *domain,
                subject: map(subject)?,
                pattern: map_pattern(pattern, map, span, depth + 1)?,
            }
        }
        Q::Compatible {
            domain,
            left,
            right,
        } => Q::Compatible {
            domain: *domain,
            left: map(left)?,
            right: map(right)?,
        },
        Q::Subtype { sub, sup } => Q::Subtype {
            sub: map(sub)?,
            sup: map(sup)?,
        },
        Q::BvUnsignedLe { left, right, width } => Q::BvUnsignedLe {
            left: map(left)?,
            right: map(right)?,
            width: *width,
        },
        Q::BvSignedLe { left, right, width } => Q::BvSignedLe {
            left: map(left)?,
            right: map(right)?,
            width: *width,
        },
        Q::HasHeadShape { subject, head } => Q::HasHeadShape {
            subject: map(subject)?,
            head: *head,
        },
        Q::IntCongruent {
            term,
            remainder,
            modulus,
        } => Q::IntCongruent {
            term: term.try_map_rigid(map, || {
                error(
                    span,
                    "integer congruence term cannot be represented in i128 after substitution",
                )
            })?,
            remainder: *remainder,
            modulus: *modulus,
        },
        Q::RowContains { kind, row, label } => Q::RowContains {
            kind: *kind,
            row: map(row)?,
            label: label.try_map_types(map)?,
        },
        Q::RowSubset { kind, left, right } => Q::RowSubset {
            kind: *kind,
            left: map(left)?,
            right: map(right)?,
        },
        Q::RowDisjoint { kind, left, right } => Q::RowDisjoint {
            kind: *kind,
            left: map(left)?,
            right: map(right)?,
        },
        Q::PredicateCall {
            definition,
            arguments,
        } => Q::PredicateCall {
            definition: *definition,
            arguments: arguments.iter().map(&mut *map).collect::<Result<_, _>>()?,
        },
        Q::Not(p) => Q::Not(Box::new(map_requirement(p, map, span, depth + 1)?)),
        Q::And(ps) | Q::Or(ps) => {
            let parts = ps
                .iter()
                .map(|p| map_requirement(p, map, span, depth + 1))
                .collect::<Result<_, _>>()?;
            if matches!(value, Q::And(_)) {
                Q::And(parts)
            } else {
                Q::Or(parts)
            }
        }
    })
}

struct RequiredHashWriter(u64);

impl RequiredHashWriter {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    #[inline]
    fn mix_word(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }

    #[inline]
    fn byte(&mut self, byte: u8) {
        self.mix_word(u64::from(byte));
    }

    #[inline]
    fn u64(&mut self, value: u64) {
        self.mix_word(value);
    }

    #[inline]
    fn str(&mut self, text: &str) {
        self.u64(text.len() as u64);
        std::hash::Hasher::write(self, text.as_bytes());
    }

    #[inline]
    fn hash_value(&mut self, value: &impl std::hash::Hash) {
        value.hash(self);
        self.byte(0xff);
    }
}

impl std::hash::Hasher for RequiredHashWriter {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.mix_word(u64::from_le_bytes(chunk.try_into().unwrap()));
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut tail = 0u64;
            for (i, &b) in rem.iter().enumerate() {
                tail |= u64::from(b) << (i * 8);
            }
            self.mix_word(tail);
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.mix_word(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.mix_word(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.mix_word(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix_word(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix_word(i as u64);
    }
}

#[cfg(test)]
#[derive(Clone, PartialEq)]
struct RequiredMemoKey {
    canonical_body: String,
    inputs: Vec<(n::LocalId, Term, Term)>,
    result_type: Term,
}

#[cfg(test)]
struct RequiredMemoProtocol;

#[cfg(test)]
impl KeyProtocol<RequiredMemoKey> for RequiredMemoProtocol {
    type Error = Error;

    fn hash(
        &mut self,
        value: &RequiredMemoKey,
        context: &mut Context,
    ) -> Result<u64, comptime_executor::Error<Error>> {
        let cost = value
            .canonical_body
            .len()
            .div_ceil(64)
            .saturating_add(value.inputs.len())
            .saturating_add(1);
        context.spend::<Error>(cost)?;
        let mut writer = RequiredHashWriter::new();
        writer.str(&value.canonical_body);
        writer.u64(value.inputs.len() as u64);
        for (local, domain, val) in &value.inputs {
            writer.u64(u64::from(local.owner));
            writer.u64(u64::from(local.index));
            writer.hash_value(domain);
            writer.hash_value(val);
        }
        writer.hash_value(&value.result_type);
        Ok(writer.0)
    }

    fn equivalent(
        &mut self,
        left: &RequiredMemoKey,
        right: &RequiredMemoKey,
        context: &mut Context,
    ) -> Result<bool, comptime_executor::Error<Error>> {
        let cost = left
            .canonical_body
            .len()
            .min(right.canonical_body.len())
            .div_ceil(64)
            .saturating_add(left.inputs.len())
            .saturating_add(1);
        context.spend::<Error>(cost)?;
        Ok(left == right)
    }
}

struct AlphaMemoProtocol;

impl KeyProtocol<AlphaMemoKey> for AlphaMemoProtocol {
    type Error = Error;

    fn hash(
        &mut self,
        value: &AlphaMemoKey,
        context: &mut Context,
    ) -> Result<u64, comptime_executor::Error<Error>> {
        let cost = value
            .ops
            .len()
            .div_ceil(16)
            .saturating_add(value.terms.len())
            .saturating_add(value.inputs.len())
            .saturating_add(1);
        context.spend::<Error>(cost)?;
        let mut writer = RequiredHashWriter::new();
        writer.hash_value(value);
        Ok(writer.0)
    }

    fn equivalent(
        &mut self,
        left: &AlphaMemoKey,
        right: &AlphaMemoKey,
        context: &mut Context,
    ) -> Result<bool, comptime_executor::Error<Error>> {
        let cost = left
            .ops
            .len()
            .min(right.ops.len())
            .div_ceil(16)
            .saturating_add(left.inputs.len())
            .saturating_add(1);
        context.spend::<Error>(cost)?;
        Ok(left == right)
    }
}

const MAX_REQUIRED_MEMO_SCOPES: usize = 64;

const REQUIRED_MEMO_SCOPE_CAPACITY: usize = 8192;

struct RequiredMemoState {
    caches: Vec<Cache<AlphaMemoKey, (Value, Term)>>,
    protocol: AlphaMemoProtocol,
    hits: usize,
    misses: usize,
    invalidations: usize,
}

impl RequiredMemoState {
    fn new() -> Self {
        Self {
            caches: Vec::new(),
            protocol: AlphaMemoProtocol,
            hits: 0,
            misses: 0,
            invalidations: 0,
        }
    }

    fn cache_for_scope(&mut self, scope: Scope) -> &mut Cache<AlphaMemoKey, (Value, Term)> {
        if let Some(pos) = self.caches.iter().position(|cache| cache.scope() == scope) {
            if pos > 0 {
                let cache = self.caches.remove(pos);
                self.caches.insert(0, cache);
            }
            return &mut self.caches[0];
        }
        if self.caches.len() >= MAX_REQUIRED_MEMO_SCOPES {
            self.caches.pop();
            self.invalidations += 1;
        }
        self.caches
            .insert(0, Cache::new(scope, REQUIRED_MEMO_SCOPE_CAPACITY));
        &mut self.caches[0]
    }
}

thread_local! {
    static REQUIRED_MEMO_CACHE: RefCell<RequiredMemoState> = RefCell::new(RequiredMemoState::new());
}

#[derive(Clone, PartialEq, Eq)]
struct SharedRequiredKey {
    scope: Scope,
    query: QueryId,
    key: AlphaMemoKey,
}

impl std::hash::Hash for SharedRequiredKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.scope.definitions.hash(state);
        self.scope.protocols.hash(state);
        self.scope.target.hash(state);
        self.query.hash(state);
        self.key.hash(state);
    }
}

struct SharedRequiredEntry {
    result: (Value, Term),
    steps_spent: u64,
}

static SHARED_REQUIRED_MEMO: std::sync::OnceLock<
    std::sync::RwLock<
        std::collections::HashMap<SharedRequiredKey, SharedRequiredEntry, RequiredHashBuildHasher>,
    >,
> = std::sync::OnceLock::new();

fn shared_required_memo() -> &'static std::sync::RwLock<
    std::collections::HashMap<SharedRequiredKey, SharedRequiredEntry, RequiredHashBuildHasher>,
> {
    SHARED_REQUIRED_MEMO.get_or_init(|| {
        std::sync::RwLock::new(std::collections::HashMap::with_hasher(
            RequiredHashBuildHasher,
        ))
    })
}

fn is_safe_memo_key_term(term: &Term, depth: usize) -> bool {
    if depth >= 64 {
        return false;
    }
    match term {
        Term::Primitive(_)
        | Term::Unit
        | Term::Bool(_)
        | Term::Char(_)
        | Term::Integer(_)
        | Term::Float(_)
        | Term::Float16(_)
        | Term::BFloat16(_)
        | Term::Float32(_)
        | Term::Float64(_)
        | Term::BitVec(_)
        | Term::String(_)
        | Term::Symbol(_)
        | Term::Runtime(_)
        | Term::ClosureContextType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType
        | Term::AnyType => true,
        Term::RuntimeField { base, .. } => is_safe_memo_key_term(base, depth + 1),
        Term::Tuple(items) | Term::TupleValue(items) | Term::ClosureContextValue(items) => items
            .iter()
            .all(|item| is_safe_memo_key_term(item, depth + 1)),
        Term::Optional(inner)
        | Term::Pointer(inner)
        | Term::Lift(inner)
        | Term::ComptimeFunction(inner)
        | Term::UnsafeFunction(inner)
        | Term::PureFunction(inner) => is_safe_memo_key_term(inner, depth + 1),
        Term::NormalFormFunction(inner, _) => is_safe_memo_key_term(inner, depth + 1),
        Term::Record(fields) | Term::RecordValue(fields) => fields
            .iter()
            .all(|(_, ty)| is_safe_memo_key_term(ty, depth + 1)),
        Term::Nominal { arguments, .. }
        | Term::NormalForm { arguments, .. }
        | Term::TraitObject { arguments, .. } => arguments
            .iter()
            .all(|arg| is_safe_memo_key_term(arg, depth + 1)),
        Term::NominalValue { ty, fields, .. } => {
            is_safe_memo_key_term(ty, depth + 1)
                && fields
                    .iter()
                    .all(|field| is_safe_memo_key_term(field, depth + 1))
        }
        Term::OptionalValue { ty, value } => {
            is_safe_memo_key_term(ty, depth + 1)
                && value
                    .as_ref()
                    .is_none_or(|v| is_safe_memo_key_term(v, depth + 1))
        }
        Term::ErrorValue { ty, label, value } => {
            is_safe_memo_key_term(ty, depth + 1)
                && label
                    .as_ref()
                    .is_none_or(|l| is_safe_memo_key_term(l, depth + 1))
                && is_safe_memo_key_term(value, depth + 1)
        }
        Term::Closure {
            environment,
            signature,
        } => {
            environment
                .iter()
                .all(|e| is_safe_memo_key_term(e, depth + 1))
                && is_safe_memo_key_term(signature, depth + 1)
        }
        Term::Computation { effects, result } => {
            effects.iter().all(|op| {
                op.arguments
                    .iter()
                    .all(|arg| is_safe_memo_key_term(arg, depth + 1))
            }) && is_safe_memo_key_term(result, depth + 1)
        }
        Term::Function { parameters, result } => {
            parameters
                .iter()
                .all(|param| is_safe_memo_key_term(&param.ty, depth + 1))
                && is_safe_memo_key_term(result, depth + 1)
        }
        Term::ErrorResult { result, errors } => {
            is_safe_memo_key_term(result, depth + 1)
                && errors
                    .iter()
                    .all(|err| is_safe_memo_key_term(err, depth + 1))
        }
        _ => false,
    }
}

fn collect_term_runtimes_and_rigids(
    root: &Term,
    runtime_ids: &mut BTreeSet<nir::RuntimeId>,
    collect_rigids: bool,
    param_owners: &std::collections::HashMap<DeclarationId, OwnerId>,
    rigid_owners: &mut BTreeSet<OwnerId>,
) {
    let mut stack = vec![root];
    while let Some(term) = stack.pop() {
        match term {
            Term::Runtime(id) => {
                runtime_ids.insert(*id);
            }
            Term::Rigid { declaration, .. } if collect_rigids => {
                if let Some(&owner) = param_owners.get(declaration) {
                    rigid_owners.insert(owner);
                }
            }
            _ => {}
        }
        let _ = term.visit_children::<std::convert::Infallible>(|child| {
            stack.push(child);
            Ok(())
        });
    }
}

fn collect_rigid_param_owners(
    root: &Term,
    param_owners: &std::collections::HashMap<DeclarationId, OwnerId>,
    out: &mut BTreeSet<OwnerId>,
) {
    let mut stack = vec![root];
    while let Some(term) = stack.pop() {
        if let Term::Rigid { declaration, .. } = term
            && let Some(&owner) = param_owners.get(declaration)
        {
            out.insert(owner);
        }
        let _ = term.visit_children::<std::convert::Infallible>(|child| {
            stack.push(child);
            Ok(())
        });
    }
}

fn push_nf_arg_exprs<'a>(arg: &'a n::NormalFormArgument, stack: &mut Vec<&'a n::Expr>) -> bool {
    let mut nf_stack = vec![arg];
    while let Some(current) = nf_stack.pop() {
        match current {
            n::NormalFormArgument::Value(e) | n::NormalFormArgument::ListSpread(e) => {
                stack.push(e);
            }
            n::NormalFormArgument::List { items, .. }
            | n::NormalFormArgument::Tuple { items, .. } => {
                nf_stack.extend(items.iter());
            }
            _ => return false,
        }
    }
    true
}

/// Verify that every function in the closed transitive `package.functions`
/// closure is a comptime function whose body contains only purely functional
/// operations (no definition building, diagnostics, attributes, traits, or
/// intrinsics). Because every transitive callee body in `package.functions`
/// is checked directly, non-`pure`-annotated comptime helpers whose transitive
/// bodies are purely functional are soundly memoizable.
fn diagnose_impure_package(package: &n::Package) -> String {
    use n::ExprKind as K;
    for f in &package.functions {
        if f.phase != n::FunctionPhase::Comptime {
            return format!("non_comptime_fn:{}", f.name);
        }
        if !is_pure_cacheable_expr_inner(&f.body, package, false) {
            let mut stack = vec![&f.body];
            let mut visited = 0usize;
            while let Some(e) = stack.pop() {
                visited += 1;
                if visited > 2048 {
                    return format!("too_large:{}", f.name);
                }
                if !is_pure_cacheable_expr_inner(e, package, false) {
                    let tag = match &e.kind {
                        K::Call { callee, .. } => {
                            let ctag = match &callee.kind {
                                K::Function(id) | K::FunctionInstance { declaration: id, .. } => {
                                    format!("Call(fn:{id})")
                                }
                                other => {
                                    let s = format!("{other:?}");
                                    format!("Call({})", s.split(&['(', '{', ' '][..]).next().unwrap_or("?"))
                                }
                            };
                            ctag
                        }
                        other => {
                            let s = format!("{other:?}");
                            s.split(&['(', '{', ' '][..]).next().unwrap_or("?").to_owned()
                        }
                    };
                    // Recurse only into children of block/if/match/let/call to find the leaf culprit
                    match &e.kind {
                        K::Block { statements, result } | K::CallPreparation { statements, result } => {
                            if let Some(r) = result {
                                stack.push(r);
                            }
                            stack.extend(statements.iter().rev());
                            continue;
                        }
                        K::If { condition, then_branch, else_branch } => {
                            if let Some(eb) = else_branch { stack.push(eb); }
                            stack.push(then_branch);
                            stack.push(condition);
                            continue;
                        }
                        K::Let { value, .. } => { stack.push(value); continue; }
                        K::Loop { body, .. } => { stack.push(body); continue; }
                        K::Match { value, arms } => {
                            for arm in arms { stack.push(&arm.body); }
                            stack.push(value);
                            continue;
                        }
                        K::Return(Some(v)) | K::Discard(v) | K::Assign { value: v, .. } => {
                            stack.push(v);
                            continue;
                        }
                        K::Call {
                            callee,
                            arguments,
                            env_arguments,
                            ..
                        } => {
                            let callee_ok = match &callee.kind {
                                K::Function(id)
                                | K::FunctionInstance {
                                    declaration: id, ..
                                } => package.functions.iter().any(|fun| {
                                    fun.declaration == *id
                                        && fun.phase == n::FunctionPhase::Comptime
                                }),
                                K::TraitMethod { .. } => true,
                                K::ComptimeFunctionInstance {
                                    declaration,
                                    inputs,
                                } if inputs.observations.is_empty() => {
                                    package.functions.iter().any(|fun| {
                                        fun.declaration == *declaration
                                            && fun.phase == n::FunctionPhase::Comptime
                                    })
                                }
                                _ => false,
                            };
                            if callee_ok {
                                stack.extend(env_arguments.iter().rev());
                                stack.extend(arguments.iter().rev().map(|a| &a.value));
                                if let K::ComptimeFunctionInstance { inputs, .. } = &callee.kind {
                                    stack.extend(inputs.arguments.iter().rev());
                                    stack.extend(inputs.statements.iter().rev());
                                }
                                continue;
                            }
                            return format!("{}:{tag}", f.name);
                        }
                        _ => return format!("{}:{tag}", f.name),
                    }
                }
            }
            return format!("unknown:{}", f.name);
        }
    }
    "none".into()
}

fn diagnose_alpha_key_failure<'a>(
    expr: &n::Expr,
    inputs: &[(n::LocalId, Term, Option<Term>)],
    live_lookup: impl Fn(n::LocalId) -> Option<&'a Value>,
    result_type: &Term,
    package: Option<&n::Package>,
) -> String {
    if !is_safe_memo_key_term(result_type, 0) {
        let s = format!("{result_type:?}");
        return format!("result_term:{}", s.split(&['(', '{', ' '][..]).next().unwrap_or("?"));
    }
    for (local, domain, value) in inputs {
        if !is_safe_memo_key_term(domain, 0) {
            let s = format!("{domain:?}");
            return format!("input_domain:{}", s.split(&['(', '{', ' '][..]).next().unwrap_or("?"));
        }
        match value {
            Some(v) => {
                if !is_safe_memo_key_term(v, 0) {
                    let s = format!("{v:?}");
                    return format!("input_val:{}", s.split(&['(', '{', ' '][..]).next().unwrap_or("?"));
                }
            }
            None => {
                if let Some(live_val) = live_lookup(*local) {
                    if let Value::Storage(_) = live_val {
                        if expr_mutates_local(expr, *local, package) {
                            return "live_val:Storage(mutated)".into();
                        }
                    } else if matches!(
                        live_val,
                        Value::Code(_)
                            | Value::Pointer(_)
                            | Value::ComptimeReference(_)
                            | Value::Description(_)
                            | Value::TypeParameter(_)
                            | Value::AbstractValue { .. }
                            | Value::IirCallable(_)
                            | Value::RuntimeTraitMethod(_)
                            | Value::Closure(_)
                    ) {
                        let s = format!("{live_val:?}");
                        let tag = s.split(&['(', '{', ' '][..]).next().unwrap_or("?");
                        return format!("live_val:{tag}");
                    }
                } else {
                    return "missing_live_input".into();
                }
            }
        }
    }
    let s = format!("{:?}", expr.kind);
    format!("expr:{}", s.split(&['(', '{', ' '][..]).next().unwrap_or("?"))
}

fn is_pure_cacheable_package(
    package: &n::Package,
    entry: DeclarationId,
    exclude_generated: bool,
) -> bool {
    package.functions.iter().all(|f| {
        f.phase == n::FunctionPhase::Comptime
            && (!exclude_generated
                || f.declaration == entry
                || f.declaration.package != u64::MAX - 1)
            && is_pure_cacheable_expr_inner(&f.body, package, false)
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn is_pure_cacheable_expr(root: &n::Expr, package: &n::Package) -> bool {
    is_pure_cacheable_expr_inner(root, package, true)
}

fn is_pure_cacheable_expr_inner(
    root: &n::Expr,
    package: &n::Package,
    require_pure_flag: bool,
) -> bool {
    use n::ExprKind as K;
    let pure_fn = |id: DeclarationId| {
        package.functions.iter().any(|function| {
            function.declaration == id
                && function.phase == n::FunctionPhase::Comptime
                && (!require_pure_flag || function.pure)
        })
    };
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(expr) = stack.pop() {
        visited += 1;
        if visited > 2048 {
            return false;
        }
        match &expr.kind {
            K::BuildStruct(_)
            | K::BuildNewtype(_)
            | K::BuildEnum(_)
            | K::PublishLocalDef { .. }
            | K::BuildMetadata { .. }
            | K::AssociatedValue { .. }
            | K::EffectResume(_)
            | K::EffectHandle { .. }
            | K::EffectRun { .. }
            | K::EffectComputation { .. }
            | K::EffectRequest { .. }
            | K::AddressOf(_)
            | K::ReadPointer(_)
            | K::WritePointer { .. }
            | K::PointerAnonymousField { .. }
            | K::PointerField { .. }
            | K::BitWritePointer { .. }
            | K::DynCast(_)
            | K::DynCall(_)
            | K::StagedValue(_)
            | K::ConstAddress { .. }
            | K::StaticAddress(_)
            | K::EmitDiagnostic(_)
            | K::CompileError(_) => return false,
            K::TraitMethod { .. } => {
                if require_pure_flag {
                    return false;
                }
            }
            K::DefinitionAttributes(value) => {
                if require_pure_flag
                    || matches!(
                        package.definition_attributes,
                        n::DefinitionAttributes::Pending(_)
                    )
                {
                    return false;
                }
                stack.push(value);
            }
            K::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                let allowed_callee = match &callee.kind {
                    K::Function(id)
                    | K::FunctionInstance {
                        declaration: id, ..
                    } => pure_fn(*id),
                    K::TraitMethod { .. } => !require_pure_flag,
                    K::ComptimeFunctionInstance {
                        declaration,
                        inputs,
                    } if !require_pure_flag && inputs.observations.is_empty() => {
                        if pure_fn(*declaration) {
                            stack.extend(inputs.statements.iter());
                            stack.extend(inputs.arguments.iter());
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if !allowed_callee {
                    return false;
                }
                stack.extend(arguments.iter().map(|arg| &arg.value));
                stack.extend(env_arguments.iter());
            }
            K::Block { statements, result } | K::CallPreparation { statements, result } => {
                stack.extend(statements.iter());
                if let Some(result) = result {
                    stack.push(result);
                }
            }
            K::If {
                condition,
                then_branch,
                else_branch,
            } => {
                stack.push(condition);
                stack.push(then_branch);
                if let Some(else_branch) = else_branch {
                    stack.push(else_branch);
                }
            }
            K::Match { value, arms } => {
                stack.push(value);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        stack.push(guard);
                    }
                    stack.push(&arm.body);
                }
            }
            K::Let { value, .. } => stack.push(value),
            K::LetPattern {
                value,
                guard,
                otherwise,
                ..
            } => {
                stack.push(value);
                if let Some(guard) = guard {
                    stack.push(guard);
                }
                if let Some(otherwise) = otherwise {
                    stack.push(otherwise);
                }
            }
            K::IntegerBinary { left, right, .. }
            | K::FloatBinary { left, right, .. }
            | K::ScalarLess(left, right)
            | K::ScalarGreater(left, right)
            | K::ScalarLessEqual(left, right)
            | K::ScalarGreaterEqual(left, right)
            | K::ScalarEqual(left, right)
            | K::TemplateEqual(left, right)
            | K::TypeEqual(left, right)
            | K::ListConcat(left, right)
            | K::TypeListIndex(left, right)
            | K::BitEqual(left, right)
            | K::BitConcat(left, right)
            | K::BitIndex(left, right)
            | K::And(left, right)
            | K::Or(left, right) => {
                stack.push(left);
                stack.push(right);
            }
            K::Tuple(items) | K::Array(items) | K::TypeList(items) => {
                stack.extend(items.iter());
            }
            K::Intrinsic { .. } => return false,
            K::Record { fields, .. }
            | K::AnonymousRecord { fields }
            | K::Variant { fields, .. } => {
                stack.extend(fields.iter());
            }
            K::Object { fields, .. } => {
                stack.extend(fields.iter());
            }
            K::Return(value) => {
                if let Some(value) = value {
                    stack.push(value);
                }
            }
            K::Loop { body, .. } => stack.push(body),
            K::Assign { value, .. }
            | K::BitAssign { value, .. }
            | K::BitUpdate { value, .. }
            | K::Not(value)
            | K::Discard(value)
            | K::UnsafeScope(value)
            | K::RequirePredicate(value)
            | K::EnsurePredicate(value)
            | K::CheckPredicate(value)
            | K::Field { value, .. }
            | K::AnonymousField { value, .. }
            | K::OptionalPresent(value)
            | K::OptionalType(value)
            | K::PointerType(value)
            | K::ErrorConvert { value, .. }
            | K::BitSlice { value, .. }
            | K::BitVecType(value)
            | K::IntegerNegate(value)
            | K::FloatNegate(value)
            | K::BitConvert(value)
            | K::NewtypeConvert(value)
            | K::Snapshot(value)
            | K::TakeBits(value)
            | K::IntegerRepresentation(value)
            | K::TryIntegerConvert(value)
            | K::PrimitiveConvert(value)
            | K::ComptimeIntegerConvert(value)
            | K::ComptimeFloatConvert(value)
            | K::ListLength(value)
            | K::TupleLen(value)
            | K::TupleElem(value)
            | K::BoundedStackBytes(value)
            | K::NewtypeRepresentation(value)
            | K::StructFieldTypes(value)
            | K::StructFieldNames(value)
            | K::RecordFieldTypes(value)
            | K::RecordFieldNames(value)
            | K::ReflectCallable(value)
            | K::TypeId(value)
            | K::TypeName(value)
            | K::EnumStructure { subject: value, .. }
            | K::ObjectQuery { subject: value, .. }
            | K::ObjectEdit { subject: value, .. }
            | K::TextQuery { subject: value, .. }
            | K::SymbolName(value)
            | K::EnumName(value)
            | K::TypeKind { operand: value, .. }
            | K::TypeQualified { operand: value, .. }
            | K::TypeNotSized { operand: value }
            | K::TypeLayout { operand: value, .. }
            | K::NamedField { value, .. }
            | K::ConstructStruct { fields: value }
            | K::EnumVariantIndex(value)
            | K::StructFieldSpans(value)
            | K::StructFieldAttributes(value)
            | K::RecordFieldSpans(value)
            | K::DeclarationSpan(value)
            | K::EnumVariantSpans(value)
            | K::EnumVariantAttributes(value)
            | K::EnumVariantFieldSpans(value)
            | K::ComptimeEnumVariantIndex(value)
            | K::ComptimeEnumVariantFieldValues(value) => stack.push(value),
            K::TypeHasField {
                subject: a,
                field: b,
            }
            | K::TypeFieldType {
                subject: a,
                field: b,
            }
            | K::StructFieldType {
                subject: a,
                field: b,
            }
            | K::FieldPtr {
                pointer: a,
                field: b,
            }
            | K::FieldValue { value: a, field: b }
            | K::ConstructEnum {
                variant: a,
                fields: b,
            }
            | K::TupleAppend {
                tuple: a,
                element: b,
            } => {
                stack.push(a);
                stack.push(b);
            }
            K::BitWindow {
                value, start, end, ..
            }
            | K::EnumVariantFieldPtr {
                pointer: value,
                variant: start,
                field: end,
            }
            | K::VariantFieldType {
                subject: value,
                variant: start,
                field: end,
            }
            | K::ComptimeFieldEntry {
                value,
                field: start,
                ty: end,
            } => {
                stack.push(value);
                stack.push(start);
                stack.push(end);
            }
            K::Literal(_)
            | K::Unit
            | K::Local(_)
            | K::TypeValue(_)
            | K::ComptimeValue(_)
            | K::Function(_)
            | K::FunctionInstance { .. }
            | K::OptionalAbsent
            | K::Break(_)
            | K::Continue(_) => {}
            K::NominalType {
                preparations,
                arguments,
                ..
            } => {
                for prep in preparations {
                    stack.push(&prep.expression);
                }
                for arg in arguments {
                    if !push_nf_arg_exprs(arg, &mut stack) {
                        return false;
                    }
                }
            }
            K::NormalFormType { arguments, .. } => {
                for arg in arguments {
                    if !push_nf_arg_exprs(arg, &mut stack) {
                        return false;
                    }
                }
            }
            K::ApplyNormalForm {
                callee, arguments, ..
            } => {
                stack.push(callee);
                for arg in arguments {
                    if !push_nf_arg_exprs(arg, &mut stack) {
                        return false;
                    }
                }
            }
            K::ComptimeFunctionInstance {
                declaration,
                inputs,
            } => {
                if !pure_fn(*declaration) {
                    return false;
                }
                stack.extend(inputs.statements.iter());
                stack.extend(inputs.arguments.iter());
            }
            K::CheckTypeAlias {
                preparations,
                arguments,
                body,
                ..
            } => {
                for prep in preparations {
                    stack.push(&prep.expression);
                }
                for arg in arguments {
                    if !push_nf_arg_exprs(arg, &mut stack) {
                        return false;
                    }
                }
                if let Some(body) = body {
                    stack.push(body);
                }
            }
            K::WithTypeInputs {
                preparations,
                arguments,
                body,
                ..
            } => {
                for prep in preparations {
                    stack.push(&prep.expression);
                }
                for arg in arguments {
                    if !push_nf_arg_exprs(arg, &mut stack) {
                        return false;
                    }
                }
                stack.push(body);
            }
            K::FunctionType { parameters, .. } | K::TraitObjectType { arguments: parameters, .. } => {
                stack.extend(parameters.iter());
            }
            K::FunctionResultType { signature, result } => {
                stack.push(signature);
                stack.push(result);
            }
            K::PlannedFunctionInstance { .. }
            | K::Closure { .. }
            | K::ClosureType { .. }
            | K::ImplicitQuery { .. }
            | K::MemoryCellView(_)
            | K::MemoryRefCellView { .. }
            | K::MemoryViewRoot(_)
            | K::MemoryViewUnion(_)
            | K::MemoryViewEmpty
            | K::MemoryStrView(_)
            | K::MemoryAddrPtr(_)
            | K::MemoryEffectAtomic { .. }
            | K::MemoryEffectJoin(_, _)
            | K::MemorySeparated(_, _)
            | K::AssertReachability { .. } => return false,
        }
    }
    true
}

#[cfg(test)]
fn canonical_required_body(expr: &n::Expr) -> Option<String> {
    use n::ExprKind as K;
    use std::fmt::Write as _;

    fn write_expr(expr: &n::Expr, out: &mut String, depth: usize) -> Option<()> {
        if depth >= 64 || out.len() > 16_384 {
            return None;
        }
        match &expr.kind {
            K::Block { statements, result } | K::CallPreparation { statements, result }
                if statements.is_empty() =>
            {
                if let Some(inner) = result {
                    return write_expr(inner, out, depth + 1);
                }
                out.push_str("(unit)");
            }
            K::Block { statements, result } | K::CallPreparation { statements, result } => {
                let _ = write!(out, "(block (ty {})", expr.ty);
                for stmt in statements {
                    out.push(' ');
                    write_expr(stmt, out, depth + 1)?;
                }
                if let Some(inner) = result {
                    out.push_str(" (res ");
                    write_expr(inner, out, depth + 1)?;
                    out.push(')');
                }
                out.push(')');
            }
            K::Call {
                parameter_bindings,
                callee,
                arguments,
                env_arguments,
            } if env_arguments.is_empty() => {
                let _ = write!(out, "(call (ty {}) (bindings", expr.ty);
                for b in parameter_bindings {
                    let _ = write!(out, " {}:{}", b.owner, b.index);
                }
                out.push_str(") ");
                write_expr(callee, out, depth + 1)?;
                for arg in arguments {
                    let _ = write!(
                        out,
                        " (arg {} {} {} ",
                        arg.parameter, arg.is_default, arg.passing
                    );
                    write_expr(&arg.value, out, depth + 1)?;
                    out.push(')');
                }
                out.push(')');
            }
            K::Function(id) => {
                let _ = write!(out, "(fn {id} {})", expr.ty);
            }
            K::FunctionInstance {
                declaration,
                arguments,
            } => {
                let _ = write!(out, "(fn-inst {declaration} (ty {})", expr.ty);
                for arg in arguments {
                    let _ = write!(out, " {arg}");
                }
                out.push(')');
            }
            K::Literal(lit) => {
                let _ = write!(out, "(lit {} {lit})", expr.ty);
            }
            K::TypeValue(ty) => {
                let _ = write!(out, "(ty-val {} {ty})", expr.ty);
            }
            K::ComptimeValue(val) => {
                let _ = write!(out, "(ct-val {} {val})", expr.ty);
            }
            K::Unit => out.push_str("(unit)"),
            K::OptionalAbsent => {
                let _ = write!(out, "(opt-none {})", expr.ty);
            }
            K::Local(local) => {
                let _ = write!(out, "(local {}:{} {})", local.owner, local.index, expr.ty);
            }
            K::Let { binding, value } => {
                let _ = write!(out, "(let {}:{} ", binding.owner, binding.index);
                write_expr(value, out, depth + 1)?;
                out.push(')');
            }
            K::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let _ = write!(out, "(if {} ", expr.ty);
                write_expr(condition, out, depth + 1)?;
                out.push(' ');
                write_expr(then_branch, out, depth + 1)?;
                if let Some(else_branch) = else_branch {
                    out.push(' ');
                    write_expr(else_branch, out, depth + 1)?;
                }
                out.push(')');
            }
            K::Tuple(items) => {
                let _ = write!(out, "(tuple {}", expr.ty);
                for item in items {
                    out.push(' ');
                    write_expr(item, out, depth + 1)?;
                }
                out.push(')');
            }
            K::Array(items) => {
                let _ = write!(out, "(array {}", expr.ty);
                for item in items {
                    out.push(' ');
                    write_expr(item, out, depth + 1)?;
                }
                out.push(')');
            }
            K::IntegerBinary { op, left, right } => {
                let _ = write!(out, "(ibin {} {op:?} ", expr.ty);
                write_expr(left, out, depth + 1)?;
                out.push(' ');
                write_expr(right, out, depth + 1)?;
                out.push(')');
            }
            K::ScalarEqual(left, right) => {
                let _ = write!(out, "(seq {} ", expr.ty);
                write_expr(left, out, depth + 1)?;
                out.push(' ');
                write_expr(right, out, depth + 1)?;
                out.push(')');
            }
            K::ScalarLess(left, right) => {
                let _ = write!(out, "(slt {} ", expr.ty);
                write_expr(left, out, depth + 1)?;
                out.push(' ');
                write_expr(right, out, depth + 1)?;
                out.push(')');
            }
            K::ScalarGreater(left, right) => {
                let _ = write!(out, "(sgt {} ", expr.ty);
                write_expr(left, out, depth + 1)?;
                out.push(' ');
                write_expr(right, out, depth + 1)?;
                out.push(')');
            }
            K::ScalarLessEqual(left, right) => {
                let _ = write!(out, "(sle {} ", expr.ty);
                write_expr(left, out, depth + 1)?;
                out.push(' ');
                write_expr(right, out, depth + 1)?;
                out.push(')');
            }
            K::ScalarGreaterEqual(left, right) => {
                let _ = write!(out, "(sge {} ", expr.ty);
                write_expr(left, out, depth + 1)?;
                out.push(' ');
                write_expr(right, out, depth + 1)?;
                out.push(')');
            }
            K::TypeEqual(left, right) => {
                let _ = write!(out, "(teq {} ", expr.ty);
                write_expr(left, out, depth + 1)?;
                out.push(' ');
                write_expr(right, out, depth + 1)?;
                out.push(')');
            }
            K::Not(value) => {
                let _ = write!(out, "(not {} ", expr.ty);
                write_expr(value, out, depth + 1)?;
                out.push(')');
            }
            _ => return None,
        }
        Some(())
    }

    let mut out = String::new();
    write_expr(expr, &mut out, 0)?;
    Some(out)
}

fn intern_function_parameters(
    params: Vec<nir::function_parameters::Declaration>,
) -> nir::SharedVec<nir::function_parameters::Declaration> {
    const MAX_INTERNED_FN_PARAMS: usize = 64;
    thread_local! {
        static INTERNED: RefCell<Vec<(u64, nir::SharedVec<nir::function_parameters::Declaration>)>> =
            const { RefCell::new(Vec::new()) };
    }
    let mut hasher = RequiredHashWriter::new();
    hasher.hash_value(&params);
    let digest = hasher.0;
    INTERNED.with(|cell| {
        if let Ok(mut entries) = cell.try_borrow_mut() {
            if let Some(pos) = entries
                .iter()
                .position(|(h, cached)| *h == digest && cached.as_slice() == params.as_slice())
            {
                let shared = entries[pos].1.clone();
                if pos > 0 {
                    let entry = entries.remove(pos);
                    entries.insert(0, entry);
                }
                return shared;
            }
            let shared = nir::SharedVec::from_vec(params);
            if entries.len() >= MAX_INTERNED_FN_PARAMS {
                entries.pop();
            }
            entries.insert(0, (digest, shared.clone()));
            return shared;
        }
        nir::SharedVec::from_vec(params)
    })
}

fn cached_declaration_paths_hash(
    paths: &std::sync::Arc<BTreeMap<DeclarationId, n::CanonicalDeclarationPath>>,
) -> u64 {
    thread_local! {
        static CACHE: std::cell::RefCell<
            Option<(
                std::sync::Arc<BTreeMap<DeclarationId, n::CanonicalDeclarationPath>>,
                u64,
            )>,
        > = const { std::cell::RefCell::new(None) };
    }
    CACHE.with(|cell| {
        if let Ok(guard) = cell.try_borrow()
            && let Some((cached_arc, cached_hash)) = guard.as_ref()
            && std::sync::Arc::ptr_eq(cached_arc, paths)
        {
            return *cached_hash;
        }
        let mut h = RequiredHashWriter::new();
        h.hash_value(paths);
        let digest = h.0;
        if let Ok(mut guard) = cell.try_borrow_mut() {
            *guard = Some((std::sync::Arc::clone(paths), digest));
        }
        digest
    })
}

fn cached_shared_vec_hash<T: std::hash::Hash + 'static>(
    slot: &'static std::thread::LocalKey<std::cell::RefCell<Vec<(nir::SharedVecKey<T>, u64)>>>,
    vec: &nir::SharedVec<T>,
) -> u64 {
    const MAX_HASH_SLOTS: usize = 8;
    slot.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            guard.retain(|(key, _)| key.is_alive());
            if let Some(pos) = guard.iter().position(|(key, _)| key.matches(vec)) {
                let digest = guard[pos].1;
                if pos > 0 {
                    let entry = guard.remove(pos);
                    guard.insert(0, entry);
                }
                return digest;
            }
        }
        let mut h = RequiredHashWriter::new();
        h.hash_value(vec);
        let digest = h.0;
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if guard.len() >= MAX_HASH_SLOTS {
                guard.pop();
            }
            guard.insert(0, (vec.weak_key(), digest));
        }
        digest
    })
}

fn scope_for_required(
    package: &n::Package,
    entry: DeclarationId,
    protocols_cfg: &Protocols,
) -> Scope {
    thread_local! {
        static EFFECTS_HASH: std::cell::RefCell<Vec<(nir::SharedVecKey<nir::effects::Declaration>, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        static NORMAL_FORMS_HASH: std::cell::RefCell<Vec<(nir::SharedVecKey<nir::normal_forms::Head>, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        static ENUMS_HASH: std::cell::RefCell<Vec<(nir::SharedVecKey<n::Enum>, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        static ALIAS_CONTRACTS_HASH: std::cell::RefCell<Vec<(nir::SharedVecKey<nir::type_aliases::Contract>, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        static NEWTYPES_HASH: std::cell::RefCell<Vec<(nir::SharedVecKey<nir::newtypes::Newtype>, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        static STRUCTS_HASH: std::cell::RefCell<Vec<(nir::SharedVecKey<n::Struct>, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        static TRAITS_HASH: std::cell::RefCell<Vec<(nir::SharedVecKey<n::Trait>, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        static IMPLS_HASH: std::cell::RefCell<Vec<(nir::SharedVecKey<n::Implementation>, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        static FN_PARAMS_HASH: std::cell::RefCell<Vec<(nir::SharedVecKey<nir::function_parameters::Declaration>, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mut defs = RequiredHashWriter::new();
    defs.hash_value(&package.observed_associated_types);
    defs.hash_value(&package.formed_nullary_nominals);
    defs.hash_value(&package.refinements);
    defs.u64(cached_shared_vec_hash(&EFFECTS_HASH, &package.effects));
    defs.hash_value(&package.runtime_function_identities);
    defs.u64(cached_shared_vec_hash(
        &FN_PARAMS_HASH,
        &package.function_parameters,
    ));
    defs.u64(cached_shared_vec_hash(
        &NORMAL_FORMS_HASH,
        &package.normal_forms,
    ));
    defs.u64(cached_shared_vec_hash(&ENUMS_HASH, &package.enums));
    defs.u64(cached_shared_vec_hash(
        &ALIAS_CONTRACTS_HASH,
        &package.alias_contracts,
    ));
    defs.u64(cached_shared_vec_hash(&NEWTYPES_HASH, &package.newtypes));
    defs.u64(cached_shared_vec_hash(&STRUCTS_HASH, &package.structs));
    for function in &package.functions {
        if function.declaration != entry {
            defs.hash_value(function);
        }
    }
    defs.hash_value(&package.statics);
    defs.hash_value(&package.definition_attributes);
    defs.hash_value(&package.member_attributes);
    defs.hash_value(&package.volatile_storage);
    defs.hash_value(&package.layout_alignments);
    defs.hash_value(&package.runtime_domains);
    defs.hash_value(&package.global_runtime_deliveries);
    defs.hash_value(&package.package_metadata);
    defs.u64(cached_declaration_paths_hash(&package.declaration_paths));

    let mut protos = RequiredHashWriter::new();
    for pkg in &protocols_cfg.builtin_implementation_packages {
        protos.u64(*pkg);
    }
    for (pkg, name) in &protocols_cfg.package_names {
        protos.u64(*pkg);
        protos.str(name);
    }
    for (pkg, version) in &protocols_cfg.package_versions {
        protos.u64(*pkg);
        protos.str(version);
    }
    for slot in [
        protocols_cfg.clone,
        protocols_cfg.copy,
        protocols_cfg.default_trait,
        protocols_cfg.drop,
        protocols_cfg.index,
        protocols_cfg.index_mut,
        protocols_cfg.space_apply,
        protocols_cfg.comptime_index,
        protocols_cfg.iterator,
        protocols_cfg.into_iterator,
        protocols_cfg.variadic_collector,
        protocols_cfg.try_variadic_collector,
        protocols_cfg.extended_variadic_collector,
        protocols_cfg.ordering,
        protocols_cfg.equality,
        protocols_cfg.comptime_ordering,
        protocols_cfg.comptime_equality,
        protocols_cfg.list_pattern,
        protocols_cfg.comptime_list_pattern,
        protocols_cfg.stable_list_pattern,
        protocols_cfg.list_pattern_endless,
        protocols_cfg.stable_list_pattern_endless,
        protocols_cfg.range_full,
        protocols_cfg.range_from,
        protocols_cfg.range_to,
        protocols_cfg.range_to_inclusive,
        protocols_cfg.range,
        protocols_cfg.range_inclusive,
        protocols_cfg.range_end,
        protocols_cfg.range_pattern,
        protocols_cfg.stable_range_pattern,
        protocols_cfg.concat,
        protocols_cfg.comptime_concat,
        protocols_cfg.concat_pattern,
        protocols_cfg.stable_concat_pattern,
        protocols_cfg.map_pattern,
        protocols_cfg.stable_map_pattern,
        protocols_cfg.struct_pattern,
        protocols_cfg.stable_struct_pattern,
        protocols_cfg.type_pattern,
        protocols_cfg.literal_into,
        protocols_cfg.implies,
        protocols_cfg.comptime_implies,
        protocols_cfg.handle_error,
        protocols_cfg.handle_effect,
        protocols_cfg.handle_capturing_effect,
        protocols_cfg.async_handle,
        protocols_cfg.deref,
        protocols_cfg.deref_mut,
        protocols_cfg.reference,
        protocols_cfg.as_cell,
        protocols_cfg.implicit_passing,
        protocols_cfg.call_context,
        protocols_cfg.call_description,
        protocols_cfg.source_span,
        protocols_cfg.splice,
        protocols_cfg.meta_list,
        protocols_cfg.tuple,
        protocols_cfg.array,
        protocols_cfg.maybe_uninit_storage,
        protocols_cfg.manually_drop_storage,
    ]
    .into_iter()
    .chain(protocols_cfg.arithmetic)
    .chain(protocols_cfg.comptime_arithmetic)
    {
        match slot {
            None => protos.byte(0),
            Some(id) => {
                protos.byte(1);
                protos.u64(id.package);
                protos.u64(u64::from(id.local));
            }
        }
    }
    for operator_slot in protocols_cfg
        .compound_arithmetic
        .into_iter()
        .chain(protocols_cfg.comptime_compound_arithmetic)
    {
        match operator_slot {
            None => protos.byte(0),
            Some(id) => {
                protos.byte(1);
                protos.u64(id.package);
                protos.u64(u64::from(id.local));
            }
        }
    }
    protos.u64(cached_shared_vec_hash(&TRAITS_HASH, &package.traits));
    protos.u64(cached_shared_vec_hash(
        &IMPLS_HASH,
        &package.implementations,
    ));
    protos.hash_value(&package.method_links);
    protos.hash_value(&package.dispatch_instances);

    let mut target = RequiredHashWriter::new();
    target.hash_value(&package.target);

    Scope {
        definitions: defs.0,
        protocols: protos.0,
        target: target.0,
    }
}

fn is_exportable_memo_result(value: &Value) -> bool {
    if matches!(value, Value::TypeParameter(_) | Value::AbstractValue { .. }) {
        return false;
    }
    let mut fuel = 100_000usize;
    value.inspect_immutable(&mut fuel).is_ok()
}

fn expr_mentions_local(root: &n::Expr, target: n::LocalId) -> bool {
    let mut fuel = 2048usize;
    let mut found = false;
    let res = nir::visit::expression_checked(root, &mut fuel, |sub, _| {
        if matches!(sub.kind, n::ExprKind::Local(id) if id == target) {
            found = true;
        }
        Ok::<(), nir::visit::Error>(())
    });
    found || res.is_err()
}

fn expr_mutates_local(root: &n::Expr, target: n::LocalId, package: Option<&n::Package>) -> bool {
    let mut visited = BTreeSet::new();
    let mut fuel = 8192usize;
    expr_mutates_local_inner(root, target, package, &mut visited, &mut fuel, 0)
}

fn expr_mutates_local_inner(
    root: &n::Expr,
    target: n::LocalId,
    package: Option<&n::Package>,
    visited: &mut BTreeSet<(DeclarationId, usize)>,
    fuel: &mut usize,
    depth: usize,
) -> bool {
    if depth >= 16 {
        return true;
    }
    let mut mutated = false;
    let res = nir::visit::expression_checked(root, fuel, |sub, fuel| {
        if mutated {
            return Ok(());
        }
        match &sub.kind {
            n::ExprKind::Assign { place, .. }
            | n::ExprKind::BitAssign { place, .. }
            | n::ExprKind::BitUpdate { place, .. }
                if place.root == target =>
            {
                mutated = true;
            }
            n::ExprKind::AddressOf(inner) if expr_mentions_local(inner, target) => {
                mutated = true;
            }
            n::ExprKind::Call {
                callee, arguments, ..
            } => {
                let callee_decl = match &callee.kind {
                    n::ExprKind::Function(id)
                    | n::ExprKind::FunctionInstance {
                        declaration: id, ..
                    }
                    | n::ExprKind::ComptimeFunctionInstance {
                        declaration: id, ..
                    } => Some(*id),
                    _ => None,
                };
                for arg in arguments {
                    if arg.passing == n::ArgumentPassing::ComptimeReference
                        && expr_mentions_local(&arg.value, target)
                    {
                        let safe_read_only = package
                            .zip(callee_decl)
                            .and_then(|(pkg, decl)| {
                                pkg.functions
                                    .iter()
                                    .find(|f| f.declaration == decl)
                                    .and_then(|f| {
                                        f.parameters
                                            .get(arg.parameter)
                                            .map(|param| (decl, f, *param))
                                    })
                            })
                            .is_some_and(|(decl, callee_fn, param_local)| {
                                if !visited.insert((decl, arg.parameter)) {
                                    // Cycle guard: assume no new mutation along recursive cycle;
                                    // any direct mutation in the cycle is still caught.
                                    return true;
                                }
                                let sub_mutates = expr_mutates_local_inner(
                                    &callee_fn.body,
                                    param_local,
                                    package,
                                    visited,
                                    fuel,
                                    depth + 1,
                                );
                                visited.remove(&(decl, arg.parameter));
                                !sub_mutates
                            });
                        if !safe_read_only {
                            mutated = true;
                            break;
                        }
                    }
                }
            }
            n::ExprKind::Closure { captures, .. } => {
                if captures.iter().any(|c| c.binding == target) {
                    mutated = true;
                }
            }
            _ => {}
        }
        Ok::<(), nir::visit::Error>(())
    });
    mutated || res.is_err()
}

#[allow(clippy::too_many_arguments)]
fn build_alpha_memo_key<'a>(
    expr: &n::Expr,
    inputs: &[(n::LocalId, Term, Option<Term>)],
    live_lookup: impl Fn(n::LocalId) -> Option<&'a Value>,
    result_type: &Term,
    package: Option<&n::Package>,
) -> Option<AlphaMemoKey> {
    use n::ExprKind as K;

    if !is_safe_memo_key_term(result_type, 0) {
        return None;
    }

    struct Builder {
        locals: Vec<(n::LocalId, u32)>,
        ops: Vec<u32>,
        terms: Vec<Term>,
        strings: Vec<String>,
    }

    impl Builder {
        fn alpha(&mut self, id: n::LocalId) -> u32 {
            if let Some(&(_, mapped)) = self.locals.iter().find(|(k, _)| *k == id) {
                return mapped;
            }
            let next = self.locals.len() as u32;
            self.locals.push((id, next));
            next
        }

        fn push_decl(&mut self, id: DeclarationId) {
            self.ops.push(id.package as u32);
            self.ops.push((id.package >> 32) as u32);
            self.ops.push(id.local);
        }

        fn push_u64(&mut self, v: u64) {
            self.ops.push(v as u32);
            self.ops.push((v >> 32) as u32);
        }

        fn push_term(&mut self, ty: &Term) -> Option<()> {
            if !is_safe_memo_key_term(ty, 0) {
                return None;
            }
            self.terms.push(ty.clone());
            Some(())
        }

        fn push_str(&mut self, s: &str) {
            self.ops.push(s.len() as u32);
            self.strings.push(s.to_owned());
        }

        fn write_place(&mut self, place: &n::Place) {
            let root = self.alpha(place.root);
            self.ops.push(root);
            self.ops.push(place.fields.len() as u32);
            for (owner, index) in &place.fields {
                match owner {
                    n::FieldOwner::Nominal(id) => {
                        self.ops.push(1);
                        self.push_decl(*id);
                    }
                    n::FieldOwner::Anonymous => {
                        self.ops.push(0);
                    }
                }
                self.ops.push(*index as u32);
            }
        }

        fn write_pure_value(
            &mut self,
            value: &Value,
            depth: usize,
            allow_storage: bool,
        ) -> Option<()> {
            if depth >= 64 || self.ops.len() > 8192 {
                return None;
            }
            match value {
                Value::Unit => {
                    self.ops.push(1);
                    Some(())
                }
                Value::Bool(b) => {
                    self.ops.push(2);
                    self.ops.push(u32::from(*b));
                    Some(())
                }
                Value::Char(c) => {
                    self.ops.push(3);
                    self.ops.push(*c as u32);
                    Some(())
                }
                Value::SignedInteger(v) => {
                    self.ops.push(4);
                    let bits = *v as u128;
                    self.push_u64(bits as u64);
                    self.push_u64((bits >> 64) as u64);
                    Some(())
                }
                Value::UnsignedInteger(v) => {
                    self.ops.push(5);
                    self.push_u64(*v as u64);
                    self.push_u64((*v >> 64) as u64);
                    Some(())
                }
                Value::Float16(v) => {
                    self.ops.push(6);
                    self.ops.push(u32::from(*v));
                    Some(())
                }
                Value::BFloat16(v) => {
                    self.ops.push(7);
                    self.ops.push(u32::from(*v));
                    Some(())
                }
                Value::Float32(v) => {
                    self.ops.push(8);
                    self.ops.push(*v);
                    Some(())
                }
                Value::Float64(v) => {
                    self.ops.push(9);
                    self.push_u64(*v);
                    Some(())
                }
                Value::Integer(int) => {
                    self.ops.push(10);
                    self.ops.push(u32::from(int.is_negative()));
                    let limbs = int.limbs();
                    self.ops.push(limbs.len() as u32);
                    self.ops.extend_from_slice(limbs);
                    Some(())
                }
                Value::BitVec(bv) => {
                    self.ops.push(11);
                    self.ops.push(bv.width() as u32);
                    let words = bv.words();
                    self.ops.push(words.len() as u32);
                    self.ops.extend_from_slice(words);
                    Some(())
                }
                Value::Float(dec) => {
                    self.ops.push(12);
                    self.ops.push(u32::from(dec.is_negative()));
                    self.push_str(dec.digits());
                    let exp = dec.exponent();
                    self.ops.push(u32::from(exp.is_negative()));
                    let limbs = exp.limbs();
                    self.ops.push(limbs.len() as u32);
                    self.ops.extend_from_slice(limbs);
                    Some(())
                }
                Value::String(s) => {
                    self.ops.push(13);
                    self.push_str(s);
                    Some(())
                }
                Value::Symbol(s) => {
                    self.ops.push(14);
                    self.push_str(s);
                    Some(())
                }
                Value::Type(ty) => {
                    self.ops.push(15);
                    self.push_term(ty)
                }
                Value::NormalForm { term, ty } => {
                    self.ops.push(16);
                    self.push_term(term)?;
                    self.push_term(ty)
                }
                Value::Optional { ty, value } => {
                    self.ops.push(17);
                    self.push_term(ty)?;
                    self.ops.push(u32::from(value.is_some()));
                    if let Some(inner) = value {
                        self.write_pure_value(inner, depth + 1, allow_storage)?;
                    }
                    Some(())
                }
                Value::ErrorResult { ty, error, value } => {
                    self.ops.push(18);
                    self.push_term(ty)?;
                    match error {
                        None => self.ops.push(0),
                        Some(idx) => {
                            self.ops.push(1);
                            self.ops.push(*idx as u32);
                        }
                    }
                    self.write_pure_value(value, depth + 1, allow_storage)
                }
                Value::Tuple(items) => {
                    self.ops.push(19);
                    self.ops.push(items.len() as u32);
                    for item in items {
                        self.write_pure_value(item, depth + 1, allow_storage)?;
                    }
                    Some(())
                }
                Value::Array { ty, values } => {
                    self.ops.push(20);
                    self.push_term(ty)?;
                    self.ops.push(values.len() as u32);
                    for item in values {
                        self.write_pure_value(item, depth + 1, allow_storage)?;
                    }
                    Some(())
                }
                Value::List { ty, values } => {
                    self.ops.push(21);
                    self.push_term(ty)?;
                    self.ops.push(values.len() as u32);
                    for item in values.iter() {
                        self.write_pure_value(item, depth + 1, allow_storage)?;
                    }
                    Some(())
                }
                Value::AnonymousRecord(fields) => {
                    self.ops.push(22);
                    self.ops.push(fields.len() as u32);
                    for (name, field) in fields {
                        self.push_str(name);
                        self.write_pure_value(field, depth + 1, allow_storage)?;
                    }
                    Some(())
                }
                Value::Record {
                    arguments,
                    declaration,
                    fields,
                } => {
                    self.ops.push(23);
                    self.push_decl(*declaration);
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.push_term(arg)?;
                    }
                    self.ops.push(fields.len() as u32);
                    for field in fields {
                        self.write_pure_value(field, depth + 1, allow_storage)?;
                    }
                    Some(())
                }
                Value::Variant {
                    arguments,
                    declaration,
                    index,
                    fields,
                } => {
                    self.ops.push(24);
                    self.push_decl(*declaration);
                    self.ops.push(*index as u32);
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.push_term(arg)?;
                    }
                    self.ops.push(fields.len() as u32);
                    for field in fields {
                        self.write_pure_value(field, depth + 1, allow_storage)?;
                    }
                    Some(())
                }
                Value::Newtype { ty, value } => {
                    self.ops.push(25);
                    self.push_term(ty)?;
                    self.write_pure_value(value, depth + 1, allow_storage)
                }
                Value::Function(decl) => {
                    self.ops.push(26);
                    self.push_decl(*decl);
                    Some(())
                }
                Value::FunctionInstance {
                    declaration,
                    arguments,
                } => {
                    self.ops.push(27);
                    self.push_decl(*declaration);
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.push_term(arg)?;
                    }
                    Some(())
                }
                Value::Object(obj) => {
                    self.ops.push(28);
                    let entries = obj.entries();
                    self.ops.push(entries.len() as u32);
                    for entry in entries {
                        match entry {
                            comptime_runtime::object::Entry::Value(ov) => {
                                self.ops.push(0);
                                self.push_term(&ov.ty)?;
                                self.write_pure_value(&ov.value, depth + 1, allow_storage)?;
                            }
                            comptime_runtime::object::Entry::Property { key, value: ov } => {
                                self.ops.push(1);
                                self.push_str(key);
                                self.push_term(&ov.ty)?;
                                self.write_pure_value(&ov.value, depth + 1, allow_storage)?;
                            }
                        }
                    }
                    Some(())
                }
                Value::Storage(storage) if allow_storage => {
                    let mut fuel = 16_384u64;
                    let mut ok = false;
                    let _ = storage.inspect_owned(&mut fuel, 64, |inner, _| {
                        self.ops.push(29);
                        ok = self.write_pure_value(inner, depth + 1, true).is_some();
                    });
                    ok.then_some(())
                }
                Value::Code(_)
                | Value::Pointer(_)
                | Value::Storage(_)
                | Value::ComptimeReference(_)
                | Value::Description(_)
                | Value::TypeParameter(_)
                | Value::AbstractValue { .. }
                | Value::IirCallable(_)
                | Value::RuntimeTraitMethod(_)
                | Value::Closure(_) => None,
            }
        }

        fn write_literal(&mut self, lit: &n::Literal) -> Option<()> {
            match lit {
                n::Literal::Bool(b) => {
                    self.ops.push(1);
                    self.ops.push(u32::from(*b));
                }
                n::Literal::Char(c) => {
                    self.ops.push(2);
                    self.ops.push(*c as u32);
                }
                n::Literal::SignedInteger(v) => {
                    self.ops.push(3);
                    let bits = *v as u128;
                    self.push_u64(bits as u64);
                    self.push_u64((bits >> 64) as u64);
                }
                n::Literal::UnsignedInteger(v) => {
                    self.ops.push(4);
                    self.push_u64(*v as u64);
                    self.push_u64((*v >> 64) as u64);
                }
                n::Literal::Float16(v) => {
                    self.ops.push(5);
                    self.ops.push(u32::from(*v));
                }
                n::Literal::BFloat16(v) => {
                    self.ops.push(6);
                    self.ops.push(u32::from(*v));
                }
                n::Literal::Float32(v) => {
                    self.ops.push(7);
                    self.ops.push(*v);
                }
                n::Literal::Float64(v) => {
                    self.ops.push(8);
                    self.push_u64(*v);
                }
                n::Literal::String(s) => {
                    self.ops.push(9);
                    self.push_str(s);
                }
                n::Literal::Symbol(s) => {
                    self.ops.push(10);
                    self.push_str(s);
                }
                n::Literal::Integer(s) => {
                    self.ops.push(11);
                    self.push_str(s);
                }
                n::Literal::Float(s) => {
                    self.ops.push(12);
                    self.push_str(s);
                }
                n::Literal::BitVec { width, words } => {
                    self.ops.push(13);
                    self.ops.push(*width as u32);
                    self.ops.push(words.len() as u32);
                    self.ops.extend_from_slice(words);
                }
                _ => return None,
            }
            Some(())
        }

        fn write_pattern(&mut self, pat: &n::Pattern, depth: usize) -> Option<()> {
            if depth >= 64 || self.ops.len() > 8192 {
                return None;
            }
            match pat {
                n::Pattern::Wild => {
                    self.ops.push(1);
                    Some(())
                }
                n::Pattern::Unit => {
                    self.ops.push(2);
                    Some(())
                }
                n::Pattern::OptionalAbsent => {
                    self.ops.push(3);
                    Some(())
                }
                n::Pattern::OptionalPresent(inner) => {
                    self.ops.push(4);
                    self.write_pattern(inner, depth + 1)
                }
                n::Pattern::Binding { binding, inner } => {
                    self.ops.push(5);
                    let a = self.alpha(*binding);
                    self.ops.push(a);
                    self.write_pattern(inner, depth + 1)
                }
                n::Pattern::Observe { binding, inner } => {
                    self.ops.push(6);
                    let a = self.alpha(*binding);
                    self.ops.push(a);
                    self.write_pattern(inner, depth + 1)
                }
                n::Pattern::Tuple(items) => {
                    self.ops.push(7);
                    self.ops.push(items.len() as u32);
                    for item in items {
                        self.write_pattern(item, depth + 1)?;
                    }
                    Some(())
                }
                n::Pattern::TypeTuple(items) => {
                    self.ops.push(8);
                    self.ops.push(items.len() as u32);
                    for item in items {
                        self.write_pattern(item, depth + 1)?;
                    }
                    Some(())
                }
                n::Pattern::Record {
                    declaration,
                    fields,
                } => {
                    self.ops.push(9);
                    self.push_decl(*declaration);
                    self.ops.push(fields.len() as u32);
                    for f in fields {
                        self.write_pattern(f, depth + 1)?;
                    }
                    Some(())
                }
                n::Pattern::AnonymousRecord { names, fields } => {
                    self.ops.push(10);
                    self.ops.push(names.len() as u32);
                    for name in names {
                        self.push_str(name);
                    }
                    self.ops.push(fields.len() as u32);
                    for f in fields {
                        self.write_pattern(f, depth + 1)?;
                    }
                    Some(())
                }
                n::Pattern::Variant {
                    declaration,
                    index,
                    fields,
                } => {
                    self.ops.push(11);
                    self.push_decl(*declaration);
                    self.ops.push(*index as u32);
                    self.ops.push(fields.len() as u32);
                    for f in fields {
                        self.write_pattern(f, depth + 1)?;
                    }
                    Some(())
                }
                n::Pattern::Literal(lit) => {
                    self.ops.push(12);
                    self.write_literal(lit)
                }
                n::Pattern::Or(items) => {
                    self.ops.push(13);
                    self.ops.push(items.len() as u32);
                    for item in items {
                        self.write_pattern(item, depth + 1)?;
                    }
                    Some(())
                }
                n::Pattern::ErrorResult { label, inner } => {
                    self.ops.push(14);
                    match label {
                        None => self.ops.push(0),
                        Some(ty) => {
                            self.ops.push(1);
                            self.push_term(ty)?;
                        }
                    }
                    self.write_pattern(inner, depth + 1)
                }
                n::Pattern::Guard { pattern, condition } => {
                    self.ops.push(15);
                    self.write_pattern(pattern, depth + 1)?;
                    self.write_expr(condition, depth + 1)
                }
                n::Pattern::NominalType {
                    declaration,
                    fields,
                } => {
                    self.ops.push(16);
                    self.push_decl(*declaration);
                    self.ops.push(fields.len() as u32);
                    for f in fields {
                        self.write_pattern(f, depth + 1)?;
                    }
                    Some(())
                }
                n::Pattern::NormalForm { head, arguments } => {
                    self.ops.push(17);
                    self.push_decl(*head);
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.write_pattern(arg, depth + 1)?;
                    }
                    Some(())
                }
                n::Pattern::Then { first, value, next } => {
                    self.ops.push(18);
                    self.write_pattern(first, depth + 1)?;
                    self.write_expr(value, depth + 1)?;
                    self.write_pattern(next, depth + 1)
                }
                n::Pattern::Remap { pattern, bindings } => {
                    self.ops.push(19);
                    self.write_pattern(pattern, depth + 1)?;
                    self.ops.push(bindings.len() as u32);
                    for &(from, to) in bindings {
                        let a = self.alpha(from);
                        let b = self.alpha(to);
                        self.ops.push(a);
                        self.ops.push(b);
                    }
                    Some(())
                }
                n::Pattern::CodeEvidence { .. } => None,
            }
        }

        fn push_nf_arg(&mut self, arg: &n::NormalFormArgument, depth: usize) -> Option<()> {
            if depth >= 64 || self.ops.len() > 8192 {
                return None;
            }
            match arg {
                n::NormalFormArgument::Value(e) => {
                    self.ops.push(1);
                    self.write_expr(e, depth + 1)
                }
                n::NormalFormArgument::ListSpread(e) => {
                    self.ops.push(2);
                    self.write_expr(e, depth + 1)
                }
                n::NormalFormArgument::List { items, .. } => {
                    self.ops.push(3);
                    self.ops.push(items.len() as u32);
                    for item in items {
                        self.push_nf_arg(item, depth + 1)?;
                    }
                    Some(())
                }
                n::NormalFormArgument::Tuple { items, .. } => {
                    self.ops.push(4);
                    self.ops.push(items.len() as u32);
                    for item in items {
                        self.push_nf_arg(item, depth + 1)?;
                    }
                    Some(())
                }
                _ => None,
            }
        }

        fn write_expr(&mut self, expr: &n::Expr, depth: usize) -> Option<()> {
            if depth >= 64 || self.ops.len() > 8192 {
                return None;
            }
            match &expr.kind {
                K::Block { statements, result } | K::CallPreparation { statements, result }
                    if statements.is_empty() =>
                {
                    if let Some(inner) = result {
                        return self.write_expr(inner, depth + 1);
                    }
                    self.ops.push(1);
                    self.push_term(&expr.ty)?;
                    Some(())
                }
                K::Block { statements, result } | K::CallPreparation { statements, result } => {
                    self.ops.push(2);
                    self.push_term(&expr.ty)?;
                    self.ops.push(statements.len() as u32);
                    for stmt in statements {
                        self.write_expr(stmt, depth + 1)?;
                    }
                    self.ops.push(u32::from(result.is_some()));
                    if let Some(inner) = result {
                        self.write_expr(inner, depth + 1)?;
                    }
                    Some(())
                }
                K::Call {
                    parameter_bindings,
                    callee,
                    arguments,
                    env_arguments,
                } if env_arguments.is_empty() => {
                    self.ops.push(3);
                    self.push_term(&expr.ty)?;
                    self.ops.push(parameter_bindings.len() as u32);
                    for &b in parameter_bindings {
                        let a = self.alpha(b);
                        self.ops.push(a);
                    }
                    self.write_expr(callee, depth + 1)?;
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.ops.push(arg.parameter as u32);
                        self.ops.push(u32::from(arg.is_default));
                        self.ops.push(match arg.passing {
                            n::ArgumentPassing::Value => 0,
                            n::ArgumentPassing::ComptimeReference => 1,
                            n::ArgumentPassing::ComptimeReferenceNoRebind => 2,
                        });
                        self.write_expr(&arg.value, depth + 1)?;
                    }
                    Some(())
                }
                K::Function(id) => {
                    self.ops.push(4);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*id);
                    Some(())
                }
                K::FunctionInstance {
                    declaration,
                    arguments,
                } => {
                    self.ops.push(5);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*declaration);
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.push_term(arg)?;
                    }
                    Some(())
                }
                K::ComptimeFunctionInstance {
                    declaration,
                    inputs,
                } if inputs.observations.is_empty() => {
                    self.ops.push(6);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*declaration);
                    self.ops.push(inputs.statements.len() as u32);
                    for stmt in &inputs.statements {
                        self.write_expr(stmt, depth + 1)?;
                    }
                    self.ops.push(inputs.arguments.len() as u32);
                    for arg in &inputs.arguments {
                        self.write_expr(arg, depth + 1)?;
                    }
                    Some(())
                }
                K::Literal(lit) => {
                    self.ops.push(7);
                    self.push_term(&expr.ty)?;
                    match lit {
                        n::Literal::Bool(b) => {
                            self.ops.push(1);
                            self.ops.push(u32::from(*b));
                        }
                        n::Literal::Char(c) => {
                            self.ops.push(2);
                            self.ops.push(*c as u32);
                        }
                        n::Literal::SignedInteger(v) => {
                            self.ops.push(3);
                            let bits = *v as u128;
                            self.push_u64(bits as u64);
                            self.push_u64((bits >> 64) as u64);
                        }
                        n::Literal::UnsignedInteger(v) => {
                            self.ops.push(4);
                            self.push_u64(*v as u64);
                            self.push_u64((*v >> 64) as u64);
                        }
                        n::Literal::Float16(v) => {
                            self.ops.push(5);
                            self.ops.push(u32::from(*v));
                        }
                        n::Literal::BFloat16(v) => {
                            self.ops.push(6);
                            self.ops.push(u32::from(*v));
                        }
                        n::Literal::Float32(v) => {
                            self.ops.push(7);
                            self.ops.push(*v);
                        }
                        n::Literal::Float64(v) => {
                            self.ops.push(8);
                            self.push_u64(*v);
                        }
                        n::Literal::String(s) => {
                            self.ops.push(9);
                            self.push_str(s);
                        }
                        n::Literal::Symbol(s) => {
                            self.ops.push(10);
                            self.push_str(s);
                        }
                        n::Literal::Integer(s) => {
                            self.ops.push(11);
                            self.push_str(s);
                        }
                        n::Literal::Float(s) => {
                            self.ops.push(12);
                            self.push_str(s);
                        }
                        n::Literal::BitVec { width, words } => {
                            self.ops.push(13);
                            self.ops.push(*width as u32);
                            self.ops.push(words.len() as u32);
                            self.ops.extend_from_slice(words);
                        }
                        _ => return None,
                    }
                    Some(())
                }
                K::TypeValue(ty) => {
                    self.ops.push(8);
                    self.push_term(&expr.ty)?;
                    self.push_term(ty)?;
                    Some(())
                }
                K::ComptimeValue(val) => {
                    self.ops.push(9);
                    self.push_term(&expr.ty)?;
                    self.push_term(val)?;
                    Some(())
                }
                K::Unit => {
                    self.ops.push(10);
                    self.push_term(&expr.ty)?;
                    Some(())
                }
                K::OptionalAbsent => {
                    self.ops.push(11);
                    self.push_term(&expr.ty)?;
                    Some(())
                }
                K::OptionalPresent(inner) => {
                    self.ops.push(12);
                    self.push_term(&expr.ty)?;
                    self.write_expr(inner, depth + 1)
                }
                K::OptionalType(inner) => {
                    self.ops.push(13);
                    self.push_term(&expr.ty)?;
                    self.write_expr(inner, depth + 1)
                }
                K::Local(local) => {
                    self.ops.push(14);
                    self.push_term(&expr.ty)?;
                    let a = self.alpha(*local);
                    self.ops.push(a);
                    Some(())
                }
                K::Let { binding, value } => {
                    self.ops.push(15);
                    self.push_term(&expr.ty)?;
                    let a = self.alpha(*binding);
                    self.ops.push(a);
                    self.write_expr(value, depth + 1)
                }
                K::If {
                    condition,
                    then_branch,
                    else_branch,
                } => {
                    self.ops.push(16);
                    self.push_term(&expr.ty)?;
                    self.write_expr(condition, depth + 1)?;
                    self.write_expr(then_branch, depth + 1)?;
                    self.ops.push(u32::from(else_branch.is_some()));
                    if let Some(else_branch) = else_branch {
                        self.write_expr(else_branch, depth + 1)?;
                    }
                    Some(())
                }
                K::Tuple(items) => {
                    self.ops.push(17);
                    self.push_term(&expr.ty)?;
                    self.ops.push(items.len() as u32);
                    for item in items {
                        self.write_expr(item, depth + 1)?;
                    }
                    Some(())
                }
                K::Array(items) => {
                    self.ops.push(18);
                    self.push_term(&expr.ty)?;
                    self.ops.push(items.len() as u32);
                    for item in items {
                        self.write_expr(item, depth + 1)?;
                    }
                    Some(())
                }
                K::TypeList(items) => {
                    self.ops.push(19);
                    self.push_term(&expr.ty)?;
                    self.ops.push(items.len() as u32);
                    for item in items {
                        self.write_expr(item, depth + 1)?;
                    }
                    Some(())
                }
                K::IntegerBinary { op, left, right } => {
                    self.ops.push(20);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(op);
                    self.push_u64(h.0);
                    self.write_expr(left, depth + 1)?;
                    self.write_expr(right, depth + 1)
                }
                K::ScalarEqual(l, r) => {
                    self.ops.push(21);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::ScalarLess(l, r) => {
                    self.ops.push(22);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::ScalarGreater(l, r) => {
                    self.ops.push(23);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::ScalarLessEqual(l, r) => {
                    self.ops.push(24);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::ScalarGreaterEqual(l, r) => {
                    self.ops.push(25);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::TypeEqual(l, r) => {
                    self.ops.push(26);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::Not(v) => {
                    self.ops.push(27);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::TypeLayout { query, operand } => {
                    self.ops.push(28);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(query);
                    self.push_u64(h.0);
                    self.write_expr(operand, depth + 1)
                }
                K::TypeKind { kind, operand } => {
                    self.ops.push(29);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(kind);
                    self.push_u64(h.0);
                    self.write_expr(operand, depth + 1)
                }
                K::TypeQualified { qualifier, operand } => {
                    self.ops.push(30);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(qualifier);
                    self.push_u64(h.0);
                    self.write_expr(operand, depth + 1)
                }
                K::TypeNotSized { operand } => {
                    self.ops.push(31);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::BitVecType(operand) => {
                    self.ops.push(32);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::PointerType(operand) => {
                    self.ops.push(33);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::TypeId(operand) => {
                    self.ops.push(34);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::TypeName(operand) => {
                    self.ops.push(35);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::ListLength(operand) => {
                    self.ops.push(36);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::TypeListIndex(list, idx) => {
                    self.ops.push(37);
                    self.push_term(&expr.ty)?;
                    self.write_expr(list, depth + 1)?;
                    self.write_expr(idx, depth + 1)
                }
                K::TupleLen(operand) => {
                    self.ops.push(38);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::TupleElem(operand) => {
                    self.ops.push(39);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::TupleAppend { tuple, element } => {
                    self.ops.push(40);
                    self.push_term(&expr.ty)?;
                    self.write_expr(tuple, depth + 1)?;
                    self.write_expr(element, depth + 1)
                }
                K::NominalType {
                    preparations,
                    bindings,
                    order,
                    declaration,
                    arguments,
                } if preparations.is_empty() => {
                    self.ops.push(41);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*declaration);
                    match bindings {
                        None => self.ops.push(0),
                        Some(bs) => {
                            self.ops.push(1);
                            self.ops.push(bs.len() as u32);
                            for &b in bs {
                                let a = self.alpha(b);
                                self.ops.push(a);
                            }
                        }
                    }
                    match order {
                        None => self.ops.push(0),
                        Some(ord) => {
                            self.ops.push(1);
                            self.ops.push(ord.len() as u32);
                            for &idx in ord {
                                self.ops.push(idx as u32);
                            }
                        }
                    }
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.push_nf_arg(arg, depth + 1)?;
                    }
                    Some(())
                }
                K::NormalFormType {
                    head,
                    arguments,
                    plan,
                } if plan.is_none() => {
                    self.ops.push(42);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*head);
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.push_nf_arg(arg, depth + 1)?;
                    }
                    Some(())
                }
                K::StructFieldTypes(operand) => {
                    self.ops.push(43);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::StructFieldNames(operand) => {
                    self.ops.push(44);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::TypeFieldType { subject, field } => {
                    self.ops.push(45);
                    self.push_term(&expr.ty)?;
                    self.write_expr(subject, depth + 1)?;
                    self.write_expr(field, depth + 1)
                }
                K::StructFieldType { subject, field } => {
                    self.ops.push(46);
                    self.push_term(&expr.ty)?;
                    self.write_expr(subject, depth + 1)?;
                    self.write_expr(field, depth + 1)
                }
                K::TypeHasField { subject, field } => {
                    self.ops.push(47);
                    self.push_term(&expr.ty)?;
                    self.write_expr(subject, depth + 1)?;
                    self.write_expr(field, depth + 1)
                }
                K::EnumStructure { subject, query } => {
                    self.ops.push(48);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(query);
                    self.push_u64(h.0);
                    self.write_expr(subject, depth + 1)
                }
                K::SymbolName(operand) => {
                    self.ops.push(49);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::EnumName(operand) => {
                    self.ops.push(50);
                    self.push_term(&expr.ty)?;
                    self.write_expr(operand, depth + 1)
                }
                K::And(l, r) => {
                    self.ops.push(51);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::Or(l, r) => {
                    self.ops.push(52);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::Object { names, fields } => {
                    self.ops.push(53);
                    self.push_term(&expr.ty)?;
                    self.ops.push(names.len() as u32);
                    for name in names {
                        match name {
                            None => self.ops.push(0),
                            Some(s) => {
                                self.ops.push(1);
                                self.push_str(s);
                            }
                        }
                    }
                    self.ops.push(fields.len() as u32);
                    for field in fields {
                        self.write_expr(field, depth + 1)?;
                    }
                    Some(())
                }
                K::ObjectQuery { subject, query } => {
                    self.ops.push(54);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(query);
                    self.push_u64(h.0);
                    self.write_expr(subject, depth + 1)
                }
                K::ObjectEdit { subject, operation } => {
                    self.ops.push(55);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(operation);
                    self.push_u64(h.0);
                    self.write_expr(subject, depth + 1)
                }
                K::TextQuery { subject, query } => {
                    self.ops.push(56);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(query);
                    self.push_u64(h.0);
                    self.write_expr(subject, depth + 1)
                }
                K::Record {
                    declaration,
                    fields,
                } => {
                    self.ops.push(57);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*declaration);
                    self.ops.push(fields.len() as u32);
                    for field in fields {
                        self.write_expr(field, depth + 1)?;
                    }
                    Some(())
                }
                K::AnonymousRecord { fields } => {
                    self.ops.push(58);
                    self.push_term(&expr.ty)?;
                    self.ops.push(fields.len() as u32);
                    for field in fields {
                        self.write_expr(field, depth + 1)?;
                    }
                    Some(())
                }
                K::Variant {
                    declaration,
                    index,
                    fields,
                } => {
                    self.ops.push(59);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*declaration);
                    self.ops.push(*index as u32);
                    self.ops.push(fields.len() as u32);
                    for field in fields {
                        self.write_expr(field, depth + 1)?;
                    }
                    Some(())
                }
                K::Field {
                    value,
                    declaration,
                    index,
                } => {
                    self.ops.push(60);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*declaration);
                    self.ops.push(*index as u32);
                    self.write_expr(value, depth + 1)
                }
                K::AnonymousField { value, name, index } => {
                    self.ops.push(61);
                    self.push_term(&expr.ty)?;
                    self.push_str(name);
                    self.ops.push(*index as u32);
                    self.write_expr(value, depth + 1)
                }
                K::NamedField { value, name } => {
                    self.ops.push(62);
                    self.push_term(&expr.ty)?;
                    self.push_str(name);
                    self.write_expr(value, depth + 1)
                }
                K::TraitMethod {
                    method_arguments,
                    interface_arguments,
                    interface,
                    member,
                    subject,
                } => {
                    self.ops.push(63);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*interface);
                    self.push_decl(*member);
                    self.push_term(subject)?;
                    self.ops.push(interface_arguments.len() as u32);
                    for arg in interface_arguments {
                        self.push_term(arg)?;
                    }
                    self.ops.push(method_arguments.len() as u32);
                    for arg in method_arguments {
                        self.push_term(arg)?;
                    }
                    Some(())
                }
                K::ListConcat(l, r) => {
                    self.ops.push(64);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::TemplateEqual(l, r) => {
                    self.ops.push(65);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::IntegerNegate(v) => {
                    self.ops.push(66);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::FloatNegate(v) => {
                    self.ops.push(67);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::FloatBinary { op, left, right } => {
                    self.ops.push(68);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(op);
                    self.push_u64(h.0);
                    self.write_expr(left, depth + 1)?;
                    self.write_expr(right, depth + 1)
                }
                K::BitEqual(l, r) => {
                    self.ops.push(69);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::BitConcat(l, r) => {
                    self.ops.push(70);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::BitIndex(l, r) => {
                    self.ops.push(71);
                    self.push_term(&expr.ty)?;
                    self.write_expr(l, depth + 1)?;
                    self.write_expr(r, depth + 1)
                }
                K::BitSlice { value, start, end } => {
                    self.ops.push(72);
                    self.push_term(&expr.ty)?;
                    self.ops.push(*start as u32);
                    self.ops.push(*end as u32);
                    self.write_expr(value, depth + 1)
                }
                K::BitWindow { value, start, end } => {
                    self.ops.push(73);
                    self.push_term(&expr.ty)?;
                    self.write_expr(value, depth + 1)?;
                    self.write_expr(start, depth + 1)?;
                    self.write_expr(end, depth + 1)
                }
                K::BitConvert(v) => {
                    self.ops.push(74);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::TakeBits(v) => {
                    self.ops.push(75);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::Snapshot(v) => {
                    self.ops.push(76);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::NewtypeConvert(v) => {
                    self.ops.push(77);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::NewtypeRepresentation(v) => {
                    self.ops.push(78);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::ErrorConvert { conversion, value } => {
                    self.ops.push(79);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(conversion);
                    self.push_u64(h.0);
                    self.write_expr(value, depth + 1)
                }
                K::IntegerRepresentation(v) => {
                    self.ops.push(80);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::TryIntegerConvert(v) => {
                    self.ops.push(81);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::PrimitiveConvert(v) => {
                    self.ops.push(82);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::ComptimeIntegerConvert(v) => {
                    self.ops.push(83);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::ComptimeFloatConvert(v) => {
                    self.ops.push(84);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::RecordFieldTypes(v) => {
                    self.ops.push(85);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::RecordFieldNames(v) => {
                    self.ops.push(86);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::VariantFieldType {
                    subject,
                    variant,
                    field,
                } => {
                    self.ops.push(87);
                    self.push_term(&expr.ty)?;
                    self.write_expr(subject, depth + 1)?;
                    self.write_expr(variant, depth + 1)?;
                    self.write_expr(field, depth + 1)
                }
                K::FieldValue { value, field } => {
                    self.ops.push(88);
                    self.push_term(&expr.ty)?;
                    self.write_expr(value, depth + 1)?;
                    self.write_expr(field, depth + 1)
                }
                K::ComptimeFieldEntry { value, field, ty } => {
                    self.ops.push(89);
                    self.push_term(&expr.ty)?;
                    self.write_expr(value, depth + 1)?;
                    self.write_expr(field, depth + 1)?;
                    self.write_expr(ty, depth + 1)
                }
                K::ConstructStruct { fields } => {
                    self.ops.push(90);
                    self.push_term(&expr.ty)?;
                    self.write_expr(fields, depth + 1)
                }
                K::ConstructEnum { variant, fields } => {
                    self.ops.push(91);
                    self.push_term(&expr.ty)?;
                    self.write_expr(variant, depth + 1)?;
                    self.write_expr(fields, depth + 1)
                }
                K::EnumVariantIndex(v) => {
                    self.ops.push(92);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::ComptimeEnumVariantIndex(v) => {
                    self.ops.push(93);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::ComptimeEnumVariantFieldValues(v) => {
                    self.ops.push(94);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::Discard(v) => {
                    self.ops.push(95);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::Return(opt) => {
                    self.ops.push(96);
                    self.push_term(&expr.ty)?;
                    self.ops.push(u32::from(opt.is_some()));
                    if let Some(v) = opt {
                        self.write_expr(v, depth + 1)?;
                    }
                    Some(())
                }
                K::Loop { identity, body } => {
                    self.ops.push(97);
                    self.push_term(&expr.ty)?;
                    let a = self.alpha(*identity);
                    self.ops.push(a);
                    self.write_expr(body, depth + 1)
                }
                K::Break(id) => {
                    self.ops.push(98);
                    self.push_term(&expr.ty)?;
                    let a = self.alpha(*id);
                    self.ops.push(a);
                    Some(())
                }
                K::Continue(id) => {
                    self.ops.push(99);
                    self.push_term(&expr.ty)?;
                    let a = self.alpha(*id);
                    self.ops.push(a);
                    Some(())
                }
                K::Assign { place, value } => {
                    self.ops.push(100);
                    self.push_term(&expr.ty)?;
                    self.write_place(place);
                    self.write_expr(value, depth + 1)
                }
                K::UnsafeScope(v) => {
                    self.ops.push(101);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::FunctionType {
                    comptime,
                    comptime_parameters,
                    parameters,
                } => {
                    self.ops.push(102);
                    self.push_term(&expr.ty)?;
                    self.ops.push(u32::from(*comptime));
                    self.ops.push(comptime_parameters.len() as u32);
                    for &c in comptime_parameters {
                        self.ops.push(u32::from(c));
                    }
                    self.ops.push(parameters.len() as u32);
                    for param in parameters {
                        self.write_expr(param, depth + 1)?;
                    }
                    Some(())
                }
                K::FunctionResultType { signature, result } => {
                    self.ops.push(103);
                    self.push_term(&expr.ty)?;
                    self.write_expr(signature, depth + 1)?;
                    self.write_expr(result, depth + 1)
                }
                K::TraitObjectType {
                    interface,
                    arguments,
                } => {
                    self.ops.push(104);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*interface);
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.write_expr(arg, depth + 1)?;
                    }
                    Some(())
                }
                K::ApplyNormalForm {
                    callee,
                    input_ids,
                    arguments,
                    plan,
                } if plan.is_none() => {
                    self.ops.push(105);
                    self.push_term(&expr.ty)?;
                    self.write_expr(callee, depth + 1)?;
                    self.ops.push(input_ids.len() as u32);
                    for id in input_ids {
                        self.push_decl(*id);
                    }
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.push_nf_arg(arg, depth + 1)?;
                    }
                    Some(())
                }
                K::PlannedFunctionInstance {
                    declaration,
                    arguments,
                    plan,
                } if plan.is_none() => {
                    self.ops.push(106);
                    self.push_term(&expr.ty)?;
                    self.push_decl(*declaration);
                    self.ops.push(arguments.len() as u32);
                    for arg in arguments {
                        self.push_nf_arg(arg, depth + 1)?;
                    }
                    Some(())
                }
                K::StructFieldAttributes(v) => {
                    self.ops.push(107);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::DefinitionAttributes(v) => {
                    self.ops.push(123);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::EnumVariantAttributes(v) => {
                    self.ops.push(108);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::StructFieldSpans(v) => {
                    self.ops.push(109);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::RecordFieldSpans(v) => {
                    self.ops.push(110);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::DeclarationSpan(v) => {
                    self.ops.push(111);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::EnumVariantSpans(v) => {
                    self.ops.push(112);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::EnumVariantFieldSpans(v) => {
                    self.ops.push(113);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::ReflectCallable(v) => {
                    self.ops.push(114);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::BoundedStackBytes(v) => {
                    self.ops.push(115);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::ImplicitQuery { kind, operand } => {
                    self.ops.push(116);
                    self.push_term(&expr.ty)?;
                    let mut h = RequiredHashWriter::new();
                    h.hash_value(kind);
                    self.push_u64(h.0);
                    self.write_expr(operand, depth + 1)
                }
                K::RequirePredicate(v) => {
                    self.ops.push(117);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::EnsurePredicate(v) => {
                    self.ops.push(118);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::CheckPredicate(v) => {
                    self.ops.push(119);
                    self.push_term(&expr.ty)?;
                    self.write_expr(v, depth + 1)
                }
                K::LetPattern {
                    pattern,
                    value,
                    guard,
                    otherwise,
                } => {
                    self.ops.push(120);
                    self.push_term(&expr.ty)?;
                    self.write_pattern(pattern, depth + 1)?;
                    self.write_expr(value, depth + 1)?;
                    self.ops.push(u32::from(guard.is_some()));
                    if let Some(g) = guard {
                        self.write_expr(g, depth + 1)?;
                    }
                    self.ops.push(u32::from(otherwise.is_some()));
                    if let Some(o) = otherwise {
                        self.write_expr(o, depth + 1)?;
                    }
                    Some(())
                }
                K::Match { value, arms } => {
                    self.ops.push(121);
                    self.push_term(&expr.ty)?;
                    self.write_expr(value, depth + 1)?;
                    self.ops.push(arms.len() as u32);
                    for arm in arms {
                        self.write_pattern(&arm.pattern, depth + 1)?;
                        self.ops.push(u32::from(arm.guard.is_some()));
                        if let Some(g) = &arm.guard {
                            self.write_expr(g, depth + 1)?;
                        }
                        self.write_expr(&arm.body, depth + 1)?;
                    }
                    Some(())
                }
                K::BitAssign {
                    place,
                    storage_type,
                    start,
                    end,
                    value,
                } => {
                    self.ops.push(122);
                    self.push_term(&expr.ty)?;
                    self.write_place(place);
                    self.push_term(storage_type)?;
                    self.ops.push(*start as u32);
                    self.ops.push(*end as u32);
                    self.write_expr(value, depth + 1)
                }
                _ => None,
            }
        }
    }

    let mut builder = Builder {
        locals: Vec::with_capacity(inputs.len() + 4),
        ops: Vec::with_capacity(32),
        terms: Vec::with_capacity(8),
        strings: Vec::new(),
    };
    builder.write_expr(expr, 0)?;

    let mut ordered_inputs: Vec<(u32, &Term, Option<&Term>, n::LocalId)> =
        Vec::with_capacity(inputs.len());
    for (local, domain, value) in inputs {
        let alpha_id = builder.alpha(*local);
        ordered_inputs.push((alpha_id, domain, value.as_ref(), *local));
    }
    ordered_inputs.sort_by_key(|(id, _, _, _)| *id);

    let mut key_inputs = Vec::with_capacity(ordered_inputs.len());
    for (alpha_id, domain, value, local) in ordered_inputs {
        if !is_safe_memo_key_term(domain, 0) {
            return None;
        }
        match value {
            Some(term) => {
                if !is_safe_memo_key_term(term, 0) {
                    return None;
                }
                key_inputs.push((alpha_id, domain.clone(), Some(term.clone())));
            }
            None => {
                let live_val = live_lookup(local)?;
                let allow_storage = !expr_mutates_local(expr, local, package);
                builder.ops.push(0x4C49_5645);
                builder.ops.push(alpha_id);
                builder.write_pure_value(live_val, 0, allow_storage)?;
                key_inputs.push((alpha_id, domain.clone(), None));
            }
        }
    }

    Some(AlphaMemoKey {
        ops: builder.ops,
        terms: builder.terms,
        strings: builder.strings,
        inputs: key_inputs,
        result_type: result_type.clone(),
    })
}

fn try_memoize_pure_invocation(
    prepared: PreparedRequired,
    values: &[(n::LocalId, Value)],
    supply_attributes: bool,
    protocols: &Protocols,
    steps: &mut u64,
    span: Span,
    package_id: u64,
    identities: &crate::definitions::DefinitionIdentities,
) -> Result<
    Result<((Value, Term), crate::definitions::PublishedDefinitions), PreparedRequired>,
    Error,
> {
    if supply_attributes
        || !prepared.scope.scoped_parameters.is_empty()
        || !prepared.scope.abstract_parameters.is_empty()
        || !prepared.scope.abstract_value_parameters.is_empty()
        || !prepared.scope.invocation_assumptions.is_empty()
    {
        let _t = crate::timings::detail(if !prepared.scope.abstract_parameters.is_empty()
            || !prepared.scope.abstract_value_parameters.is_empty()
            || !prepared.scope.scoped_parameters.is_empty()
        {
            "memo.bypass_abstract_or_scoped"
        } else if supply_attributes {
            "memo.bypass_supply_attrs"
        } else {
            "memo.bypass_assumptions"
        });
        return Ok(Err(prepared));
    }
    let (query, key, scope) = {
        let package = prepared.world.package();
        if package
            .functions
            .iter()
            .any(|f| f.declaration != prepared.entry && f.phase != n::FunctionPhase::Comptime)
        {
            let _t = crate::timings::detail("memo.reject_non_pure_fn");
            return Ok(Err(prepared));
        }
        let Some(entry_fn) = package
            .functions
            .iter()
            .find(|f| f.declaration == prepared.entry)
        else {
            return Ok(Err(prepared));
        };
        if !is_pure_cacheable_package(package, prepared.entry, false) {
            let _t = crate::timings::detail("memo.reject_impure_expr");
            crate::timings::count(|| {
                let reason = diagnose_impure_package(package);
                format!("impure:{reason}")
            });
            return Ok(Err(prepared));
        }
        let live_lookup = |id: n::LocalId| values.iter().find(|(b, _)| *b == id).map(|(_, v)| v);
        let Some(key) = build_alpha_memo_key(
            &entry_fn.body,
            &prepared.inputs,
            live_lookup,
            &prepared.result_type,
            Some(package),
        ) else {
            let _t = crate::timings::detail("memo.reject_alpha_key");
            crate::timings::count(|| {
                let reason = diagnose_alpha_key_failure(
                    &entry_fn.body,
                    &prepared.inputs,
                    live_lookup,
                    &prepared.result_type,
                    Some(package),
                );
                format!("alpha_fail:{reason}")
            });
            return Ok(Err(prepared));
        };
        let scope = {
            let _t = crate::timings::detail("memo.scope_hash");
            scope_for_required(package, prepared.entry, protocols)
        };
        let mut op_hash = RequiredHashWriter::new();
        op_hash.hash_value(&key.ops);
        let query = QueryId {
            package: 0,
            declaration: prepared.entry.local,
            operation: op_hash.0 as u32,
        };
        (query, key, scope)
    };
    let mut pending_prepared = Some(prepared);
    let mut published_out = None;
    let cached = REQUIRED_MEMO_CACHE.with(|cell| {
        let Ok(mut state) = cell.try_borrow_mut() else {
            return Ok(Err(pending_prepared
                .take()
                .expect("pending prepared present on borrow contention")));
        };
        let available = usize::try_from(*steps).unwrap_or(usize::MAX);
        let mut context = Context::new(available);
        let state_ref = &mut *state;
        let _ = state_ref.cache_for_scope(scope);
        let cache = &mut state_ref.caches[0];
        let shared_key = SharedRequiredKey {
            scope,
            query,
            key: key.clone(),
        };
        let outcome = cache.query_pure_admitted(
            query,
            vec![key],
            &mut context,
            &mut state_ref.protocol,
            |_, context| {
                if let Ok(guard) = shared_required_memo().read()
                    && let Some(entry) = guard.get(&shared_key)
                {
                    let spent = usize::try_from(entry.steps_spent).unwrap_or(usize::MAX);
                    if context.remaining() >= spent {
                        let _ = context.spend::<Error>(spent);
                        let _t = crate::timings::detail("memo.shared_l2_hit");
                        return Ok((entry.result.clone(), true));
                    }
                }
                let prepared = pending_prepared
                    .take()
                    .expect("pure memo miss invokes prepared once");
                let _t = crate::timings::detail("memo.cache_miss_invoke");
                let remaining_before = context.remaining();
                let evaluated = context
                    .with_allowance(usize::MAX, |remaining| {
                        let mut eval_steps = *remaining as u64;
                        let result = prepared.invoke_publishing(
                            values.to_vec(),
                            &mut eval_steps,
                            span,
                            package_id,
                            identities.clone(),
                            None,
                        );
                        *remaining = usize::try_from(eval_steps).unwrap_or(usize::MAX);
                        result
                    })
                    .map_err(comptime_executor::Error::Evaluation)?;
                let steps_spent = remaining_before.saturating_sub(context.remaining()) as u64;
                let (result, definitions) = evaluated;
                let publish = definitions.is_empty() && is_exportable_memo_result(&result.0);
                if publish && let Ok(mut guard) = shared_required_memo().write() {
                    if guard.len() >= 32_768 {
                        guard.clear();
                    }
                    guard.insert(
                        shared_key.clone(),
                        SharedRequiredEntry {
                            result: result.clone(),
                            steps_spent,
                        },
                    );
                }
                if !definitions.is_empty() {
                    published_out = Some(definitions);
                }
                Ok((result, publish))
            },
        );
        *steps = context.remaining() as u64;
        match outcome {
            Ok(outcome) => {
                if outcome.reused {
                    state.hits += 1;
                } else {
                    state.misses += 1;
                }
                Ok(Ok((*outcome.value).clone()))
            }
            Err(comptime_executor::Error::Evaluation(err)) => Err(err),
            Err(comptime_executor::Error::BudgetExhausted) => Err(error(
                span,
                "required comptime memoization step budget exhausted",
            )),
            Err(other) => Err(error(
                span,
                format!("required comptime memoization error: {other}"),
            )),
        }
    })?;
    Ok(cached.map(|result| (result, published_out.unwrap_or_default())))
}

#[cfg(test)]
mod memoization_tests {
    use super::*;
    use crate::program::Protocols;
    use n::{ExprKind as K, Function, FunctionDeclaration, FunctionPhase, Literal, SourceRange};
    use nir::{Primitive as P, Sort};

    fn id(local: u32) -> DeclarationId {
        DeclarationId { package: 7, local }
    }

    fn fn_decl(declaration: DeclarationId, pure: bool, body: n::Expr) -> Function {
        Function {
            interface: FunctionDeclaration {
                source: SourceRange { start: 0, end: 0 },
                declaration,
                name: format!("f{}", declaration.local),
                phase: FunctionPhase::Comptime,
                inline: false,
                pure,
                is_unsafe: false,
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                type_parameters: vec![],
                requirements: vec![],
                capabilities: vec![],
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(Term::Primitive(P::Bool)),
                },
                parameters: vec![],
                env_parameters: vec![],
                defaults: vec![],
            },
            body,
            runtime_deliveries: Default::default(),
        }
    }

    #[test]
    fn required_memo_cache_hits_on_identical_pure_queries_and_invalidates_on_scope() {
        let entry = id(99);
        let helper = id(1);
        let src1 = SourceRange { start: 10, end: 20 };
        let src2 = SourceRange { start: 40, end: 50 };
        let make_call = |source| n::Expr {
            source,
            ty: Term::Primitive(P::Bool),
            kind: K::Call {
                parameter_bindings: vec![],
                callee: Box::new(n::Expr {
                    source,
                    ty: Term::Function {
                        parameters: vec![],
                        result: Box::new(Term::Primitive(P::Bool)),
                    }
                    .with_comptime_phase(true),
                    kind: K::Function(helper),
                }),
                arguments: vec![],
                env_arguments: vec![],
            },
        };
        let make_pkg = |pure: bool, helper_val: bool, target| n::Package {
            target,
            functions: vec![fn_decl(
                helper,
                pure,
                n::Expr {
                    source: SourceRange { start: 1, end: 5 },
                    ty: Term::Primitive(P::Bool),
                    kind: K::Literal(Literal::Bool(helper_val)),
                },
            )]
            .into(),
            ..Default::default()
        };

        let pkg_a = make_pkg(true, true, None);
        let pkg_b = make_pkg(true, false, None);
        let pkg_target = make_pkg(true, true, Some(nir::target::TargetData::new(64).unwrap()));
        let pkg_impure = make_pkg(false, true, None);
        let protocols = Protocols::default();

        let call_a = make_call(src1);
        let call_b = make_call(src2);
        assert!(is_pure_cacheable_expr(&call_a, &pkg_a));
        assert!(!is_pure_cacheable_expr(&call_a, &pkg_impure));
        assert_eq!(
            canonical_required_body(&call_a),
            canonical_required_body(&call_b)
        );

        let scope_a = scope_for_required(&pkg_a, entry, &protocols);
        let scope_b = scope_for_required(&pkg_b, entry, &protocols);
        let scope_target = scope_for_required(&pkg_target, entry, &protocols);
        assert_ne!(scope_a.definitions, scope_b.definitions);
        assert_ne!(scope_a.target, scope_target.target);

        let mut proto = RequiredMemoProtocol;
        let mut cache = Cache::new(scope_a, 8);
        let key = RequiredMemoKey {
            canonical_body: canonical_required_body(&call_a).unwrap(),
            inputs: vec![],
            result_type: Term::Primitive(P::Bool),
        };
        let qid = QueryId {
            package: 7,
            declaration: entry.local,
            operation: 1,
        };
        let mut ctx = Context::new(10_000);
        let first = cache
            .query_pure_admitted(qid, vec![key.clone()], &mut ctx, &mut proto, |_, _| {
                Ok(((Value::Bool(true), Term::Primitive(P::Bool)), true))
            })
            .unwrap();
        assert!(!first.reused);
        let second = cache
            .query_pure_admitted(qid, vec![key.clone()], &mut ctx, &mut proto, |_, _| {
                panic!("must hit cache on identical scope and query")
            })
            .unwrap();
        assert!(second.reused);
        assert_eq!(cache.len(), 1);

        cache.set_scope(scope_b);
        assert_eq!(cache.len(), 0);
        let third = cache
            .query_pure_admitted(qid, vec![key], &mut ctx, &mut proto, |_, _| {
                Ok(((Value::Bool(false), Term::Primitive(P::Bool)), true))
            })
            .unwrap();
        assert!(!third.reused);
        assert_eq!(third.value.0, Value::Bool(false));

        // Reordered named arguments and distinct LocalId owners must not collide.
        let make_sub_call = |first_param: usize, second_param: usize| n::Expr {
            source: src1,
            ty: Term::Primitive(P::Bool),
            kind: K::Call {
                parameter_bindings: vec![
                    n::LocalId { owner: 1, index: 0 },
                    n::LocalId { owner: 1, index: 1 },
                ],
                callee: Box::new(n::Expr {
                    source: src1,
                    ty: Term::Function {
                        parameters: vec![],
                        result: Box::new(Term::Primitive(P::Bool)),
                    }
                    .with_comptime_phase(true),
                    kind: K::Function(helper),
                }),
                arguments: vec![
                    n::CallArgument {
                        passing: n::ArgumentPassing::Value,
                        parameter: first_param,
                        value: n::Expr {
                            source: src1,
                            ty: Term::Primitive(P::Bool),
                            kind: K::Literal(Literal::Bool(true)),
                        },
                        is_default: false,
                    },
                    n::CallArgument {
                        passing: n::ArgumentPassing::Value,
                        parameter: second_param,
                        value: n::Expr {
                            source: src1,
                            ty: Term::Primitive(P::Bool),
                            kind: K::Literal(Literal::Bool(false)),
                        },
                        is_default: false,
                    },
                ],
                env_arguments: vec![],
            },
        };
        assert_ne!(
            canonical_required_body(&make_sub_call(0, 1)),
            canonical_required_body(&make_sub_call(1, 0))
        );
        let local_owner_1 = n::Expr {
            source: src1,
            ty: Term::Primitive(P::Bool),
            kind: K::Local(n::LocalId { owner: 1, index: 0 }),
        };
        let local_owner_2 = n::Expr {
            source: src1,
            ty: Term::Primitive(P::Bool),
            kind: K::Local(n::LocalId { owner: 2, index: 0 }),
        };
        assert_ne!(
            canonical_required_body(&local_owner_1),
            canonical_required_body(&local_owner_2)
        );
        let key_owner_1 = RequiredMemoKey {
            canonical_body: "body".into(),
            inputs: vec![(
                n::LocalId { owner: 1, index: 0 },
                Term::Primitive(P::Bool),
                Term::Bool(true),
            )],
            result_type: Term::Primitive(P::Bool),
        };
        let key_owner_2 = RequiredMemoKey {
            canonical_body: "body".into(),
            inputs: vec![(
                n::LocalId { owner: 2, index: 0 },
                Term::Primitive(P::Bool),
                Term::Bool(true),
            )],
            result_type: Term::Primitive(P::Bool),
        };
        assert!(key_owner_1 != key_owner_2);

        // Conservative rejection of intrinsics and helper bodies requiring data::Reader.
        let intrinsic_expr = n::Expr {
            source: src1,
            ty: Term::Primitive(P::Bool),
            kind: K::Intrinsic {
                tag: nir::intrinsics::Tag {
                    family: id(2),
                    variant: 0,
                },
                binding: None,
                inputs: vec![],
            },
        };
        assert!(!is_pure_cacheable_expr(&intrinsic_expr, &pkg_a));
        let attr_helper_pkg = n::Package {
            functions: vec![fn_decl(
                helper,
                true,
                n::Expr {
                    source: src1,
                    ty: Term::Primitive(P::Bool),
                    kind: K::DefinitionAttributes(Box::new(n::Expr {
                        source: src1,
                        ty: Term::Primitive(P::Type),
                        kind: K::TypeValue(Term::Primitive(P::U32)),
                    })),
                },
            )]
            .into(),
            ..Default::default()
        };
        assert!(
            attr_helper_pkg
                .functions
                .iter()
                .any(|f| !is_pure_cacheable_expr(&f.body, &attr_helper_pkg))
        );
        // Frozen definition attributes are pure & cacheable for package memoization;
        // Pending definition attributes remain rejected so live attribute suppliers run.
        let mut frozen_attr_pkg = attr_helper_pkg.clone();
        frozen_attr_pkg.definition_attributes =
            n::DefinitionAttributes::Frozen(std::sync::Arc::new(BTreeMap::new()));
        assert!(is_pure_cacheable_package(&frozen_attr_pkg, entry, false));
        let mut pending_attr_pkg = attr_helper_pkg.clone();
        pending_attr_pkg.definition_attributes =
            n::DefinitionAttributes::Pending(std::sync::Arc::new(BTreeSet::from([id(10)])));
        assert!(!is_pure_cacheable_package(&pending_attr_pkg, entry, false));

        // Read-only Storage passed via ComptimeReference to a non-mutating comptime helper
        // produces a valid alpha memo key, whereas a mutating helper is conservatively rejected.
        let recv_param = n::LocalId { owner: 2, index: 0 };
        let read_only_helper = fn_decl(
            id(20),
            true,
            n::Expr {
                source: src1,
                ty: Term::Primitive(P::Bool),
                kind: K::Local(recv_param),
            },
        );
        let mut read_only_helper = read_only_helper;
        read_only_helper.interface.parameters = vec![recv_param];
        let mut mutating_helper = fn_decl(
            id(21),
            false,
            n::Expr {
                source: src1,
                ty: Term::Primitive(P::Void),
                kind: K::Assign {
                    place: n::Place {
                        root: recv_param,
                        fields: vec![],
                    },
                    value: Box::new(n::Expr {
                        source: src1,
                        ty: Term::Primitive(P::Bool),
                        kind: K::Literal(Literal::Bool(false)),
                    }),
                },
            },
        );
        mutating_helper.interface.parameters = vec![recv_param];
        let helper_pkg = n::Package {
            functions: vec![read_only_helper, mutating_helper].into(),
            ..Default::default()
        };
        let storage_local = n::LocalId { owner: 3, index: 0 };
        let make_ref_call = |callee_id| n::Expr {
            source: src1,
            ty: Term::Primitive(P::Bool),
            kind: K::Call {
                parameter_bindings: vec![recv_param],
                callee: Box::new(n::Expr {
                    source: src1,
                    ty: Term::Function {
                        parameters: vec![nir::Parameter {
                            sort: Sort::ComptimeValue,
                            ty: Term::Primitive(P::Bool),
                        }],
                        result: Box::new(Term::Primitive(P::Bool)),
                    }
                    .with_comptime_phase(true),
                    kind: K::Function(callee_id),
                }),
                arguments: vec![n::CallArgument {
                    passing: n::ArgumentPassing::ComptimeReference,
                    parameter: 0,
                    value: n::Expr {
                        source: src1,
                        ty: Term::Primitive(P::Bool),
                        kind: K::Local(storage_local),
                    },
                    is_default: false,
                }],
                env_arguments: vec![],
            },
        };
        assert!(!expr_mutates_local(
            &make_ref_call(id(20)),
            storage_local,
            Some(&helper_pkg),
        ));
        assert!(expr_mutates_local(
            &make_ref_call(id(21)),
            storage_local,
            Some(&helper_pkg),
        ));
        let _ = Sort::Type;
    }
}
