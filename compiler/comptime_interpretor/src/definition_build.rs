//! Evaluate construction packets before entering checked host publication.
use super::*;
use comptime_compiler::definitions::{Build, Kind};

/// Host publication boundary shared by eager and first-use package ownership.
pub trait DefinitionBuildService {
    fn prepare<'s>(
        &'s self,
        request: &StructBuildRequest,
        steps: &mut u64,
    ) -> Result<PreparedStructBuild<'s>, Error>;

    fn prepare_newtype<'s>(
        &'s self,
        request: &NewtypeBuildRequest,
        _steps: &mut u64,
    ) -> Result<PreparedNewtypeBuild<'s>, Error> {
        Err(Error {
            kind: ErrorKind::Type,
            source: Some(request.source),
        })
    }

    fn prepare_enum<'s>(
        &'s self,
        request: &EnumBuildRequest,
        _steps: &mut u64,
    ) -> Result<PreparedEnumBuild<'s>, Error> {
        Err(Error {
            kind: ErrorKind::Type,
            source: Some(request.source),
        })
    }

    fn prepare_local_def<'s>(
        &'s self,
        request: &LocalDefBuildRequest,
        _steps: &mut u64,
    ) -> Result<PreparedLocalDefBuild<'s>, Error> {
        Err(Error {
            kind: ErrorKind::Type,
            source: Some(request.source),
        })
    }

    fn last_diagnostic(&self) -> Option<String>;
}

/// Request to instantiate and publish a comptime-local declaration (`struct`,
/// `enum`, `newtype`, or `impl`) with evaluated capture values.
#[derive(Debug, Clone)]
pub struct LocalDefBuildRequest {
    pub template: DeclarationId,
    pub captures: Vec<(LocalId, Term)>,
    pub output: Term,
    pub source: SourceRange,
}

impl LocalDefBuildRequest {
    /// Charge descriptor assembly before copying captured terms or output type.
    pub fn charge_assembly(&self, fuel: &mut usize) -> Result<(), ()> {
        *fuel = fuel
            .checked_sub(self.captures.len().saturating_add(1))
            .ok_or(())?;
        for (_, term) in &self.captures {
            nir::type_computations::charge_term(term, fuel).map_err(|_| ())?;
        }
        nir::type_computations::charge_term(&self.output, fuel).map_err(|_| ())
    }
}

impl fmt::Display for LocalDefBuildRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(local-def-build {} (captures", self.template)?;
        for (local, term) in &self.captures {
            write!(f, " ({local} {term})")?;
        }
        write!(f, ") (output {}))", self.output)
    }
}

/// Host-prepared comptime-local publication awaiting VM admission and commit.
pub enum PreparedLocalDefBuild<'a> {
    Struct(PreparedStructBuild<'a>),
    Enum(PreparedEnumBuild<'a>),
    Newtype(PreparedNewtypeBuild<'a>),
    Impl {
        functions: Vec<nir::program::Function>,
        implementations: Vec<nir::program::Implementation>,
        commit: Box<dyn FnOnce() -> Result<(), Error> + 'a>,
    },
    /// Already-admitted or general comptime-local publication result.
    /// `Some(ty)` returns `Value::Type(ty)` when `output` is `Type`;
    /// `None` returns `Value::Unit` when `output` is `Void`.
    Published {
        value: Option<Term>,
        functions: Vec<nir::program::Function>,
        implementations: Vec<nir::program::Implementation>,
        commit: Box<dyn FnOnce() -> Result<(), Error> + 'a>,
    },
}

impl<'a> Interpreter<'a> {
    /// A service handles all supported definition kinds in one publication world.
    pub fn with_definition_service(mut self, service: &'a dyn DefinitionBuildService) -> Self {
        self.definition_service = Some(service);
        self.struct_builder = None;
        self.enum_builder = None;
        self.newtype_builder = None;
        self
    }

    pub(super) fn check_definition_build(
        &self,
        output: &Term,
        source: SourceRange,
    ) -> Result<(), Error> {
        if !self.comptime_only {
            return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
        }
        if !matches!(output, Term::Primitive(Primitive::Type | Primitive::Never)) {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        }
        Ok(())
    }

    pub(super) fn complete_definition_build(
        &mut self,
        build: &Build<impl std::borrow::Borrow<Term>>,
        value: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        if *build.output.borrow() != Term::Primitive(Primitive::Type) {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        }
        let request = self.decode_definition_build(build.kind, value, source)?;
        let resolver = self.definition_resolver(&request);
        let prepared = host_budget::clamped(&mut self.budget.steps, |steps| {
            resolver.prepare(&request, steps)
        })?;
        self.admit_definition_build(&request, prepared)
    }

    pub(super) fn decode_definition_build(
        &mut self,
        kind: Kind,
        value: Value,
        source: SourceRange,
    ) -> Result<DefinitionBuildRequest, Error> {
        match kind {
            Kind::Struct => self
                .decode_struct_build(value, source)
                .map(DefinitionBuildRequest::Struct),
            Kind::Enum => self
                .decode_enum_build(value, source)
                .map(DefinitionBuildRequest::Enum),
            Kind::Newtype => self
                .decode_newtype_build(value, source)
                .map(DefinitionBuildRequest::Newtype),
        }
    }

    pub(super) fn check_publish_local_def(
        &self,
        output: &Term,
        source: SourceRange,
    ) -> Result<(), Error> {
        if !self.comptime_only {
            return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
        }
        if !matches!(
            output,
            Term::Primitive(Primitive::Type | Primitive::Void | Primitive::Never)
        ) {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        }
        Ok(())
    }

    pub(super) fn local_def_capture_term(
        &mut self,
        value: Value,
        source: SourceRange,
    ) -> Result<Term, Error> {
        self.residual_input_term(value, source)
    }

    pub(super) fn definition_resolver(&self, request: &DefinitionBuildRequest) -> Resolver<'a> {
        match request {
            DefinitionBuildRequest::Struct(_) => self.struct_builder.map(Resolver::Struct),
            DefinitionBuildRequest::Enum(_) => self.enum_builder.map(Resolver::Enum),
            DefinitionBuildRequest::Newtype(_) => self.newtype_builder.map(Resolver::Newtype),
            DefinitionBuildRequest::LocalDef(_) => None,
        }
        .unwrap_or(Resolver::Service(self.definition_service))
    }

    pub(super) fn admit_definition_build(
        &mut self,
        request: &DefinitionBuildRequest,
        prepared: PreparedDefinitionBuild<'a>,
    ) -> Result<Value, Error> {
        match (request, prepared) {
            (
                DefinitionBuildRequest::Struct(request),
                PreparedDefinitionBuild::Struct(prepared),
            ) => self.admit_struct_build(request, prepared),
            (DefinitionBuildRequest::Enum(request), PreparedDefinitionBuild::Enum(prepared)) => {
                self.admit_enum_build(request, prepared)
            }
            (
                DefinitionBuildRequest::Newtype(request),
                PreparedDefinitionBuild::Newtype(prepared),
            ) => self.admit_newtype_build(request, prepared),
            (
                DefinitionBuildRequest::LocalDef(request),
                PreparedDefinitionBuild::LocalDef(prepared),
            ) => self.admit_local_def_build(request, prepared),
            _ => Err(self.failure(ErrorKind::Type, Some(request.source()))),
        }
    }

    pub(super) fn admit_local_def_build(
        &mut self,
        request: &LocalDefBuildRequest,
        prepared: PreparedLocalDefBuild<'a>,
    ) -> Result<Value, Error> {
        let source = request.source;
        let fail = || Error {
            kind: ErrorKind::Type,
            source: Some(source),
        };
        match prepared {
            PreparedLocalDefBuild::Struct(prepared) => {
                if request.output != Term::Primitive(Primitive::Type) {
                    return Err(fail());
                }
                self.integer_operation(Some(source), |budget| {
                    budget.consume(prepared.definitions.len())
                })?;
                if !prepared
                    .definitions
                    .iter()
                    .any(|item| item.declaration == prepared.result)
                {
                    return Err(fail());
                }
                let result = Term::Nominal {
                    declaration: prepared.result,
                    arguments: vec![],
                };
                self.install_owned_generated_structs_with(prepared.definitions, prepared.commit)
                    .map_err(|error| match error {
                        StructPublicationError::Admission(error)
                        | StructPublicationError::Commit(error) => error,
                    })?;
                Ok(Value::Type(result))
            }
            PreparedLocalDefBuild::Enum(prepared) => {
                if request.output != Term::Primitive(Primitive::Type) {
                    return Err(fail());
                }
                self.integer_operation(Some(source), |budget| {
                    budget.consume(prepared.definitions.len())
                })?;
                if !prepared
                    .definitions
                    .iter()
                    .any(|item| item.declaration == prepared.result)
                {
                    return Err(fail());
                }
                let result = Term::Nominal {
                    declaration: prepared.result,
                    arguments: vec![],
                };
                self.install_owned_generated_enums_with(prepared.definitions, prepared.commit)
                    .map_err(|error| match error {
                        EnumPublicationError::Admission(error)
                        | EnumPublicationError::Commit(error) => error,
                    })?;
                Ok(Value::Type(result))
            }
            PreparedLocalDefBuild::Newtype(prepared) => {
                if request.output != Term::Primitive(Primitive::Type) {
                    return Err(fail());
                }
                self.integer_operation(Some(source), |budget| {
                    budget.consume(prepared.definitions.len())
                })?;
                if !prepared
                    .definitions
                    .iter()
                    .any(|item| item.declaration == prepared.result)
                {
                    return Err(fail());
                }
                let result = Term::Nominal {
                    declaration: prepared.result,
                    arguments: vec![],
                };
                self.install_owned_generated_newtypes_with(prepared.definitions, prepared.commit)
                    .map_err(|error| match error {
                        NewtypePublicationError::Admission(error)
                        | NewtypePublicationError::Commit(error) => error,
                    })?;
                Ok(Value::Type(result))
            }
            PreparedLocalDefBuild::Impl {
                functions,
                implementations,
                commit,
            } => {
                if request.output != Term::Primitive(Primitive::Void) {
                    return Err(fail());
                }
                self.install_local_def_impls_with(functions, implementations, source, commit)?;
                Ok(Value::Unit)
            }
            PreparedLocalDefBuild::Published {
                value,
                functions,
                implementations,
                commit,
            } => match value {
                Some(ty) => {
                    if request.output != Term::Primitive(Primitive::Type)
                        || ty.sort() != nir::Sort::Type
                    {
                        return Err(fail());
                    }
                    self.admit_type(&ty, 0)?;
                    self.install_local_def_impls_with(functions, implementations, source, commit)?;
                    Ok(Value::Type(ty))
                }
                None => {
                    if request.output != Term::Primitive(Primitive::Void) {
                        return Err(fail());
                    }
                    self.install_local_def_impls_with(functions, implementations, source, commit)?;
                    Ok(Value::Unit)
                }
            },
        }
    }

    fn install_local_def_impls_with(
        &mut self,
        functions: Vec<nir::program::Function>,
        implementations: Vec<nir::program::Implementation>,
        source: SourceRange,
        commit: Box<dyn FnOnce() -> Result<(), Error> + 'a>,
    ) -> Result<(), Error> {
        if !self.comptime_only || self.cleanup_schedule.is_some() {
            return Err(self.failure(ErrorKind::PhaseMismatch, Some(source)));
        }
        self.integer_operation(Some(source), |budget| {
            budget.consume(
                functions
                    .len()
                    .saturating_add(implementations.len())
                    .saturating_add(1),
            )
        })?;
        let mut seen_functions = BTreeSet::new();
        for function in &functions {
            if !seen_functions.insert(function.declaration)
                || self.known_definition(function.declaration)?
            {
                return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
            }
        }
        let mut staged_interfaces: Vec<((InterfaceInstance, Term), DeclarationId)> = Vec::new();
        let mut staged_methods: Vec<(
            (InterfaceInstance, Term, DeclarationId),
            (DeclarationId, Vec<Term>),
        )> = Vec::new();
        for implementation in &implementations {
            if !implementation.type_parameters.is_empty() || !implementation.requirements.is_empty()
            {
                continue;
            }
            let Some(interface) = implementation.interface_instance() else {
                continue;
            };
            let key = (interface.clone(), implementation.subject.clone());
            if let Some(existing) = self.implemented_interfaces.get(&key) {
                if *existing != implementation.declaration {
                    return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                }
            } else {
                staged_interfaces.push((key, implementation.declaration));
            }
            if let Some(contract) = self.trait_declarations.get(&interface.declaration) {
                for (name, body) in &implementation.methods {
                    if let Some(member) = contract
                        .methods
                        .iter()
                        .find(|member| member.name == *name && !member.is_quote)
                    {
                        let method_key = (
                            interface.clone(),
                            implementation.subject.clone(),
                            member.declaration,
                        );
                        if !self.method_bodies.contains_key(&method_key)
                            && !self.resolved_method_bodies.contains_key(&method_key)
                        {
                            staged_methods.push((method_key, (*body, vec![])));
                        }
                    }
                }
            }
        }
        struct LocalImplGuard<'vm, 'world> {
            vm: &'vm mut Interpreter<'world>,
            functions: Vec<DeclarationId>,
            interfaces: Vec<(InterfaceInstance, Term)>,
            methods: Vec<(InterfaceInstance, Term, DeclarationId)>,
            committed: bool,
        }
        impl Drop for LocalImplGuard<'_, '_> {
            fn drop(&mut self) {
                if !self.committed {
                    for id in &self.functions {
                        self.vm.published_functions.remove(id);
                    }
                    if !self.interfaces.is_empty() {
                        let interfaces = Arc::make_mut(&mut self.vm.implemented_interfaces);
                        for key in &self.interfaces {
                            interfaces.remove(key);
                        }
                    }
                    for key in &self.methods {
                        self.vm.resolved_method_bodies.remove(key);
                    }
                }
            }
        }
        let mut guard = LocalImplGuard {
            vm: self,
            functions: Vec::with_capacity(functions.len()),
            interfaces: Vec::with_capacity(staged_interfaces.len()),
            methods: Vec::with_capacity(staged_methods.len()),
            committed: false,
        };
        for function in functions {
            let id = function.declaration;
            guard.vm.published_functions.insert(id, Arc::new(function));
            guard.functions.push(id);
        }
        if !staged_interfaces.is_empty() {
            let interfaces = Arc::make_mut(&mut guard.vm.implemented_interfaces);
            for (key, decl) in staged_interfaces {
                interfaces.insert(key.clone(), decl);
                guard.interfaces.push(key);
            }
        }
        for (key, body) in staged_methods {
            guard.vm.resolved_method_bodies.insert(key.clone(), body);
            guard.methods.push(key);
        }
        commit()?;
        guard.committed = true;
        Ok(())
    }

    pub(super) fn eval_publish_local_def(
        &mut self,
        expr: &Expr,
        environment: &mut Environment,
    ) -> Result<Flow, Error> {
        let K::PublishLocalDef { template, captures } = &expr.kind else {
            unreachable!();
        };
        self.check_publish_local_def(&expr.ty, expr.source)?;
        let mut evaluated = Vec::with_capacity(captures.len());
        for (local, capture_expr) in captures {
            let value = match self.eval(capture_expr, environment)? {
                Flow::Value(value) => value,
                flow => return Ok(flow),
            };
            let term = self.local_def_capture_term(value, capture_expr.source)?;
            evaluated.push((*local, term));
        }
        let request = DefinitionBuildRequest::LocalDef(LocalDefBuildRequest {
            template: *template,
            captures: evaluated,
            output: expr.ty.clone(),
            source: expr.source,
        });
        let resolver = self.definition_resolver(&request);
        let prepared = host_budget::clamped(&mut self.budget.steps, |steps| {
            resolver.prepare(&request, steps)
        })?;
        self.admit_definition_build(&request, prepared)
            .map(Flow::Value)
    }

    pub(super) fn eval_definition_build(
        &mut self,
        expr: &Expr,
        environment: &mut Environment,
    ) -> Result<Flow, Error> {
        let (kind, request) = match &expr.kind {
            K::BuildStruct(request) => (Kind::Struct, request),
            K::BuildNewtype(request) => (Kind::Newtype, request),
            K::BuildEnum(request) => (Kind::Enum, request),
            _ => unreachable!(),
        };
        self.check_definition_build(&expr.ty, expr.source)?;
        let value = match self.eval(request, environment)? {
            Flow::Value(value) => value,
            flow => return Ok(flow),
        };
        self.complete_definition_build(
            &Build {
                kind,
                output: &expr.ty,
            },
            value,
            expr.source,
        )
        .map(Flow::Value)
    }
}

/// Validated source descriptors; no generated declaration is installed yet.
#[derive(Debug)]
pub enum DefinitionBuildRequest {
    Struct(StructBuildRequest),
    Enum(EnumBuildRequest),
    Newtype(NewtypeBuildRequest),
    LocalDef(LocalDefBuildRequest),
}

impl DefinitionBuildRequest {
    pub fn source(&self) -> SourceRange {
        match self {
            Self::Struct(r) => r.source,
            Self::Enum(r) => r.source,
            Self::Newtype(r) => r.source,
            Self::LocalDef(r) => r.source,
        }
    }
}

impl fmt::Display for DefinitionBuildRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Struct(r) => r.fmt(f),
            Self::Enum(r) => r.fmt(f),
            Self::Newtype(r) => r.fmt(f),
            Self::LocalDef(r) => r.fmt(f),
        }
    }
}

/// The receiving VM must admit the exact descriptor before committing it.
pub enum PreparedDefinitionBuild<'a> {
    Struct(PreparedStructBuild<'a>),
    Enum(PreparedEnumBuild<'a>),
    Newtype(PreparedNewtypeBuild<'a>),
    LocalDef(PreparedLocalDefBuild<'a>),
}

pub(super) enum Resolver<'a> {
    Service(Option<&'a dyn DefinitionBuildService>),
    Struct(&'a dyn Fn(&StructBuildRequest, &mut u64) -> Result<PreparedStructBuild<'a>, Error>),
    Enum(&'a dyn Fn(&EnumBuildRequest, &mut u64) -> Result<PreparedEnumBuild<'a>, Error>),
    Newtype(&'a dyn Fn(&NewtypeBuildRequest, &mut u64) -> Result<PreparedNewtypeBuild<'a>, Error>),
}

impl<'a> Resolver<'a> {
    pub(super) fn prepare(
        &self,
        request: &DefinitionBuildRequest,
        fuel: &mut u64,
    ) -> Result<PreparedDefinitionBuild<'a>, Error> {
        match (self, request) {
            (Self::Service(Some(service)), DefinitionBuildRequest::Struct(r)) => service
                .prepare(r, fuel)
                .map(PreparedDefinitionBuild::Struct),
            (Self::Service(Some(service)), DefinitionBuildRequest::Enum(r)) => service
                .prepare_enum(r, fuel)
                .map(PreparedDefinitionBuild::Enum),
            (Self::Service(Some(service)), DefinitionBuildRequest::Newtype(r)) => service
                .prepare_newtype(r, fuel)
                .map(PreparedDefinitionBuild::Newtype),
            (Self::Service(Some(service)), DefinitionBuildRequest::LocalDef(r)) => service
                .prepare_local_def(r, fuel)
                .map(PreparedDefinitionBuild::LocalDef),
            (Self::Struct(prepare), DefinitionBuildRequest::Struct(r)) => {
                prepare(r, fuel).map(PreparedDefinitionBuild::Struct)
            }
            (Self::Enum(prepare), DefinitionBuildRequest::Enum(r)) => {
                prepare(r, fuel).map(PreparedDefinitionBuild::Enum)
            }
            (Self::Newtype(prepare), DefinitionBuildRequest::Newtype(r)) => {
                prepare(r, fuel).map(PreparedDefinitionBuild::Newtype)
            }
            _ => Err(Error {
                kind: ErrorKind::Type,
                source: Some(request.source()),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    struct LocalDefTestService {
        seen: RefCell<Vec<LocalDefBuildRequest>>,
        commits: Cell<usize>,
        mode: ServiceMode,
    }

    enum ServiceMode {
        Struct(DeclarationId),
        Impl {
            fn_id: DeclarationId,
            fail_commit: bool,
        },
        Published(Option<Term>),
    }

    impl DefinitionBuildService for LocalDefTestService {
        fn prepare<'s>(
            &'s self,
            request: &StructBuildRequest,
            _steps: &mut u64,
        ) -> Result<PreparedStructBuild<'s>, Error> {
            Err(Error {
                kind: ErrorKind::Type,
                source: Some(request.source),
            })
        }

        fn prepare_local_def<'s>(
            &'s self,
            request: &LocalDefBuildRequest,
            _steps: &mut u64,
        ) -> Result<PreparedLocalDefBuild<'s>, Error> {
            self.seen.borrow_mut().push(request.clone());
            match &self.mode {
                ServiceMode::Struct(decl) => {
                    let field_ty = request
                        .captures
                        .first()
                        .map(|(_, term)| term.clone())
                        .unwrap_or(Term::Primitive(Primitive::U32));
                    let definition = nir::program::Struct {
                        declaration: *decl,
                        name: "Pair".into(),
                        type_parameters: vec![],
                        parameter_types: vec![],
                        requirements: vec![],
                        capabilities: vec![],
                        fields: vec![("a".into(), field_ty.clone()), ("b".into(), field_ty)],
                        packed: Default::default(),
                    };
                    Ok(PreparedLocalDefBuild::Struct(PreparedStructBuild {
                        definitions: Arc::from([definition]),
                        result: *decl,
                        commit: Box::new(|| {
                            self.commits.set(self.commits.get() + 1);
                            Ok(())
                        }),
                    }))
                }
                ServiceMode::Impl { fn_id, fail_commit } => {
                    let function = nir::program::Function {
                        interface: nir::program::FunctionDeclaration {
                            source: request.source,
                            phase: nir::program::FunctionPhase::Runtime,
                            inline: false,
                            pure: false,
                            is_unsafe: false,
                            declaration: *fn_id,
                            name: "get".into(),
                            parameters: vec![],
                            signature: Term::Function {
                                parameters: vec![],
                                result: Box::new(Term::Primitive(Primitive::Void)),
                            },
                            type_parameters: vec![],
                            requirements: vec![],
                            capabilities: vec![],
                            defaults: vec![],
                            preconditions: vec![],
                            postconditions: vec![],
                            outcomes: None,
                            result_reachability: vec![],
                            result_guarantees: vec![],
                            result_binding: None,
                            result_type_binder: None,
                            entry_snapshots: vec![],
                            env_parameters: vec![],
                        },
                        body: Expr {
                            source: request.source,
                            ty: Term::Primitive(Primitive::Void),
                            kind: K::Unit,
                        },
                        runtime_deliveries: BTreeMap::new(),
                    };
                    let fail = *fail_commit;
                    let src = request.source;
                    Ok(PreparedLocalDefBuild::Impl {
                        functions: vec![function],
                        implementations: vec![],
                        commit: Box::new(move || {
                            if fail {
                                Err(Error {
                                    kind: ErrorKind::Type,
                                    source: Some(src),
                                })
                            } else {
                                self.commits.set(self.commits.get() + 1);
                                Ok(())
                            }
                        }),
                    })
                }
                ServiceMode::Published(value) => Ok(PreparedLocalDefBuild::Published {
                    value: value.clone(),
                    functions: vec![],
                    implementations: vec![],
                    commit: Box::new(|| {
                        self.commits.set(self.commits.get() + 1);
                        Ok(())
                    }),
                }),
            }
        }

        fn last_diagnostic(&self) -> Option<String> {
            None
        }
    }

    fn publish_expr(output: Term) -> Expr {
        let source = SourceRange { start: 5, end: 15 };
        Expr {
            source,
            ty: output,
            kind: K::PublishLocalDef {
                template: DeclarationId {
                    package: 1,
                    local: 99,
                },
                captures: vec![
                    (
                        LocalId { owner: 2, index: 0 },
                        Expr {
                            source: SourceRange { start: 6, end: 8 },
                            ty: Term::Primitive(Primitive::Type),
                            kind: K::TypeValue(Term::Primitive(Primitive::U32)),
                        },
                    ),
                    (
                        LocalId { owner: 2, index: 1 },
                        Expr {
                            source: SourceRange { start: 9, end: 11 },
                            ty: Term::Primitive(Primitive::Bool),
                            kind: K::Literal(Literal::Bool(true)),
                        },
                    ),
                    (
                        LocalId { owner: 2, index: 2 },
                        Expr {
                            source: SourceRange { start: 12, end: 14 },
                            ty: Term::Primitive(Primitive::Symbol),
                            kind: K::Literal(Literal::Symbol("tag".into())),
                        },
                    ),
                ],
            },
        }
    }

    fn run_expr(vm: &mut Interpreter<'_>, body: &Expr, compiled: bool) -> Result<Value, Error> {
        let flow = if compiled {
            let code = Arc::new(comptime_compiler::compile(body, &mut 1000).unwrap());
            vm.execute_code(&code, &mut Environment::new())?
        } else {
            vm.eval(body, &mut Environment::new())?
        };
        match flow {
            Flow::Value(value) => Ok(value),
            other => panic!("expected Flow::Value, got {other:?}"),
        }
    }

    #[test]
    fn publish_local_def_struct_works_in_tree_walk_and_bytecode() {
        let package = Package::default();
        let body = publish_expr(Term::Primitive(Primitive::Type));
        let fresh_decl = DeclarationId {
            package: 1,
            local: 500,
        };
        for compiled in [false, true] {
            let service = LocalDefTestService {
                seen: RefCell::new(vec![]),
                commits: Cell::new(0),
                mode: ServiceMode::Struct(fresh_decl),
            };
            let mut vm = Interpreter::for_comptime(&package, Budget::default())
                .unwrap()
                .with_definition_service(&service);
            let value = run_expr(&mut vm, &body, compiled).expect("publish local struct");
            assert_eq!(
                value,
                Value::Type(Term::Nominal {
                    declaration: fresh_decl,
                    arguments: vec![],
                })
            );
            assert_eq!(service.commits.get(), 1);
            let seen = service.seen.borrow();
            assert_eq!(seen.len(), 1);
            assert_eq!(
                seen[0].template,
                DeclarationId {
                    package: 1,
                    local: 99,
                }
            );
            assert_eq!(seen[0].captures.len(), 3);
            assert_eq!(seen[0].captures[0].1, Term::Primitive(Primitive::U32));
            assert_eq!(seen[0].captures[1].1, Term::Bool(true));
            assert_eq!(seen[0].captures[2].1, Term::Symbol("tag".into()));
            assert!(seen[0].to_string().contains("(local-def-build"));
            assert!(vm.structs.contains_key(&fresh_decl));
        }
    }

    #[test]
    fn publish_local_def_impl_returns_unit_and_rolls_back_on_commit_failure() {
        let package = Package::default();
        let body = publish_expr(Term::Primitive(Primitive::Void));
        let fn_id = DeclarationId {
            package: 1,
            local: 600,
        };
        for compiled in [false, true] {
            let service = LocalDefTestService {
                seen: RefCell::new(vec![]),
                commits: Cell::new(0),
                mode: ServiceMode::Impl {
                    fn_id,
                    fail_commit: false,
                },
            };
            let mut vm = Interpreter::for_comptime(&package, Budget::default())
                .unwrap()
                .with_definition_service(&service);
            let value = run_expr(&mut vm, &body, compiled).expect("publish local impl");
            assert_eq!(value, Value::Unit);
            assert_eq!(service.commits.get(), 1);
            assert!(vm.published_functions.contains_key(&fn_id));

            let failing = LocalDefTestService {
                seen: RefCell::new(vec![]),
                commits: Cell::new(0),
                mode: ServiceMode::Impl {
                    fn_id,
                    fail_commit: true,
                },
            };
            let mut vm = Interpreter::for_comptime(&package, Budget::default())
                .unwrap()
                .with_definition_service(&failing);
            let err =
                run_expr(&mut vm, &body, compiled).expect_err("commit failure must propagate");
            assert_eq!(err.kind, ErrorKind::Type);
            assert_eq!(failing.commits.get(), 0);
            assert!(!vm.published_functions.contains_key(&fn_id));
        }
    }

    #[test]
    fn publish_local_def_published_supports_type_and_unit() {
        let package = Package::default();
        for compiled in [false, true] {
            let type_service = LocalDefTestService {
                seen: RefCell::new(vec![]),
                commits: Cell::new(0),
                mode: ServiceMode::Published(Some(Term::Primitive(Primitive::U64))),
            };
            let mut vm = Interpreter::for_comptime(&package, Budget::default())
                .unwrap()
                .with_definition_service(&type_service);
            let val = run_expr(
                &mut vm,
                &publish_expr(Term::Primitive(Primitive::Type)),
                compiled,
            )
            .expect("published type");
            assert_eq!(val, Value::Type(Term::Primitive(Primitive::U64)));
            assert_eq!(type_service.commits.get(), 1);

            let unit_service = LocalDefTestService {
                seen: RefCell::new(vec![]),
                commits: Cell::new(0),
                mode: ServiceMode::Published(None),
            };
            let mut vm = Interpreter::for_comptime(&package, Budget::default())
                .unwrap()
                .with_definition_service(&unit_service);
            let val = run_expr(
                &mut vm,
                &publish_expr(Term::Primitive(Primitive::Void)),
                compiled,
            )
            .expect("published unit");
            assert_eq!(val, Value::Unit);
            assert_eq!(unit_service.commits.get(), 1);
        }
    }

    #[test]
    fn publish_local_def_rejects_runtime_mode_with_phase_mismatch() {
        let package = Package::default();
        let body = publish_expr(Term::Primitive(Primitive::Void));
        for compiled in [false, true] {
            let mut vm = Interpreter::new(&package, Budget::default()).unwrap();
            let err = run_expr(&mut vm, &body, compiled)
                .expect_err("runtime publish_local_def must fail");
            assert_eq!(err.kind, ErrorKind::PhaseMismatch);
        }
    }
}
