//! Source Eq/Hash execution with shared code but fresh values and results.
//! The query cache owner establishes immutability, purity and equality-compatible
//! reuse. Typed immutable snapshots do not enable global memoization.
use comptime_executor::{Context, Error, KeyProtocol};
use comptime_interpretor::{Budget, Interpreter, Value};
use elaboration::{
    key_protocols::{Operation, Selected},
    materialization::{ClosedDeclarations, DeclarationSnapshot, DeclarationSource},
    ptc,
};
use intrinsic::LangItems;
use nir::{
    Term,
    program::{Package, TypePredicate},
};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// A checked immutable value belonging to one prepared protocol world. No
/// structural Eq/Hash implementation: source protocols retain that authority.
#[derive(Clone)]
pub struct Snapshot {
    value: Arc<Value>,
    expanded_size: usize,
    ty: Arc<Term>,
    owner: Arc<()>,
}

impl Snapshot {
    pub(crate) fn expanded_size(&self) -> usize {
        self.expanded_size
    }

    pub fn value(&self) -> &Value {
        &self.value
    }

    pub fn ty(&self) -> &Term {
        &self.ty
    }
}

impl std::fmt::Display for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(comptime-snapshot (type {}) (value {}))",
            self.ty, self.value
        )
    }
}

pub struct Protocol {
    binding: Binding,
    execution: Execution,
}

struct Execution {
    code: comptime_interpretor::CodeSession,
    stats: crate::invocation::InvocationStats,
}

struct Binding {
    owner: Arc<()>,
    subject: Arc<Term>,
    declarations: ClosedDeclarations,
    eq: Selected,
    hash: Selected,
    budget: ptc::Budget,
}

impl Protocol {
    /// Bind both operations and prove their declared type capabilities.
    /// Transitive method dependencies are selected at the actual invocation.
    /// The supplied package must have passed ordinary source contract checking.
    /// Capture and both method preparations share one construction allowance.
    pub fn prepare(
        package: &Package,
        items: &LangItems,
        subject: &Term,
        budget: ptc::Budget,
    ) -> Result<Self, String> {
        let mut remaining = budget.steps;
        let source = if subject_involves_type(package, subject) {
            DeclarationSource::Borrowed(package)
                .retain_declarations(&mut remaining)
                .map_err(|error| format!("key source retention budget exhausted: {error:?}"))?
        } else {
            remaining = remaining.checked_sub(1).ok_or_else(|| {
                format!(
                    "key source retention budget exhausted: {:?}",
                    nir::copy_budget::CopyBudgetExhausted::Steps
                )
            })?;
            let mut seed_decls = Vec::new();
            for item in [intrinsic::LangItem::Eq, intrinsic::LangItem::Hash] {
                if let Some(intrinsic::LangItemDef::UserDef(id)) = items.get(item) {
                    seed_decls.push(id);
                }
            }
            let seeds = nir::reachable::Seeds {
                declarations: &seed_decls,
                runtime_ids: &[],
                terms: &[subject],
                expressions: &[],
                include_package_zero: false,
                programs: None,
            };
            let pruned = nir::copy_budget::clone_reachable_declaration_source(
                package,
                &seeds,
                &mut remaining,
            )
            .map_err(|error| format!("key source retention budget exhausted: {error:?}"))?;
            DeclarationSnapshot::new(Arc::new(pruned))
        };
        Self::prepare_in_source_metered(source, items, subject, budget, &mut remaining)
    }

    /// Reuse the owning source directory across protocol bindings. Each binding
    /// still owns a distinct value-admission token and fresh execution state.
    /// Selection and execution use the declaration view of that exact snapshot.
    pub fn prepare_in_source(
        source: DeclarationSnapshot,
        items: &LangItems,
        subject: &Term,
        budget: ptc::Budget,
    ) -> Result<Self, String> {
        Self::prepare_in_source_metered(source, items, subject, budget, &mut { budget.steps })
    }

    /// Return actual construction work to the caller. `budget` separately
    /// retains the per-query limits used by later method invocations.
    pub fn prepare_in_source_metered(
        source: DeclarationSnapshot,
        items: &LangItems,
        subject: &Term,
        budget: ptc::Budget,
        remaining: &mut usize,
    ) -> Result<Self, String> {
        let session = comptime_interpretor::CodeSession::new(source.package().clone());
        Self::prepare_in_source_with_session_metered(
            source, items, subject, budget, remaining, &session,
        )
    }

    /// Share source admission across sibling protocols and the enclosing call,
    /// while retaining this binding's separate values and executable code.
    pub(crate) fn prepare_in_source_with_session_metered(
        source: DeclarationSnapshot,
        items: &LangItems,
        subject: &Term,
        budget: ptc::Budget,
        remaining: &mut usize,
        session: &comptime_interpretor::CodeSession,
    ) -> Result<Self, String> {
        let mut work = ptc::Budget {
            steps: budget.steps.min(*remaining),
            ..budget
        };
        let before = work.steps;
        let prepared = (|| {
            let package = source.package();
            let declarations = source
                .closed(&mut work)
                .map_err(|error| format!("key declaration preparation: {error}"))?;
            let world = declarations.capabilities();
            let eq = crate::protocols::select_comptime_key_metered(
                package,
                &world,
                items,
                subject,
                Operation::Eq,
                &mut work,
            )?;
            let hash = crate::protocols::select_comptime_key_metered(
                package,
                &world,
                items,
                subject,
                Operation::Hash,
                &mut work,
            )?;
            for method in [&eq, &hash] {
                for capability in &method.capabilities {
                    for term in
                        std::iter::once(&capability.subject).chain(&capability.interface_arguments)
                    {
                        nir::copy_budget::charge_type_substitution(term, &[], &[], &mut work.steps)
                            .map_err(|error| {
                                format!("key capability copy budget exhausted: {error:?}")
                            })?;
                    }
                    match world.check_predicate_metered(
                        &TypePredicate::Trait(capability.clone()),
                        &mut work,
                    )? {
                        ptc::Outcome::Entailed(_) => {}
                        ptc::Outcome::Unknown {
                            reason: ptc::UnknownReason::BudgetExhausted,
                            ..
                        } => return Err("comptime key capability budget exhausted".into()),
                        _ => return Err("comptime key capability is not established".into()),
                    }
                }
            }
            let subject = nir::copy_budget::clone_term(subject, &mut work.steps)
                .map_err(|error| format!("key subject retention budget exhausted: {error:?}"))?;
            Ok(Self {
                execution: Execution {
                    code: session.fork_for_source(source.package().clone()),
                    stats: Default::default(),
                },
                binding: Binding {
                    owner: Arc::new(()),
                    subject: Arc::new(subject),
                    declarations,
                    eq,
                    hash,
                    budget,
                },
            })
        })();
        *remaining -= before - work.steps;
        prepared
    }

    /// Counters from the most recent VM admission or method execution.
    pub fn last_execution_stats(&self) -> crate::invocation::InvocationStats {
        self.execution.stats
    }

    /// Snapshot a key while the source activation retains its original argument.
    pub(crate) fn admit_borrowed(
        &mut self,
        value: &Value,
        context: &mut Context,
    ) -> Result<Snapshot, Error<String>> {
        let size = self.admitted_size(value, context)?;
        context.spend::<String>(size.owned)?;
        Ok(self.snapshot(value.clone(), size.expanded))
    }

    /// Validate fresh immutable data using this protocol's source session.
    /// Code reuse never supplies the current value's admission evidence.
    pub fn admit(
        &mut self,
        value: Value,
        context: &mut Context,
    ) -> Result<Snapshot, Error<String>> {
        let size = self.admitted_size(&value, context)?;
        Ok(self.snapshot(value, size.expanded))
    }

    fn admitted_size(
        &mut self,
        value: &Value,
        context: &mut Context,
    ) -> Result<comptime_interpretor::ImmutableSize, Error<String>> {
        self.binding.run(&mut self.execution, context, |vm| {
            vm.admitted_immutable_size(value, &self.binding.subject)
        })
    }

    fn snapshot(&self, value: Value, expanded_size: usize) -> Snapshot {
        Snapshot {
            value: Arc::new(value),
            expanded_size,
            ty: self.binding.subject.clone(),
            owner: self.binding.owner.clone(),
        }
    }
}

impl Binding {
    fn invoke_streaming_hash(
        &self,
        execution: &mut Execution,
        value: &Value,
        streaming: &elaboration::key_protocols::StreamingHasher,
        context: &mut Context,
    ) -> Result<Value, Error<String>> {
        self.run(execution, context, |interpreter| {
            let size = interpreter.admitted_immutable_size(value, &self.subject)?;
            interpreter.charge_preparation(size.owned)?;
            let initial = interpreter.invoke_instantiated(streaming.init_body, vec![], vec![])?;
            let updated = interpreter.invoke_instantiated(
                self.hash.method.body,
                self.hash.method.arguments.clone(),
                vec![value.clone(), initial],
            )?;
            interpreter.invoke_instantiated(streaming.finish_body, vec![], vec![updated])
        })
    }

    fn invoke(
        &self,
        execution: &mut Execution,
        method: &Selected,
        inputs: &[&Value],
        context: &mut Context,
    ) -> Result<Value, Error<String>> {
        self.run(execution, context, |interpreter| {
            for value in inputs {
                let size = interpreter.admitted_immutable_size(value, &self.subject)?;
                interpreter.charge_preparation(size.owned)?;
            }
            interpreter.invoke_instantiated(
                method.method.body,
                method.method.arguments.clone(),
                inputs.iter().map(|v| (*v).clone()).collect(),
            )
        })
    }

    fn run<R>(
        &self,
        execution: &mut Execution,
        context: &mut Context,
        action: impl FnOnce(&mut Interpreter<'_>) -> Result<R, comptime_interpretor::Error>,
    ) -> Result<R, Error<String>> {
        let source_queries =
            elaboration::materialization::SourceInvocationQueries::in_closed(&self.declarations);
        let solver = |predicate: &TypePredicate, remaining: &mut u64| {
            source_queries.check(predicate, self.budget, remaining)
        };
        // Ordinary Type inputs become concrete only inside the invocation.
        // Resolve their method calls against this protocol's frozen source world.
        let method_resolver = |callee: &nir::program::Expr, remaining: &mut u64| {
            source_queries.resolve(callee, remaining)
        };
        let associated_resolver = |access: &nir::program::Expr, remaining: &mut u64| {
            source_queries.associated(access, remaining)
        };
        context.with_allowance(usize::MAX, |remaining| {
            let steps = u64::try_from(*remaining).unwrap_or(u64::MAX);
            let mut allowance = Budget { steps, depth: 128 };
            execution.stats = Default::default();
            let mut interpreter = Interpreter::for_comptime_resolving_in_session(
                self.declarations.source().package(),
                &mut execution.code,
                comptime_interpretor::SourceResolvers {
                    types: &solver,
                    methods: &method_resolver,
                    associated: &associated_resolver,
                },
                &mut allowance,
            )
            .map_err(|error| {
                // Failed world construction retains its reservation, just as
                // ordinary invocation does; retries cannot obtain free work.
                *remaining -= (steps - allowance.steps) as usize;
                protocol_error(error)
            })?;
            let result = interpreter.with_code_session(&mut execution.code, action);
            execution.stats = crate::invocation::InvocationStats {
                bytecode_compilations: interpreter.bytecode_compilations(),
                bytecode_invocations: interpreter.bytecode_invocations(),
            };
            *remaining -= (steps - interpreter.remaining_steps()) as usize;
            result.map_err(protocol_error)
        })
    }
}

impl KeyProtocol<Value> for Protocol {
    type Error = String;

    fn hash(&mut self, value: &Value, context: &mut Context) -> Result<u64, Error<String>> {
        let value = if let Some(streaming) = &self.binding.hash.streaming_hasher {
            self.binding
                .invoke_streaming_hash(&mut self.execution, value, streaming, context)?
        } else {
            self.binding
                .invoke(&mut self.execution, &self.binding.hash, &[value], context)?
        };
        let mut bucket = std::collections::hash_map::DefaultHasher::new();
        match value {
            Value::Integer(value) => {
                context.spend::<String>(value.bit_len().div_ceil(32).saturating_add(1))?;
                value.hash(&mut bucket);
            }
            Value::SignedInteger(value) => value.hash(&mut bucket),
            Value::UnsignedInteger(value) => value.hash(&mut bucket),
            _ => return Err(Error::Protocol("Hash returned a non-integer value".into())),
        }
        // This digest only chooses a bucket. Semantic Eq always decides a hit.
        Ok(bucket.finish())
    }

    fn equivalent(
        &mut self,
        a: &Value,
        b: &Value,
        context: &mut Context,
    ) -> Result<bool, Error<String>> {
        match self
            .binding
            .invoke(&mut self.execution, &self.binding.eq, &[a, b], context)?
        {
            Value::Bool(value) => Ok(value),
            _ => Err(Error::Protocol("Eq returned a non-Boolean value".into())),
        }
    }
}

impl KeyProtocol<Snapshot> for Protocol {
    type Error = String;

    fn hash(&mut self, value: &Snapshot, context: &mut Context) -> Result<u64, Error<String>> {
        self.check_owner(value)?;
        <Self as KeyProtocol<Value>>::hash(self, value.value(), context)
    }

    fn equivalent(
        &mut self,
        a: &Snapshot,
        b: &Snapshot,
        context: &mut Context,
    ) -> Result<bool, Error<String>> {
        self.check_owner(a)?;
        self.check_owner(b)?;
        <Self as KeyProtocol<Value>>::equivalent(self, a.value(), b.value(), context)
    }
}

impl Protocol {
    pub(crate) fn owns(&self, value: &Snapshot) -> bool {
        Arc::ptr_eq(&self.binding.owner, &value.owner)
    }

    fn check_owner(&self, value: &Snapshot) -> Result<(), Error<String>> {
        if self.owns(value) {
            Ok(())
        } else {
            Err(Error::Protocol(
                "snapshot belongs to a different prepared protocol world".into(),
            ))
        }
    }
}

fn subject_involves_type(package: &Package, subject: &Term) -> bool {
    let mut visited = std::collections::BTreeSet::new();
    let mut pending = vec![subject];
    while let Some(root) = pending.pop() {
        for term in root.structural_terms() {
            match term {
                Term::Primitive(nir::Primitive::Type) => return true,
                Term::Nominal { declaration, .. } if visited.insert(*declaration) => {
                    if let Some(s) = package
                        .structs
                        .iter()
                        .find(|s| s.declaration == *declaration)
                    {
                        for (_, ty) in &s.fields {
                            pending.push(ty);
                        }
                    } else if let Some(e) =
                        package.enums.iter().find(|e| e.declaration == *declaration)
                    {
                        for variant in &e.variants {
                            for ty in &variant.fields {
                                pending.push(ty);
                            }
                        }
                    } else if let Some(n) = package
                        .newtypes
                        .iter()
                        .find(|n| n.declaration == *declaration)
                    {
                        pending.push(&n.representation);
                    }
                }
                Term::NormalForm { head, .. } if visited.insert(*head) => {
                    if let Some(result) = package.normal_form_results.get(head) {
                        pending.push(result);
                    }
                }
                _ => {}
            }
        }
    }
    false
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(comptime-key-protocol {} {})",
            self.binding.eq, self.binding.hash
        )
    }
}

fn protocol_error(error: comptime_interpretor::Error) -> Error<String> {
    match error.kind {
        comptime_interpretor::ErrorKind::StepsExhausted => Error::BudgetExhausted,
        _ => Error::Protocol(error.to_string()),
    }
}
