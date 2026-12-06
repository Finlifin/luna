//! Immutable-world code reuse across independently budgeted invocations.
use super::*;
use std::sync::OnceLock;

#[cfg(test)]
mod phase_tests;

#[cfg(test)]
mod scoped_tests;

/// Owns the exact source or graph snapshot whose compiled code may be reused. This is
/// separate from result memoization: no invocation values or proof outcomes are
/// retained. A changed world requires a new session, even with identical IDs.
pub struct CodeSession {
    world: CodeWorld,
    phase: Option<nir::phases::PhaseCheckedPackage<'static>>,
    graph_indexes: Option<Arc<iir_execution::GraphIndexes>>,
    indexes: Arc<OnceLock<Arc<declaration_index::SourceIndexes>>>,
    resolving_indexes: Arc<OnceLock<Arc<declaration_index::SourceIndexes>>>,
    compilation: comptime_compiler::CompilationSession,
    bytecode: bytecode::CodeCache,
    inputs: input_bodies::Cache,
    defaults: default_code::Cache,
    contextual: contextual_code::Cache,
    // Specialized bodies only; callable identity belongs to each VM.
    instances: function_instances::Cache,
}

/// Scoped to the exact immutable world retained by CodeSession.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CodeOrigin {
    Declaration(DeclarationId),
    GraphInstance(usize),
}

impl fmt::Display for CodeOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Declaration(id) => write!(f, "(declaration {id})"),
            Self::GraphInstance(position) => write!(f, "(graph-instance {position})"),
        }
    }
}

enum CodeWorld {
    Source(Arc<Package>),
    Graph(Arc<iir::Package>),
}

impl CodeSession {
    pub fn new(package: Arc<Package>) -> Self {
        Self {
            world: CodeWorld::Source(package),
            phase: None,
            graph_indexes: None,
            indexes: Default::default(),
            resolving_indexes: Default::default(),
            compilation: Default::default(),
            bytecode: Default::default(),
            inputs: Default::default(),
            defaults: Default::default(),
            contextual: Default::default(),
            instances: Default::default(),
        }
    }

    /// Seed only completed phase evidence from this source owner. The first
    /// VM must still validate its declaration tables, scope and dispatch mode.
    pub fn with_phase_checked_source(
        package: Arc<Package>,
        phase: &nir::phases::PhaseCheckedPackage<'_>,
    ) -> Result<Self, Error> {
        let retained = phase.retain_in(package.clone()).ok_or(Error {
            kind: ErrorKind::InvalidCallPlan,
            source: None,
        })?;
        let mut session = Self::new(package);
        session.phase = Some(retained);
        Ok(session)
    }

    /// Start an independent code cache for a source consumer. Only completed
    /// declaration preparation is shared, including preparation published after
    /// this fork. A different source owner starts a completely fresh family.
    /// Values, invocation premises and compiled-code state are never copied.
    pub fn fork_for_source(&self, package: Arc<Package>) -> Self {
        if !matches!(&self.world, CodeWorld::Source(source) if Arc::ptr_eq(source, &package)) {
            return Self::new(package);
        }
        Self {
            world: CodeWorld::Source(package),
            graph_indexes: None,
            indexes: self.indexes.clone(),
            phase: self.phase.clone(),
            resolving_indexes: self.resolving_indexes.clone(),
            compilation: Default::default(),
            bytecode: Default::default(),
            inputs: Default::default(),
            defaults: Default::default(),
            contextual: Default::default(),
            instances: Default::default(),
        }
    }

    /// Code reuse and successful validation are bound to this exact immutable
    /// IIR snapshot, not declaration IDs. Every VM owns fresh invocation state.
    pub fn for_iir(graph: Arc<iir::Package>) -> Self {
        Self {
            world: CodeWorld::Graph(graph),
            phase: None,
            graph_indexes: None,
            indexes: Default::default(),
            resolving_indexes: Default::default(),
            compilation: comptime_compiler::CompilationSession::for_concrete_graph(),
            bytecode: Default::default(),
            inputs: Default::default(),
            defaults: Default::default(),
            contextual: Default::default(),
            instances: Default::default(),
        }
    }

    fn matches(&self, vm: &Interpreter<'_>) -> bool {
        match &self.world {
            CodeWorld::Source(package) => {
                vm.graph.is_none()
                    && vm
                        .declaration_world
                        .is_some_and(|world| std::ptr::eq(world, package.as_ref()))
            }
            CodeWorld::Graph(graph) => vm
                .graph
                .is_some_and(|world| std::ptr::eq(world, graph.as_ref())),
        }
    }

    fn exchange(&mut self, vm: &mut Interpreter<'_>) {
        std::mem::swap(&mut self.compilation, &mut vm.compilation_session);
        std::mem::swap(&mut self.bytecode, &mut vm.bytecode_cache);
        std::mem::swap(&mut self.inputs, &mut vm.input_body_cache);
        std::mem::swap(&mut self.defaults, &mut vm.default_code_cache);
        std::mem::swap(&mut self.contextual, &mut vm.contextual_code_cache);
        std::mem::swap(&mut self.instances, &mut vm.prepared_instance_cache);
    }
}

struct Scope<'session, 'vm, 'program> {
    session: &'session mut CodeSession,
    vm: &'vm mut Interpreter<'program>,
}

impl Drop for Scope<'_, '_, '_> {
    fn drop(&mut self) {
        // A host callback may replace the VM; never publish another world's code.
        if self.session.matches(self.vm) {
            self.session.exchange(self.vm);
        }
    }
}

impl<'program> Interpreter<'program> {
    /// Reuse structural validation only for the exact graph owned by this session.
    /// Initial index construction and execution consume the current allowance;
    /// input contracts and phase permissions are checked by each fresh VM.
    pub fn from_iir_for_comptime_in_session(
        graph: &'program iir::Package,
        session: &mut CodeSession,
        budget: &mut Budget,
    ) -> Result<Self, Error> {
        let matches = matches!(&session.world, CodeWorld::Graph(owner)
            if std::ptr::eq(graph, owner.as_ref()));
        if !matches {
            return Self::from_iir_for_comptime_metered(graph, budget);
        }
        let mut vm = match &session.graph_indexes {
            Some(indexes) => Self::from_indexed_iir_metered(graph, budget, indexes.clone())?,
            None => Self::from_iir_metered(graph, budget)?,
        };
        session.graph_indexes = vm.graph_indexes.clone();
        vm.comptime_only = true;
        Ok(vm)
    }

    /// Construct a fresh execution state using this snapshot's declaration index.
    /// Successful declaration validation belongs to the exact immutable
    /// snapshot. Each VM still admits current inputs and executes independently.
    pub fn for_comptime_in_session(
        package: &'program Package,
        session: &mut CodeSession,
        budget: &mut Budget,
    ) -> Result<Self, Error> {
        let CodeWorld::Source(source) = &session.world else {
            return Self::for_comptime_in_budget(package, &[], budget);
        };
        let source = source.clone();
        if !std::ptr::eq(package, source.as_ref()) {
            return Self::for_comptime_in_budget(package, &[], budget);
        }
        let reserved = *budget;
        budget.steps = 0;
        let mut vm = Self::for_comptime_with_index_and_scope(
            package,
            &[],
            reserved,
            session.indexes.get().cloned(),
            None,
            session.phase.as_ref(),
        )?;
        vm.retain_source_indexes(&source, &session.indexes)?;
        budget.steps = vm.remaining_steps();
        Ok(vm)
    }

    /// Retain only the metadata produced by this construction mode. The caller
    /// chooses a distinct slot for closed dispatch and resolver-backed source.
    fn retain_source_indexes(
        &mut self,
        source: &Arc<Package>,
        retained: &OnceLock<Arc<declaration_index::SourceIndexes>>,
    ) -> Result<(), Error> {
        if retained.get().is_none() {
            self.charge_preparation(
                source
                    .structs
                    .len()
                    .saturating_add(source.enums.len())
                    .saturating_add(1),
            )?;
            let phase_inspection = self
                .phase_inspection
                .as_ref()
                .and_then(|inspection| inspection.retain_in(source.clone()))
                .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, None))?;
            let _ = retained.set(Arc::new(declaration_index::SourceIndexes {
                source: source.clone(),
                phase_inspection,
                reserved_declarations: self
                    .reserved_source_declarations
                    .as_ref()
                    .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, None))?
                    .clone(),
                implementations: self.implemented_interfaces.clone(),
                methods: self.method_bodies.clone(),
                associated: self.associated_values.positions.clone(),
                initializers: self.associated_initializers.positions.clone(),
                method_contracts: self.method_contracts.entries.clone(),
                normal_forms: self.normal_forms.positions.clone(),
                newtypes: self.newtypes.source.positions.clone(),
                aliases: self.alias_contracts.positions.clone(),
                structs: Arc::new(
                    source
                        .structs
                        .iter()
                        .enumerate()
                        .map(|(index, definition)| {
                            (
                                definition.declaration,
                                generated_structs::StructDefinition::Source {
                                    package: source.clone(),
                                    index,
                                },
                            )
                        })
                        .collect(),
                ),
                enums: Arc::new(
                    source
                        .enums
                        .iter()
                        .enumerate()
                        .map(|(index, definition)| {
                            (
                                definition.declaration,
                                generated_enums::EnumDefinition::Source {
                                    package: source.clone(),
                                    index,
                                },
                            )
                        })
                        .collect(),
                ),
                method_parameters: self.method_parameters.clone(),
                method_origins: self.method_origins.clone(),
                parameter_domains: self.declaration_parameter_domains.clone(),
                effects: self.effect_declarations.positions.clone(),
                traits: self.trait_declarations.positions.clone(),
            }));
        }
        let indexes = retained
            .get()
            .ok_or_else(|| self.failure(ErrorKind::InvalidCallPlan, None))?;
        self.structs = layout_catalog::Catalog::from_base(indexes.structs.clone());
        self.enums = layout_catalog::Catalog::from_base(indexes.enums.clone());
        self.phase_inspection = Some(indexes.phase_inspection.clone());
        Ok(())
    }

    /// Reuse source declaration metadata without importing closed-table method
    /// evidence. Host services and invocation state are fresh on every call.
    pub fn for_comptime_resolving_in_session(
        package: &'program Package,
        session: &mut CodeSession,
        resolvers: SourceResolvers<'program>,
        budget: &mut Budget,
    ) -> Result<Self, Error> {
        Self::for_comptime_resolving_in_scope_in_session(
            package,
            session,
            &[],
            &[],
            &[],
            resolvers,
            budget,
        )
    }

    /// Share only this source snapshot's declaration metadata. Premises and
    /// abstract input authority are admitted separately for every fresh VM;
    /// neither becomes evidence stored in the session or its code caches.
    pub fn for_comptime_resolving_in_scope_in_session(
        package: &'program Package,
        session: &mut CodeSession,
        assumptions: &[nir::program::TraitRequirement],
        parameters: &[DeclarationId],
        value_parameters: &[(DeclarationId, Term)],
        resolvers: SourceResolvers<'program>,
        budget: &mut Budget,
    ) -> Result<Self, Error> {
        let source = match &session.world {
            CodeWorld::Source(source) if std::ptr::eq(package, source.as_ref()) => source.clone(),
            _ => {
                return Self::for_comptime_resolving_in_budget(
                    package,
                    assumptions,
                    parameters,
                    value_parameters,
                    resolvers,
                    budget,
                );
            }
        };
        let allowance = *budget;
        budget.steps = 0;
        let mut vm = match session.resolving_indexes.get() {
            Some(indexes) => {
                let mut vm = Self::from_source_indexes(package, allowance, indexes.clone())?;
                vm.comptime_only = true;
                vm.type_solver = Some(TypeSolver::Declarations(resolvers.types));
                vm.method_resolver = Some(resolvers.methods);
                vm.associated_resolver = Some(resolvers.associated);
                vm
            }
            None => Self::prepare_resolving_source(
                package,
                resolvers,
                allowance,
                session.phase.as_ref(),
            )?,
        };
        vm.admit_resolving_scope(assumptions, parameters, value_parameters)?;
        vm.retain_source_indexes(&source, &session.resolving_indexes)?;
        budget.steps = vm.remaining_steps();
        Ok(vm)
    }

    /// Run with bounded immutable code caches from this exact source snapshot.
    /// A different world simply executes with its own caches. Completed code is
    /// returned on both failure and unwind; failed compilations never publish.
    pub fn with_code_session<T>(
        &mut self,
        session: &mut CodeSession,
        operation: impl FnOnce(&mut Self) -> T,
    ) -> T {
        self.with_code_session_source(session, |vm, _| operation(vm))
    }

    /// The VM has the execution caches while nested consumers can fork the
    /// session's immutable source preparation for their own VM.
    pub fn with_code_session_source<T>(
        &mut self,
        session: &mut CodeSession,
        operation: impl FnOnce(&mut Self, &CodeSession) -> T,
    ) -> T {
        if !session.matches(self) {
            return operation(self, session);
        }
        session.exchange(self);
        let scope = Scope { session, vm: self };
        operation(scope.vm, scope.session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_premises_reuse_metadata_only_from_the_identical_validated_snapshot() {
        let id = |local| DeclarationId { package: 1, local };
        let source = Arc::new(Package {
            normal_forms: vec![nir::normal_forms::Head {
                declaration: id(3),
                role: Default::default(),
                collector: None,
                parameters: vec![],
                requirements: vec![nir::program::TypePredicate::Bool(true); 2000],
            }]
            .into(),
            traits: vec![nir::program::Trait {
                declaration: id(1),
                self_parameter: id(2),
                name: "Evidence".into(),
                comptime_only: false,
                type_parameters: vec![],
                parameter_types: vec![],
                associated: vec![],
                requirements: vec![],
                capabilities: vec![],
                parents: vec![],
                methods: vec![],
            }]
            .into(),
            ..Default::default()
        });
        let premise = nir::program::TraitRequirement {
            interface: id(1),
            interface_arguments: vec![],
            subject: Term::Primitive(Primitive::Bool),
        };
        let small = Budget {
            steps: 256,
            depth: 128,
        };
        assert_eq!(
            Interpreter::for_comptime_with_assumptions(
                &source,
                std::slice::from_ref(&premise),
                small
            )
            .err()
            .unwrap()
            .kind,
            ErrorKind::StepsExhausted
        );
        let mut session = CodeSession::new(source.clone());
        Interpreter::for_comptime_in_session(&source, &mut session, &mut Budget::default())
            .unwrap();
        let evidence = session.indexes.get().cloned().unwrap();
        let vm = Interpreter::for_comptime_with_index(
            &source,
            std::slice::from_ref(&premise),
            small,
            Some(evidence.clone()),
        )
        .unwrap();
        assert!(
            vm.assumed_interfaces
                .contains(&(premise.interface_instance(), premise.subject.clone()))
        );
        assert!(vm.events().is_empty());
        assert!(vm.remaining_steps() < small.steps);

        // Equal declarations do not identify the owning snapshot. They must
        // pay for fresh metadata even if the supplied indexes look reusable.
        let copied = source.as_ref().clone();
        assert_eq!(
            Interpreter::for_comptime_with_index(
                &copied,
                std::slice::from_ref(&premise),
                small,
                Some(evidence.clone())
            )
            .err()
            .unwrap()
            .kind,
            ErrorKind::StepsExhausted
        );
        let mut changed = copied;
        changed.normal_forms[0].collector = Some(nir::normal_forms::Collector::positional(0));
        assert!(matches!(
            Interpreter::for_comptime_with_index(
                &changed,
                std::slice::from_ref(&premise),
                Budget::default(),
                Some(evidence.clone())
            )
            .err()
            .unwrap()
            .kind,
            ErrorKind::InvalidPhase(_)
        ));
        let unknown = nir::program::TraitRequirement {
            interface: id(99),
            ..premise
        };
        assert_eq!(
            Interpreter::for_comptime_with_index(&source, &[unknown], small, Some(evidence))
                .err()
                .unwrap()
                .kind,
            ErrorKind::InvalidCallPlan
        );
        Interpreter::for_comptime_in_session(&source, &mut session, &mut Budget::default())
            .unwrap();
    }

    #[test]
    fn source_phase_evidence_cannot_cross_snapshot_or_failed_publication() {
        let body = Expr {
            ty: Term::Primitive(Primitive::Bool),
            kind: K::Literal(nir::program::Literal::Bool(true)),
            source: SourceRange { start: 1, end: 2 },
        };
        let source = Arc::new(Package {
            functions: vec![nir::program::Function {
                interface: nir::program::FunctionDeclaration {
                    source: SourceRange { start: 0, end: 2 },
                    declaration: DeclarationId {
                        package: 1,
                        local: 1,
                    },
                    name: "answer".into(),
                    phase: nir::program::FunctionPhase::Comptime,
                    inline: false,
                    pure: false,
                    is_unsafe: false,
                    preconditions: vec![],
                    postconditions: vec![],
                    outcomes: None,
                    result_reachability: vec![],
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: vec![],
                    entry_snapshots: vec![],
                    capabilities: vec![],
                    requirements: vec![],
                    type_parameters: vec![],
                    signature: Term::Function {
                        parameters: vec![],
                        result: Box::new(Term::Primitive(Primitive::Bool)),
                    },
                    parameters: vec![],
                    env_parameters: vec![],
                    defaults: vec![],
                },
                body: body.clone(),
                runtime_deliveries: Default::default(),
            }]
            .into(),
            ..Default::default()
        });
        let mut session = CodeSession::new(source.clone());
        Interpreter::for_comptime_in_session(&source, &mut session, &mut Budget::default())
            .unwrap();
        let evidence = session.indexes.get().cloned().unwrap();
        // Same declaration IDs and bodies, but an invalid parameter frame.
        let mut changed = source.as_ref().clone();
        changed.functions[0].defaults.push((0, body));
        let changed = Arc::new(changed);
        let mut failed = CodeSession::new(changed.clone());
        for _ in 0..2 {
            assert_eq!(
                Interpreter::for_comptime_in_session(
                    &changed, &mut failed, &mut Budget::default(),
                ).err().unwrap().kind,
                ErrorKind::InvalidPhase(nir::phases::Error {
                    kind: nir::phases::ErrorKind::Invalid,
                    source: changed.functions[0].source,
                    message: "invalid function parameter default slot",
                }),
            );
            assert!(failed.indexes.get().is_none());
            assert_eq!(
                Interpreter::for_comptime_in_session(
                    &changed,
                    &mut session,
                    &mut Budget::default(),
                )
                .err()
                .unwrap()
                .kind,
                ErrorKind::InvalidPhase(nir::phases::Error {
                    kind: nir::phases::ErrorKind::Invalid,
                    source: changed.functions[0].source,
                    message: "invalid function parameter default slot",
                }),
            );
            // Also defend the internal constructor, rather than depending only
            // on the public session entry point to establish world identity.
            assert_eq!(
                Interpreter::for_comptime_with_index(
                    &changed,
                    &[],
                    Budget::default(),
                    Some(evidence.clone()),
                )
                .err()
                .unwrap()
                .kind,
                ErrorKind::InvalidPhase(nir::phases::Error {
                    kind: nir::phases::ErrorKind::Invalid,
                    source: changed.functions[0].source,
                    message: "invalid function parameter default slot",
                }),
            );
        }
        let recovered =
            Interpreter::for_comptime_in_session(&source, &mut session, &mut Budget::default())
                .unwrap();
        assert!(recovered.comptime_only);
        assert!(recovered.events().is_empty());
        assert!(Arc::ptr_eq(&evidence, session.indexes.get().unwrap()));
        assert!(Arc::ptr_eq(&source, &evidence.source));
        let premise = nir::program::TraitRequirement {
            interface: DeclarationId {
                package: 1,
                local: 999,
            },
            interface_arguments: vec![],
            subject: Term::Primitive(Primitive::Bool),
        };
        assert_eq!(
            Interpreter::for_comptime_with_index(
                &source,
                &[premise],
                Budget::default(),
                Some(evidence),
            )
            .err()
            .unwrap()
            .kind,
            ErrorKind::InvalidCallPlan,
        );
    }

    #[test]
    fn source_index_is_shared_without_reusing_execution_state() {
        let identity = DeclarationId {
            package: 1,
            local: 2,
        };
        let parameter = DeclarationId {
            package: 1,
            local: 4,
        };
        let effect = DeclarationId {
            package: 1,
            local: 3,
        };
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(Term::Primitive(Primitive::Bool)),
        };
        let source = Arc::new(Package {
            runtime_function_identities: vec![nir::program::RuntimeFunctionIdentity {
                source: nir::program::SourceRange { start: 0, end: 0 },
                requirements: vec![],
                capabilities: vec![],
                declaration: identity,
                type_parameters: vec![parameter],
                signature: signature.clone(),
            }],
            normal_forms: vec![nir::normal_forms::Head {
                declaration: DeclarationId {
                    package: 1,
                    local: 7,
                },
                collector: None,
                role: Default::default(),
                requirements: vec![],
                parameters: vec![],
            }]
            .into(),
            newtypes: vec![nir::newtypes::Newtype {
                declaration: DeclarationId {
                    package: 1,
                    local: 5,
                },
                name: "Flag".into(),
                type_parameters: vec![],
                parameter_types: vec![],
                capture_count: 0,
                requirements: vec![],
                capabilities: vec![],
                representation: Term::Primitive(Primitive::Bool),
            }]
            .into(),
            alias_contracts: vec![nir::type_aliases::Contract {
                declaration: DeclarationId {
                    package: 1,
                    local: 6,
                },
                parameters: vec![],
                parameter_types: vec![],
                requirements: vec![],
                capabilities: vec![],
            }]
            .into(),
            function_parameters: vec![nir::function_parameters::Declaration {
                declaration: identity,
                parameters: vec![parameter],
                domains: vec![Term::Primitive(Primitive::Bool)],
            }]
            .into(),
            effects: vec![nir::effects::Declaration {
                declaration: effect,
                group: None,
                name: "read".into(),
                type_parameters: vec![],
                parameter_types: vec![],
                signature,
                abi: nir::effects::Abi::Direct,
                inline: false,
                requirements: vec![],
                capabilities: vec![],
            }]
            .into(),
            ..Default::default()
        });
        let mut session = CodeSession::new(source.clone());
        let mut budget = Budget::default();
        let mut first =
            Interpreter::for_comptime_in_session(&source, &mut session, &mut budget).unwrap();
        let index = first.functions.clone();
        let effects = first.effect_declarations.positions.clone();
        let heads = first.normal_forms.positions.clone();
        let newtypes = first.newtypes.source.positions.clone();
        let aliases = first.alias_contracts.positions.clone();
        let domains = first.declaration_parameter_domains.clone();
        first.events.push(Event::EnterFunction(DeclarationId {
            package: 1,
            local: 1,
        }));
        let mut next_budget = Budget::default();
        let next =
            Interpreter::for_comptime_in_session(&source, &mut session, &mut next_budget).unwrap();
        assert!(index.shares_directory(&next.functions));
        assert!(Arc::ptr_eq(&effects, &next.effect_declarations.positions));
        assert!(Arc::ptr_eq(&domains, &next.declaration_parameter_domains));
        assert!(Arc::ptr_eq(&heads, &next.normal_forms.positions));
        assert!(std::ptr::eq(
            next.normal_forms
                .get(&source.normal_forms[0].declaration)
                .unwrap(),
            &source.normal_forms[0]
        ));
        assert!(Arc::ptr_eq(&newtypes, &next.newtypes.source.positions));
        assert!(Arc::ptr_eq(&aliases, &next.alias_contracts.positions));
        assert!(std::ptr::eq(
            next.newtypes.get(&source.newtypes[0].declaration).unwrap(),
            &source.newtypes[0]
        ));
        assert!(std::ptr::eq(
            next.alias_contracts
                .get(&source.alias_contracts[0].declaration)
                .unwrap(),
            &source.alias_contracts[0]
        ));
        assert!(next.events().is_empty());
        assert!(next.effect_state.environment.is_empty());
        assert!(std::ptr::eq(
            next.functions.runtime_identity(&identity).unwrap(),
            &source.runtime_function_identities[0]
        ));
        assert!(std::ptr::eq(
            next.effect_declarations.get(&effect).unwrap(),
            &source.effects[0]
        ));
        assert!(next_budget.steps > budget.steps);
        assert_eq!(
            next.declaration_parameter_domains.get(&parameter),
            Some(&Term::Primitive(Primitive::Bool))
        );
        let mut changed = source.as_ref().clone();
        changed.function_parameters[0].domains[0] = Term::Primitive(Primitive::Char);
        let other =
            Interpreter::for_comptime_in_session(&changed, &mut session, &mut Budget::default())
                .unwrap();
        assert_eq!(
            other.declaration_parameter_domains.get(&parameter),
            Some(&Term::Primitive(Primitive::Char))
        );
        assert!(!Arc::ptr_eq(&domains, &other.declaration_parameter_domains));
        let mut exhausted = Budget {
            steps: 0,
            depth: 128,
        };
        assert_eq!(
            Interpreter::for_comptime_in_session(&source, &mut session, &mut exhausted)
                .err()
                .unwrap()
                .kind,
            ErrorKind::StepsExhausted
        );
        assert!(
            index.shares_directory(
                &session
                    .indexes
                    .get()
                    .unwrap()
                    .phase_inspection
                    .callables_for(&source)
                    .unwrap()
            )
        );
    }

    #[test]
    fn layout_catalog_publication_exhaustion_leaves_session_unpublished() {
        let source = Arc::new(Package {
            structs: vec![nir::program::Struct {
                declaration: DeclarationId {
                    package: 1,
                    local: 1,
                },
                name: "Record".into(),
                type_parameters: vec![],
                parameter_types: vec![],
                fields: vec![],
                requirements: vec![],
                capabilities: vec![],
                packed: nir::program::PackedMode::None,
            }]
            .into(),
            ..Default::default()
        });
        let types = |_: &nir::program::TypePredicate, _: &mut u64| Ok(ContractOutcome::Unknown);
        let methods = |_: &Expr, _: &mut u64| {
            Err(Error {
                kind: ErrorKind::UnmaterializedDispatch,
                source: None,
            })
        };
        let associated = |_: &Expr, _: &mut u64| {
            Err(Error {
                kind: ErrorKind::UnmaterializedDispatch,
                source: None,
            })
        };
        let services = || SourceResolvers {
            types: &types,
            methods: &methods,
            associated: &associated,
        };
        for resolving in [false, true] {
            let ordinary = if resolving {
                Interpreter::for_comptime_resolving_in_budget(
                    &source,
                    &[],
                    &[],
                    &[],
                    services(),
                    &mut Budget::default(),
                )
            } else {
                Interpreter::for_comptime(&source, Budget::default())
            }
            .unwrap();
            let construction = Budget::default().steps - ordinary.remaining_steps();
            let mut session = CodeSession::new(source.clone());
            let construct = |session: &mut CodeSession, budget: &mut Budget| {
                if resolving {
                    Interpreter::for_comptime_resolving_in_session(
                        &source,
                        session,
                        services(),
                        budget,
                    )
                } else {
                    Interpreter::for_comptime_in_session(&source, session, budget)
                }
            };
            let mut budget = Budget {
                steps: construction,
                depth: 128,
            };
            let error = construct(&mut session, &mut budget)
                .err()
                .expect("catalog ownership also consumes work");
            assert_eq!(error.kind, ErrorKind::StepsExhausted);
            assert_eq!(budget.steps, 0);
            assert!(session.indexes.get().is_none());
            assert!(session.resolving_indexes.get().is_none());
            construct(&mut session, &mut Budget::default()).unwrap();
            assert_eq!(session.indexes.get().is_some(), !resolving);
            assert_eq!(session.resolving_indexes.get().is_some(), resolving);
        }
    }
}
