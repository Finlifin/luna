//! Invocation-only execution of linear code. Runtime cleanup and mixed-stage
//! interpretation keep their existing paths. No opcode recursively evaluates NIR.
use super::*;
use comptime_compiler::{
    Op, Program,
    declaration_inputs::{BoundExports, PreparationSite},
};

mod bindings;

#[path = "bytecode_interface.rs"]
mod interface;
mod preparation;

pub(super) use preparation::{MethodContinuation, MethodWait, Preparation};

/// Stack-local output of one driver poll. The instruction supplies this
/// location only after successfully storing the value in the active call.
pub(super) enum OperandPoll {
    Skip,
    Next,
    Supplied(OperandSite),
}

pub(super) struct OperandSite {
    pub(super) source: SourceRange,
    pub(super) parameter: usize,
}

pub(super) struct Frame {
    code: Arc<Program>,
    environment: Environment,
    imported: bindings::Imports,
    exports: Option<Arc<BoundExports>>,
    terminal: bool,
    interface: Option<Box<interface::InterfaceCall>>,
    waiting: Option<Waiting>,
    preparations: preparation::Authority,
    calls: Vec<(usize, PendingCall)>,
    newtype_conversions: BTreeMap<usize, nir::newtypes::Conversion>,
    error_conversions: BTreeMap<usize, comptime_compiler::ErrorConversion>,
    list_operations: BTreeMap<usize, (Term, Option<Term>)>,
    finishing_instance: Option<Box<InstanceConstruction>>,
    instance_methods: BTreeMap<usize, comptime_compiler::methods::Method>,
    closures: BTreeMap<usize, PendingClosure>,
    bit_updates: BTreeMap<usize, (Arc<comptime_compiler::bit_updates::Plan>, usize, usize)>,
    prepared_inputs: BTreeMap<usize, super::normal_types::Prepared>,
    staged: Option<Box<staged_bytecode::State>>,
    pc: usize,
    slots: Vec<Option<Value>>,
    prepared_types: Vec<Option<Term>>,
    scopes: Vec<LocalScope>,
    pattern_inputs: BTreeMap<usize, (usize, usize)>,
    type_patterns: BTreeMap<usize, super::type_patterns::TypePattern>,
}

#[derive(Default)]
struct LocalScope {
    instance: Option<Box<InstanceConstruction>>,
    locals: Vec<usize>,
    previous: BTreeMap<usize, Option<Value>>,
    exports: BTreeSet<usize>,
    type_patterns: Vec<usize>,
}

impl Frame {
    // A cancelled lexical fragment may still need to restore its caller bindings.
    pub(super) fn cancel(&mut self) {
        self.terminal = true;
        self.waiting = None;
    }

    fn prepare_type(
        &mut self,
        register: usize,
        ty: Term,
        source: SourceRange,
    ) -> Result<(), Error> {
        let slot = self.code.prepared_type_slot(register).ok_or(Error {
            kind: ErrorKind::InvalidControlFlow,
            source: Some(source),
        })?;
        self.prepared_types[slot] = Some(ty);
        Ok(())
    }

    fn prepared_type(&self, register: usize) -> Option<&Term> {
        self.prepared_types[self.code.prepared_type_slot(register)?].as_ref()
    }

    fn take_type(&mut self, register: usize) -> Option<Term> {
        self.prepared_types[self.code.prepared_type_slot(register)?].take()
    }

    fn pattern_binding(
        &mut self,
        slot: usize,
        value: Option<Value>,
        exported: bool,
    ) -> Result<(), Error> {
        let scope = self.scopes.last_mut().ok_or(Error {
            kind: ErrorKind::InvalidControlFlow,
            source: None,
        })?;
        scope
            .previous
            .entry(slot)
            .or_insert_with(|| self.slots[slot].clone());
        if exported {
            scope.exports.insert(slot);
        } else {
            scope.exports.remove(&slot);
        }
        self.slots[slot] = value;
        Ok(())
    }

    fn leave_scope(&mut self) -> Result<Option<Box<InstanceConstruction>>, Error> {
        let scope = self.scopes.pop().ok_or(Error {
            kind: ErrorKind::InvalidControlFlow,
            source: None,
        })?;
        for identity in scope.type_patterns {
            self.type_patterns.remove(&identity);
        }
        for slot in scope.locals {
            self.slots[slot] = None;
        }
        for (slot, previous) in scope.previous {
            self.slots[slot] = previous;
        }
        Ok(scope.instance)
    }

    pub(super) fn delivered_operand(
        &mut self,
        slot: usize,
    ) -> Result<(&Value, &Value, &mut Option<OperandCall>), Error> {
        let (_, call) = self.calls.last_mut().ok_or(Error {
            kind: ErrorKind::InvalidControlFlow,
            source: None,
        })?;
        let operand = call.operands.supplied(slot).ok_or(Error {
            kind: ErrorKind::InvalidCallPlan,
            source: None,
        })?;
        Ok((&call.callee, operand, &mut call.operand_identity))
    }

    fn current_call(&mut self, register: usize) -> Option<&mut PendingCall> {
        self.calls
            .last_mut()
            .filter(|(id, _)| *id == register)
            .map(|(_, call)| call)
    }

    fn unwind_to(&mut self, depth: usize, calls: usize, source: SourceRange) -> Result<(), Error> {
        if depth > self.scopes.len() || calls > self.calls.len() {
            return Err(Error {
                kind: ErrorKind::InvalidControlFlow,
                source: Some(source),
            });
        }
        self.calls.truncate(calls);
        while self.scopes.len() > depth {
            self.leave_scope()?;
        }
        Ok(())
    }

    fn commit_scope(&mut self) -> Result<(), Error> {
        let scope = self.scopes.pop().ok_or(Error {
            kind: ErrorKind::InvalidControlFlow,
            source: None,
        })?;
        if let Some(parent) = self.scopes.last_mut() {
            parent.locals.extend(scope.locals);
            parent.type_patterns.extend(scope.type_patterns);
            for (slot, previous) in scope.previous {
                parent.previous.entry(slot).or_insert(previous);
                if scope.exports.contains(&slot) {
                    parent.exports.insert(slot);
                } else {
                    parent.exports.remove(&slot);
                }
            }
        }
        Ok(())
    }
}

enum Waiting {
    Preparation(preparation::Ticket),
    Interface,
    Call(usize),
    Default {
        call: usize,
        destination: usize,
    },
    Plan {
        destination: usize,
        borrowed: Vec<(LocalId, usize)>,
    },
}

struct PendingCall {
    callee: Value,
    operand_identity: Option<OperandCall>,
    trait_defaults: Option<method_catalog::Inputs<Term>>,
    interface: Option<(nir::contracts::ProgramContract, Vec<LocalId>)>,
    operands: call_operands::CallOperands,
}

struct PendingClosure {
    constructor: Arc<comptime_compiler::closures::Constructor>,
    environment: Environment,
    next: usize,
}

#[derive(Debug)]
pub(super) enum Progress {
    Prepare(Preparation),
    Associated {
        access: Arc<comptime_compiler::associated::Access>,
        source: SourceRange,
    },
    Contract {
        expression: Arc<Expr>,
        environment: Environment,
    },
    TypeInputPlan {
        selected: Option<Value>,
        plan: Arc<comptime_compiler::DeclarationInputPlan>,
        register_collision: bool,
        environment: Environment,
    },
    Default {
        expression: Arc<Expr>,
        environment: Environment,
    },
    Call {
        callee: Value,
        arguments: Vec<Value>,
    },
    Suspended,
    Complete(Flow),
}

enum InstanceOrigin {
    Function(dynamic_instances::FunctionTarget),
    Method(DeclarationId, usize),
}

struct InstanceConstruction {
    origin: InstanceOrigin,
    constructor: Arc<comptime_compiler::instances::Constructor>,
    arguments: dynamic_instances::ClauseArguments,
}

impl fmt::Display for InstanceConstruction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(instance-construction {}", self.constructor)?;
        match &self.origin {
            InstanceOrigin::Function(dynamic_instances::FunctionTarget::Declaration(id)) => {
                write!(f, " (declaration {id})")?
            }
            InstanceOrigin::Function(dynamic_instances::FunctionTarget::Concrete(handle)) => {
                write!(f, " {}", handle.key())?
            }
            InstanceOrigin::Method(interface, count) => {
                write!(f, " (interface {interface} {count})")?
            }
        }
        write!(f, " {})", self.arguments)
    }
}

impl fmt::Display for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(bytecode-frame (pc {}) (terminal {}) (registers",
            self.pc, self.terminal
        )?;
        for (slot, value) in self.slots.iter().enumerate() {
            if let Some(value) = value {
                write!(f, " (slot {slot} {value})")?;
            }
        }
        write!(f, ") (pattern-inputs")?;
        for (slot, (base, index)) in &self.pattern_inputs {
            write!(f, " (%{slot} (base %{base}) (field {index}))")?;
        }
        write!(f, ") (type-patterns")?;
        for (identity, state) in &self.type_patterns {
            write!(f, " (%{identity} {state})")?;
        }
        write!(f, ") (scopes")?;
        for scope in &self.scopes {
            write!(f, " (scope")?;
            for slot in &scope.locals {
                write!(f, " {slot}")?;
            }
            write!(f, " (pattern-previous")?;
            for (slot, value) in &scope.previous {
                write!(f, " (%{slot}")?;
                if let Some(value) = value {
                    write!(f, " {value}")?;
                }
                write!(f, ")")?;
            }
            write!(f, ") (exports")?;
            for slot in &scope.exports {
                write!(f, " %{slot}")?;
            }
            write!(f, ") (type-patterns")?;
            for identity in &scope.type_patterns {
                write!(f, " %{identity}")?;
            }
            write!(f, "))")?;
        }
        write!(f, ") (imported")?;
        for (binding, slot) in self.imported.bindings(&self.code) {
            write!(f, " ({binding} {slot})")?;
        }
        write!(f, ") (binding-exports")?;
        if let Some(exports) = &self.exports {
            write!(f, " {exports}")?;
        }
        write!(f, ") (waiting")?;
        match &self.waiting {
            Some(Waiting::Preparation(ticket)) => write!(f, " (preparation {ticket})")?,
            Some(Waiting::Interface) => write!(f, " (interface)")?,
            Some(Waiting::Plan {
                destination,
                borrowed,
            }) => {
                write!(f, " (plan %{destination} (borrowed")?;
                for (binding, slot) in borrowed {
                    write!(f, " ({binding} %{slot})")?;
                }
                write!(f, "))")?;
            }
            Some(Waiting::Call(destination)) => write!(f, " (call {destination})")?,
            Some(Waiting::Default { call, destination }) => {
                write!(f, " (default {call} {destination})")?
            }
            None => {}
        }
        write!(f, ")")?;
        if let Some(interface) = &self.interface {
            write!(f, " {interface}")?;
        }
        if let Some(staged) = &self.staged {
            write!(f, " {staged}")?;
        }
        write!(f, " (instance-inputs")?;
        for instance in self
            .scopes
            .iter()
            .filter_map(|scope| scope.instance.as_deref())
        {
            write!(f, " (evaluating {instance})")?;
        }
        if let Some(instance) = &self.finishing_instance {
            write!(f, " (freezing {instance})")?;
        }
        write!(f, ") (instance-methods")?;
        for (slot, method) in &self.instance_methods {
            write!(f, " (%{slot} {method})")?;
        }
        write!(f, ") (prepared-inputs")?;
        for (slot, inputs) in &self.prepared_inputs {
            write!(f, " (%{slot} {inputs})")?;
        }
        write!(f, ") (calls")?;
        for (id, call) in &self.calls {
            write!(f, " ({id} (callee {})", call.callee)?;
            if let Some(inputs) = &call.trait_defaults {
                write!(f, " {inputs}")?;
            }
            write!(f, " {})", call.operands)?;
        }
        write!(f, ") (closures")?;
        for (id, closure) in &self.closures {
            write!(
                f,
                " (%{id} (next {}) {} (environment",
                closure.next, closure.constructor
            )?;
            for (binding, value) in &closure.environment {
                write!(f, " ({binding} {value})")?;
            }
            write!(f, "))")?;
        }
        write!(f, ") (environment-bindings {}))", self.environment.len())
    }
}

pub(super) struct InputFrame {
    pub code: Frame,
    pub finish: InputFinish,
}

pub(super) enum InputFinish {
    Ready,
    Staged { depth: usize, source: SourceRange },
}

pub(super) struct InputResult {
    pub flow: Result<Flow, Error>,
    pub environment: Environment,
    pub staged: Option<normal_inputs::StagedNormalInput>,
}

impl fmt::Display for InputFinish {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready => write!(f, "(input-finish ready)"),
            Self::Staged { depth, source } => write!(
                f,
                "(input-finish staged (depth {depth}) (source {} {}))",
                source.start, source.end
            ),
        }
    }
}

impl fmt::Display for InputFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(input-frame {} {})", self.finish, self.code)
    }
}

impl InputFinish {
    pub fn complete(
        self,
        vm: &mut Interpreter<'_>,
        mut code: Frame,
        mut flow: Result<Flow, Error>,
    ) -> InputResult {
        let mut staged = None;
        match self {
            Self::Ready => {}
            Self::Staged { depth, source } => {
                vm.depth = depth;
                if matches!(&flow, Ok(Flow::Value(_))) {
                    match code
                        .staged
                        .as_mut()
                        .and_then(|state| state.completed.take())
                    {
                        Some(value) => staged = Some(value),
                        None => flow = Err(vm.failure(ErrorKind::InvalidControlFlow, Some(source))),
                    }
                }
            }
        }
        let (flow, environment) = code.complete_environment(flow);
        InputResult {
            flow,
            environment,
            staged,
        }
    }
}

impl Frame {
    pub(super) fn deliver(&mut self, value: Value) -> Result<(), Error> {
        let Some(Waiting::Call(destination)) = self.waiting else {
            return Err(Error {
                kind: ErrorKind::InvalidControlFlow,
                source: None,
            });
        };
        self.waiting = None;
        self.slots[destination] = Some(value);
        Ok(())
    }

    fn receive_plan(
        &mut self,
        result: Result<Flow, Error>,
        environment: Environment,
    ) -> Result<Option<Flow>, Error> {
        let Some(Waiting::Plan {
            destination,
            borrowed,
        }) = self.waiting.take()
        else {
            return Err(Error {
                kind: ErrorKind::InvalidControlFlow,
                source: None,
            });
        };
        self.environment = environment;
        let mut missing = false;
        self.environment.take_bindings(&borrowed, |_, slot, value| {
            missing |= value.is_none();
            self.slots[slot] = value;
        });
        if missing {
            return Err(Error {
                kind: ErrorKind::MissingBinding,
                source: None,
            });
        }

        let flow = result?;
        let target = match flow {
            Flow::Value(value) => {
                self.slots[destination] = Some(value);
                return Ok(None);
            }
            Flow::Break(id) | Flow::Continue(id) => id,
            flow => return Ok(Some(flow)),
        };
        // The saved PC points past the plan. An intermediate input frame
        // propagates the transfer until its lexical owner restores the loop.
        let at = self.pc - 1;
        let Some(region) = self.code.enclosing_loop(target, at) else {
            return Ok(Some(flow));
        };
        self.unwind_to(
            region.scope_depth,
            region.call_depth,
            self.code.instructions()[at].source,
        )?;
        self.pc = if matches!(flow, Flow::Break(_)) {
            region.end
        } else {
            region.start
        };
        Ok(None)
    }

    pub(super) fn receive(
        &mut self,
        result: Result<Flow, Error>,
        bindings: invocation::ReturnedEnvironment,
    ) -> Result<Option<Flow>, Error> {
        use invocation::ReturnedEnvironment;
        let defaults = match bindings {
            ReturnedEnvironment::Lexical(env) => return self.receive_plan(result, env),
            ReturnedEnvironment::Private => None,
            ReturnedEnvironment::Declaration(env) => Some(env),
        };
        if matches!(self.waiting, Some(Waiting::Interface)) {
            let interface = self.interface.as_mut().ok_or(Error {
                kind: ErrorKind::InvalidControlFlow,
                source: None,
            })?;
            interface.receive(result, defaults)?;
            self.waiting = None;
            return Ok(None);
        }
        if let Some(environment) = defaults {
            let Some(Waiting::Default { call, destination }) = self.waiting else {
                return Err(Error {
                    kind: ErrorKind::InvalidControlFlow,
                    source: None,
                });
            };
            let pending = self.current_call(call).ok_or(Error {
                kind: ErrorKind::InvalidControlFlow,
                source: None,
            })?;
            pending.operands.defaults = environment;
            self.waiting = Some(Waiting::Call(destination));
        }
        match result? {
            Flow::Value(value) => {
                self.deliver(value)?;
                Ok(None)
            }
            flow => {
                self.waiting = None;
                Ok(Some(flow))
            }
        }
    }

    pub(super) fn restore_environment(mut self) -> Environment {
        while let Ok(Some(_)) | Ok(None) = (!self.scopes.is_empty())
            .then(|| self.leave_scope())
            .transpose()
        {
            if self.scopes.is_empty() {
                break;
            }
        }
        for (binding, slot) in self.imported.bindings(&self.code) {
            if let Some(value) = self.slots[slot].take() {
                self.environment.insert(binding, value);
            }
        }
        self.environment
    }
}

/// Only immutable code bodies are admitted. Neither invocation results nor
/// captured environments or failed lowering decisions are stored here.
/// A cache entry always owns executable code; absence only means a cache miss.
#[derive(Default)]
pub(super) struct CodeCache {
    entries: BTreeMap<CodeOrigin, Arc<Program>>,
    owned: BTreeMap<usize, OwnedCode>,
    recency: BTreeMap<CodeKey, u64>,
    order: BTreeMap<u64, CodeKey>,
    clock: u64,
    weight: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CodeKey {
    Named(CodeOrigin),
    Owned(usize),
}

// Borrowed fragments belong to this VM's immutable source lifetime. Unlike the
// session cache, this table never outlives or moves between source worlds.
#[derive(Default)]
pub(super) struct BorrowedCodeCache<'a> {
    entries: BTreeMap<BorrowedBody<'a>, Arc<Program>>,
    weight: usize,
}

#[derive(Clone, Copy)]
struct BorrowedBody<'a>(&'a Expr);

impl PartialEq for BorrowedBody<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for BorrowedBody<'_> {}

impl PartialOrd for BorrowedBody<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BorrowedBody<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.0 as *const Expr as usize).cmp(&(other.0 as *const Expr as usize))
    }
}

impl<'a> BorrowedCodeCache<'a> {
    fn insert(&mut self, body: &'a Expr, program: Arc<Program>) {
        const LIMIT: usize = 100_000;
        let weight = CodeCache::program_weight(&program);
        if weight > LIMIT {
            return;
        }
        if self.weight + weight > LIMIT {
            self.entries.clear();
            self.weight = 0;
        }
        if let Some(previous) = self.entries.insert(BorrowedBody(body), program) {
            self.weight -= CodeCache::program_weight(&previous);
        }
        self.weight += weight;
    }
}

struct OwnedCode {
    body: std::sync::Weak<Expr>,
    program: Arc<Program>,
}

impl CodeCache {
    fn forget(&mut self, key: CodeKey) {
        if let Some(stamp) = self.recency.remove(&key) {
            self.order.remove(&stamp);
        }
    }

    fn touch(&mut self, key: CodeKey) {
        self.forget(key);
        if self.clock == u64::MAX {
            // Compact only on counter exhaustion; hits never accumulate stale
            // queue nodes, so recency metadata stays bounded by entry count.
            let keys: Vec<_> = self.order.values().copied().collect();
            self.order.clear();
            self.recency.clear();
            self.clock = 0;
            for key in keys {
                self.order.insert(self.clock, key);
                self.recency.insert(key, self.clock);
                self.clock += 1;
            }
        }
        self.order.insert(self.clock, key);
        self.recency.insert(key, self.clock);
        self.clock += 1;
    }

    fn named(&mut self, id: CodeOrigin) -> Option<Arc<Program>> {
        let program = self.entries.get(&id)?.clone();
        self.touch(CodeKey::Named(id));
        Some(program)
    }

    fn insert(&mut self, id: CodeOrigin, program: Arc<Program>) {
        self.forget(CodeKey::Named(id));
        if let Some(previous) = self.entries.remove(&id) {
            self.weight -= Self::program_weight(&previous);
        }
        if self.reserve(&program) {
            self.entries.insert(id, program);
            self.touch(CodeKey::Named(id));
        }
    }

    fn program_weight(program: &Program) -> usize {
        1 + program.storage_work() + program.locals().len() + program.registers()
    }

    fn reserve(&mut self, program: &Arc<Program>) -> bool {
        const LIMIT: usize = 100_000;
        let weight = Self::program_weight(program);
        if weight > LIMIT {
            return false;
        }
        if self.weight + weight > LIMIT {
            // Owned bodies are held weakly. Reclaim dead invocation fragments
            // before discarding reusable declaration code or live closure bodies.
            // Scan only under pressure, not on every insertion or cache hit.
            let retained_weight = &mut self.weight;
            let recency = &mut self.recency;
            let order = &mut self.order;
            self.owned.retain(|key, entry| {
                if entry.body.strong_count() == 0 {
                    *retained_weight -= Self::program_weight(&entry.program);
                    if let Some(stamp) = recency.remove(&CodeKey::Owned(*key)) {
                        order.remove(&stamp);
                    }
                    false
                } else {
                    true
                }
            });
        }
        while self.weight + weight > LIMIT {
            let Some((_, key)) = self.order.pop_first() else {
                break;
            };
            self.recency.remove(&key);
            let program = match key {
                CodeKey::Named(id) => self.entries.remove(&id),
                CodeKey::Owned(id) => self.owned.remove(&id).map(|entry| entry.program),
            };
            if let Some(program) = program {
                self.weight = self.weight.saturating_sub(Self::program_weight(&program));
            }
        }
        self.weight += weight;
        true
    }

    fn owned(&mut self, body: &Arc<Expr>) -> Option<Arc<Program>> {
        // This address is only an interpreter-local lookup index. A live weak
        // identity check prevents stale allocation reuse from selecting code.
        let key = Arc::as_ptr(body) as usize;
        let entry = self.owned.get(&key)?;
        if entry
            .body
            .upgrade()
            .is_some_and(|source| Arc::ptr_eq(&source, body))
        {
            let program = entry.program.clone();
            self.touch(CodeKey::Owned(key));
            return Some(program);
        }
        self.forget(CodeKey::Owned(key));
        if let Some(expired) = self.owned.remove(&key) {
            self.weight = self
                .weight
                .saturating_sub(Self::program_weight(&expired.program));
        }
        None
    }

    fn insert_owned(&mut self, body: &Arc<Expr>, program: Arc<Program>) {
        let key = Arc::as_ptr(body) as usize;
        self.forget(CodeKey::Owned(key));
        if let Some(previous) = self.owned.remove(&key) {
            self.weight -= Self::program_weight(&previous.program);
        }
        if self.reserve(&program) {
            self.owned.insert(
                key,
                OwnedCode {
                    body: Arc::downgrade(body),
                    program,
                },
            );
            self.touch(CodeKey::Owned(key));
        }
    }
}

impl<'a> Interpreter<'a> {
    pub fn bytecode_invocations(&self) -> usize {
        self.bytecode_invocations
    }

    pub fn bytecode_default_evaluations(&self) -> usize {
        self.bytecode_default_evaluations
    }

    pub fn bytecode_compilations(&self) -> usize {
        self.bytecode_compilations
    }

    /// Actual compilation work charged to invocation budgets, including failures.
    pub fn bytecode_compilation_steps(&self) -> u64 {
        self.bytecode_compilation_steps
    }

    fn compile_body(&mut self, body: &Expr) -> Result<Program, Error> {
        self.compile_bytecode(|session, fuel| session.compile(body, fuel))
    }

    pub(super) fn compile_bytecode<T>(
        &mut self,
        compile: impl FnOnce(
            &mut comptime_compiler::CompilationSession,
            &mut usize,
        ) -> Result<T, comptime_compiler::Error>,
    ) -> Result<T, Error> {
        self.bytecode_compilations += 1;
        // Compilation is actual invocation work, including unsuccessful probes.
        // Use the caller's remaining budget rather than an unrelated fixed cap;
        // cache hits bypass this function and do not pay this work again.
        let before = self.budget.steps;
        let available = usize::try_from(self.budget.steps).unwrap_or(usize::MAX);
        let mut remaining = available;
        let result = compile(&mut self.compilation_session, &mut remaining);
        self.budget.steps -= (available - remaining) as u64;
        self.bytecode_compilation_steps = self
            .bytecode_compilation_steps
            .saturating_add(before - self.budget.steps);
        match result {
            Ok(program) => Ok(program),
            Err(comptime_compiler::Error::Unsupported(source)) => {
                Err(self.failure(ErrorKind::Unsupported, Some(source)))
            }
            Err(comptime_compiler::Error::InvalidPreparation(source)) => {
                Err(self.failure(ErrorKind::Type, Some(source)))
            }
            Err(comptime_compiler::Error::UnresolvedTypeEvidence(source)) => {
                Err(self.failure(ErrorKind::TypeContractUnresolved, Some(source)))
            }
            Err(comptime_compiler::Error::Budget(source)) => {
                Err(self.failure(ErrorKind::StepsExhausted, Some(source)))
            }
            Err(comptime_compiler::Error::Depth(source)) => {
                Err(self.failure(ErrorKind::DepthExhausted, Some(source)))
            }
            Err(comptime_compiler::Error::InvalidControl(source)) => {
                Err(self.failure(ErrorKind::InvalidControlFlow, Some(source)))
            }
        }
    }

    pub(super) fn bytecode_invocation_available(&self) -> bool {
        self.comptime_only
            && self.bytecode_enabled
            && self.cleanup_schedule.is_none()
            && self.effect_state.environment.is_empty()
    }

    /// Returns `true` if `expr` contains a comptime algebraic-effect node in its
    /// current execution scope. Effect operations require the tree evaluator's
    /// continuation/handler machinery, so bodies containing them route directly
    /// to the tree evaluator instead of failing bytecode compilation.
    fn expr_contains_effect(expr: &Expr) -> bool {
        let mut fuel = 65_536usize;
        let mut found = false;
        let _ = nir::visit::expression_in_scope(expr, &mut fuel, |node, _| {
            if matches!(
                node.kind,
                nir::program::ExprKind::EffectRequest { .. }
                    | nir::program::ExprKind::EffectHandle { .. }
                    | nir::program::ExprKind::EffectRun { .. }
                    | nir::program::ExprKind::EffectComputation { .. }
                    | nir::program::ExprKind::EffectResume(_)
            ) {
                found = true;
                return Err(String::new());
            }
            Ok(())
        });
        found
    }

    pub(super) fn invocation_code(
        &mut self,
        body: &Expr,
        stable_code: Option<CodeOrigin>,
    ) -> Result<Option<Arc<Program>>, Error> {
        if !self.bytecode_invocation_available() {
            return Ok(None);
        }
        // Decide the execution route before any instruction has run.
        if let Some(id) = stable_code {
            if let Some(program) = self.bytecode_cache.named(id) {
                return Ok(Some(program));
            }
            if Self::expr_contains_effect(body) {
                return Ok(None);
            }
            // The invocation boundary supplies either immutable package code
            // or a validated input-independent prepared body of that declaration.
            let program = Arc::new(self.compile_body(body)?);
            self.bytecode_cache.insert(id, program.clone());
            Ok(Some(program))
        } else {
            if Self::expr_contains_effect(body) {
                return Ok(None);
            }
            Ok(Some(Arc::new(self.compile_body(body)?)))
        }
    }

    pub(super) fn borrowed_invocation_code(
        &mut self,
        body: &'a Expr,
    ) -> Result<Option<Arc<Program>>, Error> {
        if !self.bytecode_invocation_available() {
            return Ok(None);
        }
        if let Some(program) = self.borrowed_code_cache.entries.get(&BorrowedBody(body)) {
            return Ok(Some(program.clone()));
        }
        if Self::expr_contains_effect(body) {
            return Ok(None);
        }
        // Failures preserve their source and never select another evaluator.
        // Only successfully compiled immutable code is eligible for reuse.
        let program = Arc::new(self.compile_body(body)?);
        self.borrowed_code_cache.insert(body, program.clone());
        Ok(Some(program))
    }

    pub(super) fn owned_invocation_code(
        &mut self,
        body: &Arc<Expr>,
    ) -> Result<Option<Arc<Program>>, Error> {
        if !self.bytecode_invocation_available() {
            return Ok(None);
        }
        if let Some(program) = self.bytecode_cache.owned(body) {
            return Ok(Some(program));
        }
        if Self::expr_contains_effect(body) {
            return Ok(None);
        }
        let program = Arc::new(self.compile_body(body)?);
        self.bytecode_cache.insert_owned(body, program.clone());
        Ok(Some(program))
    }

    /// Staged input fragments actually started, including failed evaluations.
    pub fn bytecode_staged_inputs(&self) -> usize {
        self.bytecode_staged_inputs
    }

    pub(super) fn start_staged_input(
        &mut self,
        input: &nir::program::NormalFormArgument,
        environment: &mut Environment,
        depth: usize,
    ) -> Result<Option<InputFrame>, Error> {
        if !self.bytecode_invocation_available() {
            return Ok(None);
        }
        let compiled = self.contextual_input_code(input, None)?;
        let mut code = self.start_frame(&compiled, environment)?;
        code.staged = Some(Box::new(staged_bytecode::State::at_depth(
            depth, self.depth,
        )));
        self.bytecode_staged_inputs += 1;
        Ok(Some(InputFrame {
            code,
            finish: InputFinish::Staged {
                depth: self.depth,
                source: input.source(),
            },
        }))
    }

    pub(super) fn start_expression_input(
        &mut self,
        expression: &Expr,
        environment: &mut Environment,
    ) -> Result<Option<InputFrame>, Error> {
        let Some(code) = self.lexical_expression_code(expression)? else {
            return Ok(None);
        };
        let code = self.start_frame(&code, environment)?;
        Ok(Some(InputFrame {
            code,
            finish: InputFinish::Ready,
        }))
    }

    pub(super) fn start_contextual_input(
        &mut self,
        input: &nir::program::NormalFormArgument,
        expected: &Term,
        environment: &mut Environment,
    ) -> Result<Option<InputFrame>, Error> {
        if !self.bytecode_invocation_available() {
            return Ok(None);
        }
        let compiled = self.contextual_input_code(input, Some(expected))?;
        let code = self.start_frame(&compiled, environment)?;
        self.bytecode_contextual_inputs += 1;
        Ok(Some(InputFrame {
            code,
            finish: InputFinish::Ready,
        }))
    }

    pub(super) fn interpret_contextual_input(
        &mut self,
        input: &nir::program::NormalFormArgument,
        expected: &Term,
        environment: &mut Environment,
    ) -> Result<Flow, Error> {
        let mut literals = BTreeMap::new();
        self.prepare_normal_argument(input, expected, &mut literals, 0)?;
        self.eval_normal_argument(input, &mut literals, environment)
    }

    pub fn bytecode_contextual_inputs(&self) -> usize {
        self.bytecode_contextual_inputs
    }

    pub(super) fn lexical_expression_code(
        &mut self,
        body: &Expr,
    ) -> Result<Option<Arc<Program>>, Error> {
        if !self.bytecode_invocation_available() || Self::expr_contains_effect(body) {
            return Ok(None);
        }
        self.compile_bytecode(|session, fuel| session.compile_lexical_expression(body, fuel))
            .map(|code| Some(Arc::new(code)))
    }

    pub(super) fn start_input_preparation(
        &mut self,
        site: PreparationSite<'_>,
        environment: &mut Environment,
    ) -> Result<Option<InputFrame>, Error> {
        if !self.bytecode_invocation_available() {
            return Ok(None);
        }
        let fragment = match site.compiled(&self.compilation_session) {
            Some(fragment) => fragment,
            None => self.compile_bytecode(|session, fuel| site.compile(session, fuel))?,
        };
        let source = Some(fragment.exports.source());
        for (binding, _) in fragment.exports.bindings() {
            self.tick(source)?;
            if environment.contains_key(binding) {
                return Err(self.failure(ErrorKind::Type, source));
            }
        }
        let mut code = self.start_frame(&fragment.program, environment)?;
        code.exports = Some(fragment.exports);
        self.bytecode_input_preparations += 1;
        Ok(Some(InputFrame {
            code,
            finish: InputFinish::Ready,
        }))
    }

    pub fn bytecode_input_preparations(&self) -> usize {
        self.bytecode_input_preparations
    }

    fn bytecode_pattern_input<'frame>(
        &mut self,
        frame: &'frame Frame,
        mut slot: usize,
        source: SourceRange,
    ) -> Result<&'frame Value, Error> {
        let mut path = Vec::new();
        while let Some((base, index)) = frame.pattern_inputs.get(&slot) {
            self.tick(Some(source))?;
            if path.len() >= frame.slots.len() {
                return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
            }
            path.push(*index);
            slot = *base;
        }
        let mut value = frame.slots[slot]
            .as_ref()
            .ok_or_else(|| self.failure(ErrorKind::MissingBinding, Some(source)))?;
        for index in path.into_iter().rev() {
            value = match value {
                Value::Tuple(fields)
                | Value::Array { values: fields, .. }
                | Value::Record { fields, .. }
                | Value::Variant { fields, .. } => fields.get(index),
                Value::AnonymousRecord(fields) => fields.get(index).map(|(_, value)| value),
                Value::Optional {
                    value: Some(value), ..
                }
                | Value::ErrorResult { value, .. }
                    if index == 0 =>
                {
                    Some(value.as_ref())
                }
                _ => None,
            }
            .ok_or_else(|| self.failure(ErrorKind::Type, Some(source)))?;
        }
        Ok(value)
    }

    pub(super) fn start_frame(
        &mut self,
        code: &Arc<Program>,
        environment: &mut Environment,
    ) -> Result<Frame, Error> {
        self.effect_charge(
            code.registers().saturating_add(code.prepared_type_count()),
            code.instructions().first().map(|i| i.source),
        )?;
        let mut frame = Frame {
            code: code.clone(),
            environment: std::mem::take(environment),
            imported: bindings::Imports::default(),
            exports: None,
            terminal: false,
            interface: None,
            waiting: None,
            preparations: preparation::Authority::default(),
            calls: Vec::new(),
            newtype_conversions: BTreeMap::new(),
            error_conversions: BTreeMap::new(),
            list_operations: BTreeMap::new(),
            finishing_instance: None,
            instance_methods: BTreeMap::new(),
            prepared_inputs: BTreeMap::new(),
            closures: BTreeMap::new(),
            bit_updates: BTreeMap::new(),
            staged: None,
            pc: 0,
            scopes: Vec::new(),
            pattern_inputs: BTreeMap::new(),
            type_patterns: BTreeMap::new(),
            slots: (0..code.registers()).map(|_| None).collect(),
            prepared_types: (0..code.prepared_type_count()).map(|_| None).collect(),
        };
        frame
            .environment
            .take_bindings(code.locals(), |index, slot, value| {
                if let Some(value) = value {
                    frame.imported.record(index);
                    frame.slots[slot] = Some(value);
                }
            });
        Ok(frame)
    }

    #[cfg(test)]
    pub(super) fn resume_frame(
        &mut self,
        frame: &mut Frame,
        quantum: usize,
    ) -> Result<Progress, Error> {
        self.resume_frame_until_operand(frame, quantum, &mut OperandPoll::Skip)
    }

    pub(super) fn resume_frame_until_operand(
        &mut self,
        frame: &mut Frame,
        quantum: usize,
        operand: &mut OperandPoll,
    ) -> Result<Progress, Error> {
        if frame.terminal || frame.waiting.is_some() {
            return Err(self.failure(ErrorKind::InvalidControlFlow, None));
        }
        let result = self.run_frame(frame, quantum, operand);
        // A failed instruction may have consumed operands or changed storage.
        // Such a frame is terminal; resumption must never replay that work.
        if matches!(result, Ok(Progress::Complete(_)) | Err(_)) {
            frame.terminal = true;
        }
        result
    }

    fn run_frame(
        &mut self,
        frame: &mut Frame,
        quantum: usize,
        operand: &mut OperandPoll,
    ) -> Result<Progress, Error> {
        if let Some(mut interface) = frame.interface.take() {
            match interface.advance(self)? {
                interface::Step::Suspend(progress) => {
                    frame.interface = Some(interface);
                    frame.waiting = Some(Waiting::Interface);
                    return Ok(progress);
                }
                interface::Step::Complete(value) => {
                    frame.slots[interface.destination] = Some(value)
                }
            }
        }
        let code = frame.code.clone();
        for _ in 0..quantum {
            let instruction = code
                .instructions()
                .get(frame.pc)
                .ok_or_else(|| self.failure(ErrorKind::InvalidControlFlow, None))?;
            let source = instruction.source;
            if matches!(&instruction.op, Op::Stage(operation) if !matches!(operation.as_ref(), comptime_compiler::staged_inputs::Instruction::Enter))
            {
                self.effect_charge(1, Some(source))?;
            } else {
                self.tick(Some(source))?;
            }
            frame.pc += 1;
            let missing = || Error {
                kind: ErrorKind::MissingBinding,
                source: Some(source),
            };
            match &instruction.op {
                Op::BeginInstance { constructor } => {
                    let origin = self.admit_dynamic_trait_instance(
                        constructor.declaration,
                        constructor.arity,
                        &constructor.output,
                        source,
                    )?;
                    let origin = match origin {
                        Some((interface, count)) => InstanceOrigin::Method(interface, count),
                        None => InstanceOrigin::Function(self.admit_dynamic_function_instance(
                            constructor.declaration,
                            constructor.arity,
                            constructor.link.clone(),
                            &constructor.output,
                            source,
                        )?),
                    };
                    let scope = frame
                        .scopes
                        .last_mut()
                        .ok_or_else(|| self.failure(ErrorKind::InvalidControlFlow, Some(source)))?;
                    scope.instance = Some(Box::new(InstanceConstruction {
                        origin,
                        constructor: constructor.clone(),
                        arguments: Default::default(),
                    }));
                }
                Op::RetainInstanceArgument { value } => {
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    let instance = frame
                        .scopes
                        .last_mut()
                        .and_then(|scope| scope.instance.as_mut())
                        .ok_or_else(|| self.failure(ErrorKind::InvalidControlFlow, Some(source)))?;
                    instance.arguments.retain(value);
                }
                Op::FreezeInstanceArgument { domain } => {
                    let instance = frame
                        .finishing_instance
                        .as_mut()
                        .ok_or_else(|| self.failure(ErrorKind::InvalidControlFlow, Some(source)))?;
                    instance.arguments.freeze_next(self, domain, source)?;
                }
                Op::FinishInstance {
                    destination,
                    direct,
                } => {
                    let InstanceConstruction {
                        origin,
                        constructor,
                        arguments,
                    } = *frame
                        .finishing_instance
                        .take()
                        .ok_or_else(|| self.failure(ErrorKind::InvalidControlFlow, Some(source)))?;
                    let arguments = arguments.into_terms();
                    let origin = match origin {
                        InstanceOrigin::Method(interface, count) => (interface, count),
                        InstanceOrigin::Function(target) => {
                            frame.slots[*destination] =
                                Some(self.finish_dynamic_function_instance(
                                    target,
                                    &arguments,
                                    &constructor.output,
                                    source,
                                )?);
                            continue;
                        }
                    };
                    let instance = self.dynamic_trait_method(
                        constructor.declaration,
                        &constructor.output,
                        origin,
                        arguments,
                        source,
                    )?;
                    if *direct {
                        // Keep interface identity until call preparation. Resolving just
                        // the implementation here would erase its contract and defaults.
                        frame.instance_methods.insert(*destination, instance);
                    } else {
                        return frame.request_preparation(preparation::Operation::Method {
                            destination: *destination,
                            method: Arc::new(instance),
                        });
                    }
                }
                Op::PreparePredicate { valid } => {
                    if !valid {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    }
                }
                Op::CheckPredicate {
                    value,
                    condition_source,
                } => {
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    self.finish_predicate(
                        value,
                        source,
                        *condition_source,
                        &mut frame.environment,
                    )?;
                }

                Op::PrepareNewtypeConversion {
                    identity,
                    input,
                    output,
                } => {
                    let plan = self.prepare_newtype_conversion(input, output, source)?;
                    frame.newtype_conversions.insert(*identity, plan);
                }
                Op::FinishNewtypeConversion {
                    identity,
                    destination,
                    value,
                } => {
                    let plan = frame
                        .newtype_conversions
                        .remove(identity)
                        .ok_or_else(missing)?;
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    frame.slots[*destination] =
                        Some(self.complete_newtype_conversion(&plan, value, source)?);
                }
                Op::CheckBuildMetadata => self.check_build_metadata(source)?,
                Op::ReadBuildMetadata {
                    destination,
                    selector,
                    snapshot,
                } => {
                    let selector = frame.slots[*selector].take().ok_or_else(missing)?;
                    frame.slots[*destination] = Some(self.read_build_metadata(
                        snapshot.owner,
                        &snapshot.output,
                        &snapshot.entries,
                        selector,
                        source,
                    )?);
                }
                Op::CheckDefinitionBuild(build) => {
                    self.check_definition_build(&build.output, source)?
                }
                Op::BuildDefinition { .. } => {
                    // The operand has completed, but checked host publication
                    // belongs to the session. Retain its value in this frame
                    // until the owned request is serviced or cancelled.
                    return frame.request_preparation(preparation::Operation::Definition {
                        code: code.clone(),
                        instruction: frame.pc - 1,
                    });
                }
                Op::CheckPublishLocalDef(local_def) => {
                    self.check_publish_local_def(&local_def.output, source)?
                }
                Op::PublishLocalDef { .. } => {
                    return frame.request_preparation(preparation::Operation::Definition {
                        code: code.clone(),
                        instruction: frame.pc - 1,
                    });
                }
                Op::CheckObservation(observation) => self.check_observation(observation, source)?,
                Op::Observe {
                    destination,
                    value,
                    observation,
                } => {
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    frame.slots[*destination] =
                        Some(self.observe_value(observation, value, source)?);
                }

                Op::BeginBitUpdate { identity, plan } => {
                    frame.slots[plan.local].as_ref().ok_or_else(missing)?;
                    self.charge_preparation(plan.selections.len())?;
                    let width = self.check_bit_update_plan_layouts(
                        &plan.storage,
                        plan.layouts(),
                        &plan.value,
                        &plan.output,
                        source,
                    )?;
                    frame
                        .bit_updates
                        .insert(*identity, (plan.clone(), 0, width));
                }
                Op::SelectBitRange { identity, index } => {
                    use nir::program::BitSelectionLayout as L;
                    let (plan, offset, width) =
                        frame.bit_updates.get_mut(identity).ok_or_else(missing)?;
                    let selection = plan.selections.get(*index).ok_or_else(missing)?;
                    let mut inputs = Vec::new();
                    for input in selection.inputs() {
                        let value = frame.slots[input.register].take().ok_or_else(missing)?;
                        let location = if matches!(selection, L::Index(_)) {
                            input.source
                        } else {
                            source
                        };
                        self.check_retained_value(&value, &input.ty, Some(location))?;
                        inputs.push(value);
                    }
                    let mut inputs = inputs.into_iter();
                    let position = |value: Value, location| -> Result<usize, Error> {
                        let n = match value {
                            Value::Integer(n) => n.to_u128().ok(),
                            Value::UnsignedInteger(n) => Some(n),
                            Value::SignedInteger(n) => u128::try_from(n).ok(),
                            _ => None,
                        }
                        .and_then(|n| usize::try_from(n).ok());
                        n.ok_or_else(|| self.failure(ErrorKind::IndexOutOfBounds, Some(location)))
                    };
                    let (lo, hi, expected) = match selection {
                        L::Static { start, end } => (*start, *end, end.saturating_sub(*start)),
                        L::Index(input) => {
                            let val = inputs.next().ok_or_else(missing)?;
                            let lo = position(val, input.source)?;
                            let hi = lo.checked_add(1).ok_or_else(|| {
                                self.failure(ErrorKind::IndexOutOfBounds, Some(input.source))
                            })?;
                            (lo, hi, 1)
                        }
                        L::Window { start, end, width } => {
                            let lo = inputs.next().ok_or_else(missing)?;
                            let hi = inputs.next().ok_or_else(missing)?;
                            (
                                position(lo, start.source)?,
                                position(hi, end.source)?,
                                *width,
                            )
                        }
                    };
                    if lo > hi || hi > *width {
                        return Err(self.failure(ErrorKind::IndexOutOfBounds, Some(source)));
                    }
                    if hi - lo != expected {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    }
                    *offset = offset
                        .checked_add(lo)
                        .ok_or_else(|| self.failure(ErrorKind::IndexOutOfBounds, Some(source)))?;
                    *width = expected;
                }
                Op::FinishBitUpdate { identity, value } => {
                    let (plan, start, width) =
                        frame.bit_updates.remove(identity).ok_or_else(missing)?;
                    let end = start
                        .checked_add(width)
                        .ok_or_else(|| self.failure(ErrorKind::IndexOutOfBounds, Some(source)))?;
                    let Value::BitVec(rhs) = frame.slots[*value].take().ok_or_else(missing)? else {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    };
                    let target = frame.slots[plan.local].as_mut().ok_or_else(missing)?;
                    self.write_bit_place(
                        target,
                        &plan.fields,
                        &plan.storage,
                        start,
                        end,
                        rhs,
                        &plan.output,
                        source,
                    )?;
                }

                Op::BitOperand {
                    value,
                    requires_bits,
                } => {
                    let operand = frame.slots[*value].take().ok_or_else(missing)?;
                    frame.slots[*value] =
                        Some(self.prepare_bit_operand(operand, *requires_bits, source)?);
                }
                Op::Bits(op) => {
                    let comptime_compiler::BitsOp {
                        destination,
                        operation,
                        inputs,
                        output,
                    } = &**op;
                    frame.slots[*destination] = Some(self.bit_registers(
                        *operation,
                        inputs,
                        output,
                        &mut frame.slots,
                        source,
                    )?);
                }
                Op::BeginClosure {
                    closure,
                    constructor,
                } => {
                    self.closure_capture_types(
                        &constructor.ty,
                        constructor.parameters.len(),
                        constructor.captures.len(),
                        source,
                    )?;
                    frame.closures.insert(
                        *closure,
                        PendingClosure {
                            constructor: constructor.clone(),
                            environment: Environment::new(),
                            next: 0,
                        },
                    );
                }
                Op::Capture {
                    closure,
                    index,
                    value,
                } => {
                    let pending = frame.closures.get_mut(closure).ok_or_else(missing)?;
                    if *index != pending.next {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                    }
                    let constructor = &pending.constructor;
                    let (binding, ty) = constructor.captures.get(*index).ok_or_else(missing)?;
                    let capture_types = self.closure_capture_types(
                        &constructor.ty,
                        constructor.parameters.len(),
                        constructor.captures.len(),
                        source,
                    )?;
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    self.check_closure_capture(&value, ty, &capture_types[*index], source)?;
                    if constructor.parameters.contains(binding)
                        || pending.environment.contains_key(binding)
                    {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                    }
                    pending
                        .environment
                        .insert(*binding, Value::Storage(Storage::new(value)));
                    pending.next += 1;
                }
                Op::Closure {
                    closure,
                    destination,
                } => {
                    let pending = frame.closures.remove(closure).ok_or_else(missing)?;
                    let constructor = pending.constructor;
                    if pending.next != constructor.captures.len() {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                    }
                    self.effect_charge(
                        constructor.parameters.len() + constructor.captures.len(),
                        Some(source),
                    )?;
                    let mut fuel = usize::try_from(self.budget.steps).unwrap_or(usize::MAX);
                    let charged = nir::type_computations::charge_term(&constructor.ty, &mut fuel);
                    self.budget.steps = fuel as u64;
                    charged.map_err(|_| self.failure(ErrorKind::StepsExhausted, Some(source)))?;
                    self.events.push(Event::CreateClosure {
                        source,
                        captures: constructor.captures.len(),
                    });
                    frame.slots[*destination] = Some(Value::Closure(Arc::new(Closure {
                        definition_source: Some(source),
                        parameters: constructor.parameters.clone(),
                        environment: pending.environment,
                        capture_order: constructor.captures.iter().map(|(id, _)| *id).collect(),
                        body: constructor.body.clone(),
                        ty: constructor.ty.clone(),
                    })));
                }
                Op::TypeInputPlan(op) => {
                    let comptime_compiler::TypeInputPlanOp {
                        destination,
                        plan,
                        collisions,
                        environment: imports,
                        selected,
                    } = &**op;
                    let selected = selected
                        .map(|slot| frame.slots[slot].take().ok_or_else(missing))
                        .transpose()?;
                    self.effect_charge(
                        imports.len().saturating_add(collisions.len()),
                        Some(source),
                    )?;
                    let register_collision =
                        collisions.iter().any(|&slot| frame.slots[slot].is_some());
                    let mut environment = std::mem::take(&mut frame.environment);
                    let mut borrowed = Vec::new();
                    for &(binding, slot) in imports {
                        if let Some(value) = frame.slots[slot].take() {
                            environment.insert(binding, value);
                            borrowed.push((binding, slot));
                        }
                    }
                    frame.waiting = Some(Waiting::Plan {
                        destination: *destination,
                        borrowed,
                    });
                    return Ok(Progress::TypeInputPlan {
                        selected,
                        plan: plan.clone(),
                        register_collision,
                        environment,
                    });
                }
                Op::Stage(operation) => {
                    if let Some(flow) = frame
                        .staged
                        .get_or_insert_with(|| Box::new(staged_bytecode::State::default()))
                        .step(operation, &mut frame.slots, self, source)?
                    {
                        return Ok(Progress::Complete(flow));
                    }
                }
                Op::CheckListAppend { local, ty } => {
                    let observed = self.check_list_append(
                        frame.slots[*local].as_ref().ok_or_else(missing)?,
                        ty,
                        source,
                    )?;
                    frame.prepare_type(*local, observed, source)?;
                }
                Op::ListAppend {
                    local,
                    suffix,
                    ty: _,
                } => {
                    let ty = frame.take_type(*local).ok_or_else(missing)?;
                    let suffix = frame.slots[*suffix].take().ok_or_else(missing)?;
                    self.complete_list_append(
                        frame.slots[*local].as_mut().ok_or_else(missing)?,
                        suffix,
                        &ty,
                        source,
                    )?;
                }
                Op::PrepareListIndex {
                    destination,
                    contract,
                } => {
                    let ty = self.prepare_list_index(
                        &contract.ty,
                        &contract.list,
                        &contract.index,
                        source,
                    )?;
                    frame.prepare_type(*destination, ty, source)?;
                }
                Op::CheckIndexedList {
                    prepared,
                    value,
                    contract: _,
                } => {
                    let ty = frame.prepared_type(*prepared).ok_or_else(missing)?;
                    self.index_list_length(
                        frame.slots[*value].as_ref().ok_or_else(missing)?,
                        ty,
                        source,
                    )?;
                }
                Op::ListIndex {
                    destination,
                    list,
                    index,
                } => {
                    frame.take_type(*destination).ok_or_else(missing)?;
                    let list = frame.slots[*list].take().ok_or_else(missing)?;
                    let index = frame.slots[*index].take().ok_or_else(missing)?;
                    frame.slots[*destination] =
                        Some(self.complete_list_index(list, index, source)?);
                }
                Op::LocalListIndex(op) => {
                    let comptime_compiler::LocalListIndexOp {
                        destination,
                        contract: _,
                        list,
                        list_source,
                        index,
                    } = &**op;
                    let ty = frame.take_type(*destination).ok_or_else(missing)?;
                    use leaf_inputs::LocalSelector;
                    self.tick(Some(*list_source))?;
                    let list = frame.slots[*list].as_ref().ok_or_else(|| {
                        self.failure(ErrorKind::MissingBinding, Some(*list_source))
                    })?;
                    let index = self.compiled_leaf_selector(index, &code, &frame.slots)?;
                    let independent = matches!(
                        &index,
                        LocalSelector::Literal { .. }
                            | LocalSelector::Value(Some(Value::Integer(_)), _)
                    );
                    let Flow::Value(value) = self.read_local_list_index(
                        list,
                        &ty,
                        independent,
                        *list_source,
                        source,
                        |this| {
                            this.read_leaf_selector(Some(index)).and_then(|value| {
                                value
                                    .ok_or_else(|| {
                                        this.failure(ErrorKind::InvalidCallPlan, Some(source))
                                    })
                                    .map(Flow::Value)
                            })
                        },
                    )?
                    else {
                        return Err(self.failure(ErrorKind::InvalidControlFlow, Some(source)));
                    };
                    frame.slots[*destination] = Some(value);
                }
                Op::PrepareList { destination, list } => {
                    let (ty, _) =
                        self.prepare_list_construction(&list.ty, list.inputs.iter(), source)?;
                    frame.prepare_type(*destination, ty, source)?;
                }
                Op::List {
                    destination,
                    list: _,
                    values,
                } => {
                    let ty = frame.take_type(*destination).ok_or_else(missing)?;
                    let values = values
                        .iter()
                        .map(|slot| frame.slots[*slot].take().ok_or_else(missing))
                        .collect::<Result<_, _>>()?;
                    frame.slots[*destination] =
                        Some(self.complete_list_construction(&ty, values, source)?);
                }
                Op::PrepareListOperation {
                    destination,
                    operation,
                } => {
                    let ty = self.prepare_list_operation(
                        &operation.ty,
                        &operation.left,
                        operation.right.as_ref(),
                        source,
                    )?;
                    frame.list_operations.insert(*destination, ty);
                }
                Op::CheckListOperand {
                    right,
                    prepared,
                    value,
                    ty: _,
                } => {
                    let (left, rhs) = frame.list_operations.get(prepared).ok_or_else(missing)?;
                    let ty = if *right {
                        rhs.as_ref().ok_or_else(missing)?
                    } else {
                        left
                    };
                    self.list_operand_length(
                        frame.slots[*value].as_ref().ok_or_else(missing)?,
                        ty,
                        source,
                    )?;
                }
                Op::ListLength {
                    destination,
                    value,
                    ty: _,
                    local,
                    value_source,
                } => {
                    let (ty, _) = frame
                        .list_operations
                        .remove(destination)
                        .ok_or_else(missing)?;
                    let value = frame.slots[*value].as_ref().ok_or_else(|| {
                        self.failure(ErrorKind::MissingBinding, Some(*value_source))
                    })?;
                    let flow = if *local {
                        self.tick(Some(*value_source))?;
                        self.local_list_length(value, &ty, *value_source, source)?
                    } else {
                        let length = self.list_value_length(value, source)?;
                        self.list_length_value(length, source)?
                    };
                    let Flow::Value(value) = flow else {
                        return Err(self.failure(ErrorKind::InvalidControlFlow, Some(source)));
                    };
                    frame.slots[*destination] = Some(value);
                }
                Op::ListConcat {
                    destination,
                    left,
                    right,
                } => {
                    frame
                        .list_operations
                        .remove(destination)
                        .ok_or_else(missing)?;
                    let left = frame.slots[*left].take().ok_or_else(missing)?;
                    let right = frame.slots[*right].take().ok_or_else(missing)?;
                    let length = self.list_value_length(&left, source)?;
                    let other_length = self.list_value_length(&right, source)?;
                    let Flow::Value(value) =
                        self.complete_list_concat(left, right, length, other_length, source)?
                    else {
                        return Err(self.failure(ErrorKind::InvalidControlFlow, Some(source)));
                    };
                    frame.slots[*destination] = Some(value);
                }
                Op::LocalObjectAccess(op) => {
                    let comptime_compiler::LocalObjectAccessOp {
                        destination,
                        access,
                        receiver,
                        receiver_source,
                        selectors,
                    } = &**op;
                    let receiver = frame.slots[*receiver].as_ref().ok_or_else(|| {
                        self.failure(ErrorKind::MissingBinding, Some(*receiver_source))
                    })?;
                    if selectors.len() > 2 {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    }
                    let mut selected = [None, None];
                    for (destination, selector) in selected.iter_mut().zip(selectors) {
                        *destination =
                            Some(self.compiled_leaf_selector(selector, &code, &frame.slots)?);
                    }
                    let Flow::Value(value) = self.access_local_object(
                        access,
                        receiver,
                        *receiver_source,
                        selected,
                        source,
                    )?
                    else {
                        return Err(self.failure(ErrorKind::InvalidControlFlow, Some(source)));
                    };
                    frame.slots[*destination] = Some(value);
                }
                Op::BeginContextualInput { expected, input } => {
                    self.prepare_normal_shape(input, expected, &mut frame.prepared_inputs, 0)?;
                }
                Op::AppendNormalContainer {
                    parent,
                    value,
                    spread,
                    diverges,
                } => {
                    if *diverges {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    }
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    let parent = frame.prepared_inputs.get_mut(parent).ok_or_else(missing)?;
                    self.append_compiled_normal_container(parent, value, *spread, source)?;
                }
                Op::FinishNormalContainer { value, diverges } => {
                    if *diverges {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    }
                    let container = frame.prepared_inputs.remove(value).ok_or_else(missing)?;
                    frame.slots[*value] =
                        Some(self.finish_compiled_normal_container(container, source)?);
                }
                Op::NormalResult {
                    destination,
                    value,
                    diverges,
                } => {
                    if *diverges {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    }
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    frame.slots[*destination] = Some(value);
                }
                Op::NormalLiteral { destination } => {
                    let Some(super::normal_types::Prepared::Literal(value)) =
                        frame.prepared_inputs.remove(destination)
                    else {
                        return Err(missing());
                    };
                    frame.slots[*destination] = Some(value);
                }
                Op::AssociatedValue {
                    destination,
                    access,
                } => {
                    frame.waiting = Some(Waiting::Call(*destination));
                    return Ok(Progress::Associated {
                        access: access.clone(),
                        source,
                    });
                }
                Op::PrepareSnapshot { input, output } => {
                    self.prepare_snapshot(input, output, source)?;
                }
                Op::PrepareBitVecType { input, output } => {
                    self.prepare_bitvec_type(input, output, source)?
                }
                Op::BitVecType { destination, width } => {
                    let value = frame.slots[*width].take().ok_or_else(missing)?;
                    frame.slots[*destination] = Some(self.complete_bitvec_type(value, source)?);
                }
                Op::PrepareTypeConstructor(constructor) => {
                    let inputs: Vec<_> = constructor.inputs.iter().collect();
                    self.prepare_type_constructor(
                        &constructor.kind,
                        &constructor.ty,
                        &inputs,
                        source,
                    )?;
                }
                Op::CheckTypeConstructorInput {
                    constructor,
                    index,
                    value,
                } => {
                    let input = frame.slots[*value].take().ok_or_else(missing)?;
                    frame.slots[*value] = Some(Value::Type(self.check_type_constructor_input(
                        &constructor.kind,
                        *index,
                        constructor.inputs.len(),
                        input,
                        source,
                    )?));
                }
                Op::TypeConstructor {
                    destination,
                    constructor,
                    inputs,
                } => {
                    let types = inputs
                        .iter()
                        .map(|slot| match frame.slots[*slot].take() {
                            Some(Value::Type(ty)) => Ok(ty),
                            _ => Err(self.failure(ErrorKind::Type, Some(source))),
                        })
                        .collect::<Result<_, _>>()?;
                    frame.slots[*destination] =
                        Some(self.complete_type_constructor(&constructor.kind, types, source)?);
                }
                Op::PrepareTypeEqual { ty, inputs } => {
                    self.prepare_type_equal(ty, &inputs[0], &inputs[1], source)?
                }
                Op::TypeDescription(slot) => {
                    let value = frame.slots[*slot].take().ok_or_else(missing)?;
                    frame.slots[*slot] = Some(self.type_data(value, source)?);
                }
                Op::TypeIdentity(slot) => {
                    let value = frame.slots[*slot].take().ok_or_else(missing)?;
                    frame.slots[*slot] = Some(Value::Type(self.type_identity_term(value, source)?));
                }
                Op::CheckBool(slot) => {
                    let value = frame.slots[*slot].as_ref().ok_or_else(missing)?;
                    self.check_retained_value(
                        value,
                        &Term::Primitive(Primitive::Bool),
                        Some(source),
                    )?;
                }
                Op::TypeEqual {
                    destination,
                    left,
                    right,
                } => {
                    let Some(Value::Type(left)) = frame.slots[*left].take() else {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    };
                    let Some(Value::Type(right)) = frame.slots[*right].take() else {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    };
                    frame.slots[*destination] =
                        Some(self.complete_type_equal(left, right, source)?);
                }
                Op::CheckTemplateEqual { output, inputs } => {
                    self.check_template_equal(&inputs[0], &inputs[1], output, source)?;
                }
                Op::TemplateEqual {
                    destination,
                    left,
                    right,
                    inputs,
                } => {
                    let a = frame.slots[*left].take().ok_or_else(missing)?;
                    let b = frame.slots[*right].take().ok_or_else(missing)?;
                    frame.slots[*destination] =
                        Some(self.complete_template_equal(a, b, &inputs[0], &inputs[1], source)?);
                }
                Op::PrepareTypeKind { ty, operand }
                | Op::PrepareTypeQualified { ty, operand }
                | Op::PrepareTypeNotSized { ty, operand } => {
                    self.prepare_type_kind(ty, operand, source)?
                }
                Op::TypeKind {
                    destination,
                    kind,
                    operand,
                } => {
                    let operand = frame.slots[*operand].take().ok_or_else(missing)?;
                    frame.slots[*destination] =
                        Some(self.complete_type_kind_value(*kind, operand, source)?);
                }
                Op::TypeQualified {
                    destination,
                    qualifier,
                    operand,
                } => {
                    let operand = frame.slots[*operand].take().ok_or_else(missing)?;
                    frame.slots[*destination] =
                        Some(self.complete_type_qualified_value(*qualifier, operand, source)?);
                }
                Op::TypeNotSized {
                    destination,
                    operand,
                } => {
                    let operand = frame.slots[*operand].take().ok_or_else(missing)?;
                    frame.slots[*destination] =
                        Some(self.complete_type_not_sized_value(operand, source)?);
                }
                Op::FieldOperation(field_op) => {
                    let comptime_compiler::FieldOperationOp {
                        destination,
                        op,
                        operands,
                        ty,
                    } = &**field_op;
                    let mut values = Vec::with_capacity(operands.len());
                    for slot in operands {
                        values.push(frame.slots[*slot].take().ok_or_else(missing)?);
                    }
                    frame.slots[*destination] =
                        Some(self.complete_field_operation(op, values, ty, source)?);
                }
                Op::PrepareObjectAccess(access) => {
                    use comptime_compiler::objects::ObjectOperation;
                    match access.operation {
                        ObjectOperation::Query(query) => {
                            self.prepare_object_query(query, &access.ty, source)?
                        }
                        ObjectOperation::Edit(edit) => {
                            self.prepare_object_edit(edit, &access.ty, &access.input, source)?
                        }
                    }
                }
                Op::ObjectAccess {
                    destination,
                    access,
                    packet,
                } => {
                    use comptime_compiler::objects::ObjectOperation;
                    let packet = frame.slots[*packet].take().ok_or_else(missing)?;
                    let result = match access.operation {
                        ObjectOperation::Query(query) => {
                            self.complete_object_query(query, &access.ty, packet, source)?
                        }
                        ObjectOperation::Edit(edit) => self.complete_object_edit(
                            edit,
                            &access.ty,
                            &access.input,
                            packet,
                            source,
                        )?,
                    };
                    let Flow::Value(value) = result else {
                        return Err(self.failure(ErrorKind::InvalidControlFlow, Some(source)));
                    };
                    frame.slots[*destination] = Some(value);
                }
                Op::PrepareObject(object) => self.prepare_object(
                    &object.ty,
                    object.names.len(),
                    object.fields.len(),
                    object
                        .fields
                        .iter()
                        .any(|ty| *ty == Term::Primitive(Primitive::Never)),
                    source,
                )?,
                Op::CheckObjectEntry {
                    object,
                    index,
                    value,
                } => {
                    self.check_object_entry(
                        frame.slots[*value].as_ref().ok_or_else(missing)?,
                        &object.fields[*index],
                        object.names[*index].as_deref(),
                        source,
                    )?;
                }
                Op::Object {
                    destination,
                    object,
                    fields,
                } => {
                    let mut entries = Vec::with_capacity(fields.len());
                    for (index, slot) in fields.iter().enumerate() {
                        let value = ObjectValue {
                            ty: object.fields[index].clone(),
                            value: frame.slots[*slot].take().ok_or_else(missing)?,
                        };
                        entries.push(match &object.names[index] {
                            Some(key) => ObjectEntry::Property {
                                key: key.clone(),
                                value,
                            },
                            None => ObjectEntry::Value(value),
                        });
                    }
                    frame.slots[*destination] = Some(Value::Object(Object::from_entries(entries)));
                }
                Op::Tuple {
                    destination,
                    fields,
                } => {
                    let values = fields
                        .iter()
                        .map(|slot| frame.slots[*slot].take().ok_or_else(missing))
                        .collect::<Result<Vec<_>, _>>()?;
                    frame.slots[*destination] = Some(Value::Tuple(values));
                }
                Op::Array {
                    destination,
                    fields,
                    ty,
                } => {
                    let mut values = Vec::with_capacity(fields.len());
                    for field in fields {
                        let Some(value) = frame.slots.get_mut(*field).and_then(Option::take) else {
                            return Err(self.failure(ErrorKind::Type, Some(source)));
                        };
                        values.push(value);
                    }
                    frame.slots[*destination] = Some(Value::Array {
                        ty: ty.as_ref().clone(),
                        values,
                    });
                }

                Op::BeginTypePattern(op) => {
                    let comptime_compiler::BeginTypePatternOp {
                        identity,
                        destination,
                        value,
                        shape,
                    } = op.as_ref();
                    let input = self.bytecode_pattern_input(frame, *value, source)?;
                    let state = self.prepare_type_pattern(*shape, input)?;
                    let matched = state.is_some();
                    frame.type_patterns.remove(identity);
                    if let Some(state) = state {
                        frame
                            .scopes
                            .last_mut()
                            .ok_or_else(missing)?
                            .type_patterns
                            .push(*identity);
                        frame.type_patterns.insert(*identity, state);
                    }
                    frame.slots[*destination] = Some(Value::Bool(matched));
                }
                Op::TypePatternField {
                    identity,
                    destination,
                    value,
                    index,
                } => {
                    let mut state = frame.type_patterns.remove(identity).ok_or_else(missing)?;
                    let input = self.bytecode_pattern_input(frame, *value, source)?;
                    let value =
                        self.type_pattern_field(&mut state, input, *index, destination.is_none())?;
                    frame.type_patterns.insert(*identity, state);
                    if let Some(destination) = destination {
                        frame.slots[*destination] = Some(value.ok_or_else(missing)?);
                    }
                }
                Op::FinishTypePattern { identity } => {
                    frame.type_patterns.remove(identity).ok_or_else(missing)?;
                }
                Op::CheckPatternStructure {
                    destination,
                    value,
                    shape,
                } => {
                    let input = self.bytecode_pattern_input(frame, *value, source)?;
                    let matched = self.prepare_pattern_structure(shape.view(), input)?;
                    frame.slots[*destination] = Some(Value::Bool(matched));
                }
                Op::PatternStructureField {
                    destination,
                    value,
                    shape,
                    index,
                } => {
                    let input = self.bytecode_pattern_input(frame, *value, source)?;
                    self.pattern_structure_field(shape.view(), input, *index)?;
                    if let Some(destination) = destination {
                        frame.pattern_inputs.insert(*destination, (*value, *index));
                    }
                }
                Op::MatchLeaf {
                    destination,
                    value,
                    pattern,
                } => {
                    use comptime_compiler::leaf_patterns::Leaf;
                    self.tick(None)?;
                    let subject = self.bytecode_pattern_input(frame, *value, source)?;
                    if !matches!(pattern.as_ref(), Leaf::Wild) {
                        if matches!(subject, Value::AbstractValue { .. }) {
                            return Err(self.failure(ErrorKind::AbstractValueUnresolved, None));
                        }
                        if subject.lacks_pattern_shape() {
                            return Err(self.failure(ErrorKind::TypeContractUnresolved, None));
                        }
                    }
                    let matched = match pattern.as_ref() {
                        Leaf::Wild => true,
                        Leaf::Unit => matches!(subject, Value::Unit),
                        Leaf::OptionalAbsent => {
                            matches!(subject, Value::Optional { value: None, .. })
                        }
                        Leaf::Literal(literal) => self.match_literal_value(literal, subject)?,
                    };
                    frame.slots[*destination] = Some(Value::Bool(matched));
                }
                Op::CommitScope => frame.commit_scope()?,
                Op::BindPattern {
                    local,
                    value,
                    observe,
                } => {
                    let value = self.bytecode_pattern_input(frame, *value, source)?.clone();
                    if *observe {
                        if frame.slots[*local].is_some() {
                            return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                        }
                        if value.lacks_pattern_shape() {
                            return Err(
                                self.failure(ErrorKind::TypeContractUnresolved, Some(source))
                            );
                        }
                    }
                    frame.pattern_binding(*local, Some(value), !observe)?;
                }
                Op::ClearPatternAlias { local } => frame.pattern_binding(*local, None, false)?,
                Op::CheckPatternRemap(pairs) => {
                    let mut sources = BTreeSet::new();
                    let mut targets = BTreeSet::new();
                    for (from, to) in pairs.iter() {
                        self.tick(Some(source))?;
                        if !sources.insert(*from) || !targets.insert(*to) {
                            return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                        }
                    }
                }
                Op::RemapPattern(pairs) => {
                    let scope = frame.scopes.last().ok_or_else(missing)?;
                    self.effect_charge(scope.previous.len() + pairs.len() * 2, Some(source))?;
                    let sources: BTreeSet<_> = pairs.iter().map(|(from, _)| *from).collect();
                    let targets: BTreeSet<_> = pairs.iter().map(|(_, to)| *to).collect();
                    if sources.iter().any(|slot| !scope.exports.contains(slot))
                        || targets
                            .iter()
                            .any(|slot| scope.exports.contains(slot) && !sources.contains(slot))
                    {
                        return Err(self.failure(ErrorKind::InvalidCallPlan, Some(source)));
                    }
                    let restored_previous: BTreeMap<usize, Option<Value>> = sources
                        .difference(&targets)
                        .filter_map(|from| {
                            frame
                                .scopes
                                .last()
                                .and_then(|scope| scope.previous.get(from))
                                .map(|prev| (*from, prev.clone()))
                        })
                        .collect();
                    let values = pairs
                        .iter()
                        .map(|(from, to)| {
                            frame.slots[*from]
                                .clone()
                                .map(|value| (*to, value))
                                .ok_or_else(missing)
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    for (slot, value) in values {
                        frame.pattern_binding(slot, Some(value), true)?;
                    }
                    for from in sources.difference(&targets) {
                        let restored = restored_previous.get(from).cloned().flatten();
                        frame.pattern_binding(*from, restored, false)?;
                        if let Some(scope) = frame.scopes.last_mut() {
                            scope.exports.remove(from);
                            scope.previous.remove(from);
                        }
                    }
                }
                Op::InvalidControlFlow => {
                    return Err(self.failure(ErrorKind::InvalidControlFlow, Some(source)));
                }
                Op::NonExhaustiveMatch => {
                    return Err(self.failure(ErrorKind::NonExhaustiveMatch, Some(source)));
                }

                Op::PrepareOptional {
                    destination,
                    ty,
                    input,
                } => {
                    let ty = self.prepare_optional(
                        ty,
                        input.as_ref().map(|(ty, at)| (ty.as_ref(), *at)),
                        source,
                    )?;
                    frame.prepare_type(*destination, ty, source)?;
                }
                Op::Optional {
                    destination,
                    ty: _,
                    value,
                    value_source,
                } => {
                    let ty = frame.take_type(*destination).ok_or_else(missing)?;
                    let value = value
                        .map(|slot| frame.slots[slot].take().ok_or_else(missing))
                        .transpose()?;
                    frame.slots[*destination] =
                        Some(self.complete_optional(&ty, value, *value_source)?);
                }
                Op::PrepareError {
                    destination,
                    conversion,
                } => {
                    let plan = self.prepare_error_conversion(
                        conversion.conversion,
                        &conversion.input,
                        &conversion.output,
                        source,
                    )?;
                    frame.error_conversions.insert(*destination, plan);
                }
                Op::ErrorConvert {
                    destination,
                    value,
                    conversion: _,
                } => {
                    let conversion = frame
                        .error_conversions
                        .remove(destination)
                        .ok_or_else(missing)?;
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    self.check_value_type(&value, &conversion.input, Some(source))?;
                    frame.slots[*destination] = Some(self.complete_error_conversion(
                        conversion.conversion,
                        &conversion.input,
                        &conversion.output,
                        value,
                        source,
                    )?);
                }

                Op::PrepareAggregate { destination, ty } => {
                    let ty = self.prepare_aggregate(ty, source)?;
                    frame.prepare_type(*destination, ty, source)?;
                }
                Op::Variant(op) => {
                    let comptime_compiler::VariantOp {
                        destination,
                        declaration,
                        index,
                        ty: _,
                        fields,
                    } = &**op;
                    let ty = frame.take_type(*destination).ok_or_else(missing)?;
                    let values = fields
                        .iter()
                        .map(|field| frame.slots[*field].take().ok_or_else(missing))
                        .collect::<Result<Vec<_>, _>>()?;
                    frame.slots[*destination] =
                        Some(self.construct_variant(&ty, *declaration, *index, values, source)?);
                }

                Op::Record(op) => {
                    let comptime_compiler::RecordOp {
                        destination,
                        declaration,
                        ty: _,
                        fields,
                    } = &**op;
                    let ty = frame.take_type(*destination).ok_or_else(missing)?;
                    let values = fields
                        .iter()
                        .map(|field| frame.slots[*field].take().ok_or_else(missing))
                        .collect::<Result<Vec<_>, _>>()?;
                    frame.slots[*destination] =
                        Some(self.construct_record(&ty, *declaration, values, source)?);
                }

                Op::WriteBits(op) => {
                    let comptime_compiler::WriteBitsOp {
                        local,
                        value,
                        fields,
                        storage_type,
                        output,
                        start,
                        end,
                    } = &**op;
                    let Value::BitVec(rhs) = frame.slots[*value].take().ok_or_else(missing)? else {
                        return Err(self.failure(ErrorKind::Type, Some(source)));
                    };
                    let target = frame.slots[*local].as_mut().ok_or_else(missing)?;
                    self.write_bit_place(
                        target,
                        fields,
                        storage_type,
                        *start,
                        *end,
                        rhs,
                        output,
                        source,
                    )?;
                }
                Op::CheckBinding(local) => {
                    frame.slots[*local].as_ref().ok_or_else(missing)?;
                }
                Op::WritePlace {
                    local,
                    value,
                    fields,
                } => {
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    let target = frame.slots[*local].as_mut().ok_or_else(missing)?;
                    self.write_comptime_place(target, fields, value, source)?;
                }
                Op::Field(op) => {
                    let comptime_compiler::FieldOp {
                        destination,
                        base,
                        local,
                        nominal,
                        name,
                        index,
                        ty,
                        base_source,
                    } = &**op;
                    let temporary = if *local {
                        None
                    } else {
                        frame.slots[*base].take()
                    };
                    let record = if *local {
                        frame.slots[*base].as_ref()
                    } else {
                        temporary.as_ref()
                    }
                    .ok_or_else(missing)?;
                    let value = self.read_record_field(
                        record,
                        *nominal,
                        name.as_deref(),
                        *index,
                        ty,
                        *base_source,
                        source,
                    )?;
                    frame.slots[*destination] = Some(value);
                }

                Op::BeginCall(op) => {
                    let callee = &op.callee;
                    let dynamic_method = frame.instance_methods.remove(callee);
                    return frame.request_preparation(preparation::Operation::Call {
                        code: code.clone(),
                        instruction: frame.pc - 1,
                        dynamic_method,
                    });
                }
                Op::CheckCallArgument {
                    call,
                    parameter,
                    is_default,
                    passing,
                    argument_source,
                } => {
                    let pending = frame.current_call(*call).ok_or_else(missing)?;
                    pending.operands.begin(
                        self,
                        *parameter,
                        *is_default,
                        *passing,
                        *argument_source,
                        source,
                    )?;
                }
                Op::Reference(op) => {
                    let comptime_compiler::ReferenceOp {
                        destination,
                        base,
                        local,
                        fields,
                        rebind,
                    } = &**op;
                    let reference = if *local {
                        value_reference::ValueReference::for_slot(
                            frame.slots[*base].as_mut().ok_or_else(missing)?,
                        )
                    } else {
                        value_reference::ValueReference::root(Storage::new(
                            frame.slots[*base].take().ok_or_else(missing)?,
                        ))
                    };
                    let mut reference = self.project_value_reference(reference, fields, source)?;
                    if !rebind {
                        reference.prohibit_rebind();
                    }
                    frame.slots[*destination] = Some(Value::ComptimeReference(reference));
                }
                Op::DefaultArgument(op) => {
                    let comptime_compiler::DefaultArgumentOp {
                        call,
                        destination,
                        value,
                        imports,
                        dynamic,
                    } = &**op;
                    let pending = frame.current_call(*call).ok_or_else(missing)?;
                    let expression = self.specialized_default_code(
                        value,
                        pending.trait_defaults.as_ref(),
                        *dynamic,
                        &pending.callee,
                        source,
                    )?;
                    pending.operands.import(self, imports, value.source)?;
                    let environment = std::mem::take(&mut pending.operands.defaults);
                    frame.waiting = Some(Waiting::Default {
                        call: *call,
                        destination: *destination,
                    });
                    return Ok(Progress::Default {
                        expression,
                        environment,
                    });
                }
                Op::StoreCallArgument {
                    call,
                    parameter,
                    value,
                } => {
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    let pending = frame.current_call(*call).ok_or_else(missing)?;
                    pending.operands.supply(self, *parameter, value, source)?;
                    if matches!(operand, OperandPoll::Next) {
                        *operand = OperandPoll::Supplied(OperandSite {
                            source,
                            parameter: *parameter,
                        });
                        return Ok(Progress::Suspended);
                    }
                }
                Op::Invoke { call, destination } => {
                    let (_, pending) = frame
                        .calls
                        .pop()
                        .filter(|(id, _)| id == call)
                        .ok_or_else(missing)?;
                    let (arguments, defaults) = pending.operands.finish(self, source)?;
                    if let Some((program, parameters)) = pending.interface {
                        if !program.is_empty() {
                            let mut interface = Box::new(interface::InterfaceCall::new(
                                self,
                                *destination,
                                source,
                                program,
                                &parameters,
                                defaults,
                                pending.callee,
                                arguments,
                            )?);
                            let interface::Step::Suspend(progress) = interface.advance(self)?
                            else {
                                return Err(missing());
                            };
                            frame.interface = Some(interface);
                            frame.waiting = Some(Waiting::Interface);
                            return Ok(progress);
                        }
                    }
                    frame.waiting = Some(Waiting::Call(*destination));
                    return Ok(Progress::Call {
                        callee: pending.callee,
                        arguments,
                    });
                }
                Op::PrepareIntrinsic(op) => {
                    let comptime_compiler::PrepareIntrinsicOp {
                        tag,
                        binding,
                        inputs,
                        output,
                    } = &**op;
                    let binding = binding
                        .as_deref()
                        .filter(|binding| binding.is_comptime())
                        .ok_or_else(|| self.failure(ErrorKind::Unsupported, Some(source)))?;
                    binding
                        .validate_types(*tag, inputs.iter(), output)
                        .map_err(|_| self.failure(ErrorKind::Type, Some(source)))?;
                }
                Op::Intrinsic {
                    destination,
                    binding,
                    inputs,
                } => {
                    let binding = binding
                        .as_deref()
                        .ok_or_else(|| self.failure(ErrorKind::Unsupported, Some(source)))?;
                    let values: Vec<_> = inputs
                        .iter()
                        .map(|slot| frame.slots[*slot].take().ok_or_else(missing))
                        .collect::<Result<_, _>>()?;
                    frame.slots[*destination] =
                        Some(self.scalar_math_values(binding, &values, source)?);
                }
                Op::Constant {
                    destination,
                    constant,
                } => {
                    use comptime_compiler::constants::Kind;
                    let value = code.constants().get(constant.0).ok_or_else(missing)?;
                    let result = match &value.kind {
                        Kind::Literal(literal) => {
                            self.literal_constant(literal, &value.ty, source)?
                        }
                        Kind::Type(ty) => self.type_constant(ty, &value.ty, source)?,
                        Kind::Frozen(term) => self.frozen_constant(term, &value.ty, source)?,
                        Kind::Function(id) if self.graph.is_some() => {
                            self.iir_function_value(*id, &[], &value.ty, source)?
                        }
                        Kind::Function(id) if self.functions.runtime_identity(id).is_some() => {
                            self.function_instance_value(*id, &[], &value.ty, source)?
                        }
                        Kind::Function(id) => Value::Function(*id),
                    };
                    frame.slots[*destination] = Some(result);
                }
                Op::FunctionInstance {
                    destination,
                    instance,
                } => {
                    frame.slots[*destination] = Some(self.function_instance_value(
                        instance.declaration,
                        &instance.arguments,
                        &instance.output,
                        source,
                    )?);
                }
                Op::TraitMethod {
                    destination,
                    method,
                } => {
                    return frame.request_preparation(preparation::Operation::Method {
                        destination: *destination,
                        method: method.clone(),
                    });
                }
                Op::EnterScope => frame.scopes.push(LocalScope::default()),
                Op::LeaveScope => {
                    // Normal completion transfers the admitted target. A nonlocal
                    // jump drops it with the scopes unwound by unwind_to.
                    frame.finishing_instance = frame.leave_scope()?;
                }
                Op::Unwind { scopes, calls } => frame.unwind_to(*scopes, *calls, source)?,
                Op::BreakEnclosing(id) => return Ok(Progress::Complete(Flow::Break(*id))),
                Op::ContinueEnclosing(id) => return Ok(Progress::Complete(Flow::Continue(*id))),
                Op::PrepareScalar(scalar) => {
                    self.prepare_scalar(scalar.descriptor(), source)?;
                }
                Op::CheckScalarOperand { scalar, value } => {
                    let plan = self.prepare_scalar(scalar.descriptor(), source)?;
                    self.scalar_operand(
                        plan,
                        frame.slots[*value].as_ref().ok_or_else(missing)?,
                        source,
                    )?;
                }
                Op::Scalar {
                    destination,
                    scalar,
                    left,
                    right,
                } => {
                    let plan = self.prepare_scalar(scalar.descriptor(), source)?;
                    let a = frame.slots[*left].take().ok_or_else(missing)?;
                    let b = right
                        .map(|slot| frame.slots[slot].take().ok_or_else(missing))
                        .transpose()?;
                    frame.slots[*destination] =
                        Some(self.scalar_values(scalar.descriptor(), plan, a, b, source)?);
                }
                Op::Unit(dst) => frame.slots[*dst] = Some(Value::Unit),
                Op::Read { destination, local } => {
                    let input = frame.slots[*local].as_ref().ok_or_else(missing)?;
                    let value = self.invocation_slot_value(input, Some(source))?;
                    frame.slots[*destination] = Some(value);
                }
                Op::Store {
                    local,
                    value,
                    initialize,
                } => {
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    if *initialize {
                        if frame.slots[*local].is_none() {
                            if let Some(scope) = frame.scopes.last_mut() {
                                scope.locals.push(*local);
                            }
                        }
                        frame.slots[*local] = Some(value);
                    } else {
                        let target = frame.slots[*local].as_mut().ok_or_else(missing)?;
                        self.write_comptime_place(target, &[], value, source)?;
                    }
                }
                Op::Not {
                    destination,
                    value,
                    ty,
                } => {
                    let value = Self::concrete_value(
                        frame.slots[*value].take().ok_or_else(missing)?,
                        source,
                    )?;
                    let result = match value {
                        Value::Bool(value) => Value::Bool(!value),
                        Value::BitVec(value)
                            if **ty == Term::Primitive(Primitive::BitVec(value.width())) =>
                        {
                            Value::BitVec(self.bit_operation(source, |budget| value.not(budget))?)
                        }
                        _ => return Err(self.failure(ErrorKind::Type, Some(source))),
                    };
                    frame.slots[*destination] = Some(result);
                }
                Op::Jump(target) => frame.pc = *target,
                Op::Branch {
                    condition,
                    when,
                    target,
                } => match frame.slots[*condition].as_ref().ok_or_else(missing)? {
                    Value::Bool(value) => {
                        if value == when {
                            frame.pc = *target;
                        }
                    }
                    Value::AbstractValue { .. } => {
                        return Err(self.failure(ErrorKind::AbstractValueUnresolved, Some(source)));
                    }
                    _ => return Err(self.failure(ErrorKind::Type, Some(source))),
                },
                Op::LogicalLeft {
                    destination,
                    is_and,
                    left,
                    done_target,
                } => {
                    let value = Self::concrete_value(
                        frame.slots[*left].take().ok_or_else(missing)?,
                        source,
                    )?;
                    match value {
                        Value::Bool(flag) => {
                            if (*is_and && !flag) || (!*is_and && flag) {
                                frame.slots[*destination] = Some(Value::Bool(flag));
                                frame.pc = *done_target;
                            } else {
                                frame.slots[*left] = Some(Value::Bool(flag));
                            }
                        }
                        Value::BitVec(bits) => {
                            frame.slots[*left] = Some(Value::BitVec(bits));
                        }
                        _ => return Err(self.failure(ErrorKind::Type, Some(source))),
                    }
                }
                Op::LogicalFinish(op) => {
                    let comptime_compiler::LogicalFinishOp {
                        destination,
                        is_and,
                        left,
                        right,
                        inputs,
                        output,
                    } = &**op;
                    match frame.slots[*left].take().ok_or_else(missing)? {
                        Value::Bool(_) => {
                            let rhs = frame.slots[*right].take().ok_or_else(missing)?;
                            self.check_retained_value(
                                &rhs,
                                &Term::Primitive(Primitive::Bool),
                                Some(source),
                            )?;
                            frame.slots[*destination] = Some(rhs);
                        }
                        Value::BitVec(left_bits) => {
                            let Value::BitVec(right_bits) = Self::concrete_value(
                                frame.slots[*right].take().ok_or_else(missing)?,
                                source,
                            )?
                            else {
                                return Err(self.failure(ErrorKind::Type, Some(source)));
                            };
                            let operation = if *is_and {
                                comptime_compiler::bits::Operation::And
                            } else {
                                comptime_compiler::bits::Operation::Or
                            };
                            let result = self.bit_values(
                                operation,
                                &[inputs[0].as_ref(), inputs[1].as_ref()],
                                output,
                                &mut [Value::BitVec(left_bits), Value::BitVec(right_bits)],
                                source,
                            )?;
                            frame.slots[*destination] = Some(result);
                        }
                        _ => return Err(self.failure(ErrorKind::InvalidControlFlow, Some(source))),
                    }
                }
                Op::Finish { value, explicit } => {
                    let value = frame.slots[*value].take().ok_or_else(missing)?;
                    return Ok(Progress::Complete(if *explicit {
                        Flow::Return(value)
                    } else {
                        Flow::Value(value)
                    }));
                }
            }
        }
        Ok(Progress::Suspended)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_access_bytecode_preserves_domains_errors_and_recovery() {
        use nir::program::{ObjectEditKind as O, ObjectQueryKind as Q};
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let boolean = Term::Primitive(Primitive::Bool);
        let object_ty = Term::Primitive(Primitive::Object);
        let integer = Term::Primitive(Primitive::Integer);
        let symbol = Term::Primitive(Primitive::Symbol);
        let local = |index, ty| Expr {
            source,
            ty,
            kind: K::Local(LocalId { owner: 1, index }),
        };
        let original = Value::Object(Object::from_entries(vec![
            ObjectEntry::Property {
                key: "flag".into(),
                value: ObjectValue {
                    ty: boolean.clone(),
                    value: Value::Bool(true),
                },
            },
            ObjectEntry::Property {
                key: "flag".into(),
                value: ObjectValue {
                    ty: Term::Primitive(Primitive::Char),
                    value: Value::Char('x'),
                },
            },
        ]));
        let mut bodies = Vec::new();
        for query in [Q::Length, Q::Key, Q::EntryType, Q::Value, Q::NamedValue] {
            let mut fields = vec![local(0, object_ty.clone())];
            if query != Q::Length {
                fields.push(local(
                    1,
                    if query == Q::NamedValue {
                        symbol.clone()
                    } else {
                        integer.clone()
                    },
                ));
            }
            let ty = match query {
                Q::Length => integer.clone(),
                Q::Key => Term::Optional(Box::new(symbol.clone())),
                Q::EntryType => Term::Primitive(Primitive::Type),
                _ => Term::Optional(Box::new(boolean.clone())),
            };
            let subject = Box::new(Expr {
                source,
                ty: Term::Tuple(fields.iter().map(|v| v.ty.clone()).collect()),
                kind: K::Tuple(fields),
            });
            bodies.push(Expr {
                source,
                ty,
                kind: K::ObjectQuery { query, subject },
            });
        }
        for operation in [O::Concat, O::Append, O::Replace, O::Remove] {
            let mut fields = vec![
                local(0, object_ty.clone()),
                local(
                    1,
                    match operation {
                        O::Concat => object_ty.clone(),
                        O::Append => Term::Optional(Box::new(symbol.clone())),
                        _ => integer.clone(),
                    },
                ),
            ];
            if matches!(operation, O::Append | O::Replace) {
                fields.push(local(2, boolean.clone()));
            }
            let subject = Box::new(Expr {
                source,
                ty: Term::Tuple(fields.iter().map(|v| v.ty.clone()).collect()),
                kind: K::Tuple(fields),
            });
            bodies.push(Expr {
                source,
                ty: object_ty.clone(),
                kind: K::ObjectEdit { operation, subject },
            });
        }
        for body in bodies {
            let code = Arc::new(comptime_compiler::compile(&body, &mut 10000).unwrap());
            let instruction = if matches!(body.kind, K::ObjectQuery { .. }) {
                "(local-object-access "
            } else {
                "(object-access "
            };
            assert!(code.to_string().contains(instruction));
            let mut tree = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            // Invalid payloads, bounds, keys, and absence followed by valid inputs
            // exercise recovery with the same interpreter and compiled program.
            for selector in [
                Value::Char('!'),
                Value::Integer(comptime_runtime::Integer::from_u128(99)),
                Value::Symbol("missing".into()),
                Value::Symbol("flag".into()),
                original.clone(),
                Value::Optional {
                    ty: Term::Optional(Box::new(symbol.clone())),
                    value: None,
                },
                Value::Integer(comptime_runtime::Integer::from_u128(0)),
                Value::Integer(comptime_runtime::Integer::from_u128(1)),
            ] {
                for payload in [Value::Char('!'), Value::Bool(false)] {
                    let mut environment = Environment::new();
                    environment.insert(LocalId { owner: 1, index: 0 }, original.clone());
                    environment.insert(LocalId { owner: 1, index: 1 }, selector.clone());
                    environment.insert(LocalId { owner: 1, index: 2 }, payload);
                    let mut expected_environment = environment.clone();
                    let value = |result: Result<Flow, Error>| {
                        result.map(|flow| match flow {
                            Flow::Value(value) => value,
                            _ => panic!("unexpected flow"),
                        })
                    };
                    assert_eq!(
                        value(vm.execute_code(&code, &mut environment)),
                        value(tree.eval(&body, &mut expected_environment)),
                        "{body:?}"
                    );
                    assert_eq!(
                        environment.get(&LocalId { owner: 1, index: 0 }),
                        Some(&original)
                    );
                }
            }
            let mut invalid = body.clone();
            invalid.ty = boolean.clone();
            let code = Arc::new(comptime_compiler::compile(&invalid, &mut 10000).unwrap());
            assert_eq!(
                vm.execute_code(&code, &mut Environment::new())
                    .unwrap_err()
                    .kind,
                ErrorKind::Type
            );
            vm.comptime_only = false;
            assert_eq!(
                vm.execute_code(&code, &mut Environment::new())
                    .unwrap_err()
                    .kind,
                ErrorKind::PhaseMismatch
            );
        }
    }

    #[test]
    fn object_validation_orders_effects_and_stops_before_later_entries() {
        let package = Package::default();
        let source = SourceRange { start: 7, end: 9 };
        let trace = LocalId { owner: 1, index: 0 };
        let boolean = Term::Primitive(Primitive::Bool);
        let field = |effect, malformed| Expr {
            source,
            ty: boolean.clone(),
            kind: K::Block {
                statements: vec![Expr {
                    source,
                    ty: Term::Primitive(Primitive::Void),
                    kind: K::Assign {
                        place: nir::program::Place {
                            root: trace,
                            fields: vec![],
                        },
                        value: Box::new(Expr {
                            source,
                            ty: boolean.clone(),
                            kind: K::Literal(Literal::Bool(effect)),
                        }),
                    },
                }],
                result: Some(Box::new(Expr {
                    source,
                    ty: boolean.clone(),
                    kind: if malformed {
                        K::Unit
                    } else {
                        K::Literal(Literal::Bool(true))
                    },
                })),
            },
        };
        for compiled in [false, true] {
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            for case in 0..3 {
                let body = Expr {
                    source,
                    ty: Term::Primitive(Primitive::Object),
                    kind: K::Object {
                        names: if case == 0 {
                            vec![]
                        } else {
                            vec![None, Some("same".into())]
                        },
                        fields: vec![field(true, case == 1), field(false, false)],
                    },
                };
                let mut environment = Environment::new();
                environment.insert(trace, Value::Bool(false));
                let result = if compiled {
                    let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
                    vm.execute_code(&code, &mut environment)
                } else {
                    vm.eval(&body, &mut environment)
                };
                assert_eq!(environment.get(&trace), Some(&Value::Bool(case == 1)));
                if case < 2 {
                    assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
                } else {
                    assert!(matches!(result.unwrap(), Flow::Value(Value::Object(_))));
                }
            }
        }
    }

    #[test]
    fn failed_declarations_reject_missing_or_fallthrough_else_without_publishing() {
        use nir::program::Pattern;
        let package = Package::default();
        let source = SourceRange { start: 7, end: 9 };
        let binding = LocalId { owner: 1, index: 0 };
        let unit = Expr {
            source,
            ty: Term::Primitive(Primitive::Void),
            kind: K::Unit,
        };
        for compiled in [false, true] {
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let mut environment = Environment::new();
            for (otherwise, expected) in [
                (None, ErrorKind::NonExhaustiveMatch),
                (Some(Box::new(unit.clone())), ErrorKind::InvalidControlFlow),
            ] {
                let body = Expr {
                    source,
                    ty: unit.ty.clone(),
                    kind: K::LetPattern {
                        pattern: Pattern::Binding {
                            binding,
                            inner: Box::new(Pattern::Wild),
                        },
                        value: Box::new(unit.clone()),
                        guard: Some(Box::new(Expr {
                            source,
                            ty: Term::Primitive(Primitive::Bool),
                            kind: K::Literal(Literal::Bool(false)),
                        })),
                        otherwise,
                    },
                };
                let result = if compiled {
                    let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
                    vm.execute_code(&code, &mut environment)
                } else {
                    vm.eval(&body, &mut environment)
                };
                assert_eq!(result.unwrap_err().kind, expected);
                assert!(!environment.contains_key(&binding));
            }
        }
    }

    #[test]
    fn compiled_match_rejects_missing_arms_and_bad_guards_then_recovers() {
        use nir::program::{MatchArm, Pattern};
        let package = Package::default();
        let source = SourceRange { start: 7, end: 9 };
        let boolean = Term::Primitive(Primitive::Bool);
        let literal = Expr {
            source,
            ty: boolean.clone(),
            kind: K::Literal(Literal::Bool(true)),
        };
        let binding = LocalId { owner: 1, index: 0 };
        let mut body = Expr {
            source,
            ty: boolean.clone(),
            kind: K::Match {
                value: Box::new(literal.clone()),
                arms: vec![],
            },
        };
        for compiled in [false, true] {
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let mut environment = Environment::new();
            let run = |vm: &mut Interpreter<'_>, body: &Expr, environment: &mut Environment| {
                if compiled {
                    let code = Arc::new(comptime_compiler::compile(body, &mut 1000).unwrap());
                    vm.execute_code(&code, environment)
                } else {
                    vm.eval(body, environment)
                }
            };
            assert!(matches!(
                run(&mut vm, &body, &mut environment),
                Err(Error {
                    kind: ErrorKind::NonExhaustiveMatch,
                    ..
                })
            ));
            let K::Match { arms, .. } = &mut body.kind else {
                unreachable!()
            };
            arms.push(MatchArm {
                pattern: Pattern::Binding {
                    binding,
                    inner: Box::new(Pattern::Wild),
                },
                guard: Some(Expr {
                    source,
                    ty: boolean.clone(),
                    kind: K::Unit,
                }),
                body: Expr {
                    source,
                    ty: boolean.clone(),
                    kind: K::Local(binding),
                },
            });
            assert!(matches!(run(&mut vm, &body, &mut environment),
                Err(Error { kind: ErrorKind::Type, source: Some(at) }) if at == source));
            assert!(!environment.contains_key(&binding));
            let K::Match { arms, .. } = &mut body.kind else {
                unreachable!()
            };
            arms[0].guard = None;
            assert!(matches!(
                run(&mut vm, &body, &mut environment).unwrap(),
                Flow::Value(Value::Bool(true))
            ));
            assert!(!environment.contains_key(&binding));
            let K::Match { arms, .. } = &mut body.kind else {
                unreachable!()
            };
            arms.clear();
        }
    }

    #[test]
    fn qualified_construction_checks_plans_before_effects_and_payloads_afterward() {
        use nir::error_results::Conversion;
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let trace = LocalId { owner: 1, index: 0 };
        let boolean = Term::Primitive(Primitive::Bool);
        let optional = Term::Optional(Box::new(boolean.clone()));
        let error = Term::ErrorResult {
            errors: vec![Term::Primitive(Primitive::Char)],
            result: Box::new(boolean.clone()),
        };
        let operand = |kind| Expr {
            source,
            ty: boolean.clone(),
            kind: K::Block {
                statements: vec![Expr {
                    source,
                    ty: Term::Primitive(Primitive::Void),
                    kind: K::Assign {
                        place: nir::program::Place {
                            root: trace,
                            fields: vec![],
                        },
                        value: Box::new(Expr {
                            source,
                            ty: boolean.clone(),
                            kind: K::Literal(Literal::Bool(true)),
                        }),
                    },
                }],
                result: Some(Box::new(Expr {
                    source,
                    ty: boolean.clone(),
                    kind,
                })),
            },
        };
        let present = |ty, operand| Expr {
            source,
            ty,
            kind: K::OptionalPresent(Box::new(operand)),
        };
        let converted = |ty, conversion, operand| Expr {
            source,
            ty,
            kind: K::ErrorConvert {
                conversion,
                value: Box::new(operand),
            },
        };
        for (body, effect) in [
            (
                present(
                    Term::Optional(Box::new(Term::Primitive(Primitive::Char))),
                    operand(K::Literal(Literal::Bool(true))),
                ),
                false,
            ),
            (present(optional.clone(), operand(K::Unit)), true),
            (
                converted(
                    optional,
                    Conversion::Success,
                    operand(K::Literal(Literal::Bool(true))),
                ),
                false,
            ),
            (
                converted(
                    error.clone(),
                    Conversion::Failure,
                    operand(K::Literal(Literal::Bool(true))),
                ),
                false,
            ),
            (
                converted(error, Conversion::Success, operand(K::Unit)),
                true,
            ),
        ] {
            let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
            for compiled in [false, true] {
                let mut environment = Environment::new();
                environment.insert(trace, Value::Bool(false));
                let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
                let result = if compiled {
                    vm.execute_code(&code, &mut environment)
                } else {
                    vm.eval(&body, &mut environment)
                };
                assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
                assert_eq!(environment.get(&trace), Some(&Value::Bool(effect)));
            }
        }
    }

    #[test]
    fn error_construction_checks_inactive_comptime_domains_before_effects() {
        use nir::error_results::Conversion;
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let trace = LocalId { owner: 1, index: 0 };
        let boolean = Term::Primitive(Primitive::Bool);
        let pointer = Term::Pointer(Box::new(boolean.clone()));
        for conversion in [Conversion::Success, Conversion::Failure] {
            let ty = Term::ErrorResult {
                errors: vec![if conversion == Conversion::Success {
                    pointer.clone()
                } else {
                    boolean.clone()
                }],
                result: Box::new(if conversion == Conversion::Success {
                    boolean.clone()
                } else {
                    pointer.clone()
                }),
            };
            let body = Expr {
                source,
                ty: ty.clone(),
                kind: K::ErrorConvert {
                    conversion,
                    value: Box::new(Expr {
                        source,
                        ty: boolean.clone(),
                        kind: K::Block {
                            statements: vec![Expr {
                                source,
                                ty: Term::Primitive(Primitive::Void),
                                kind: K::Assign {
                                    place: nir::program::Place {
                                        root: trace,
                                        fields: vec![],
                                    },
                                    value: Box::new(Expr {
                                        source,
                                        ty: boolean.clone(),
                                        kind: K::Literal(Literal::Bool(true)),
                                    }),
                                },
                            }],
                            result: Some(Box::new(Expr {
                                source,
                                ty: boolean.clone(),
                                kind: K::Literal(Literal::Bool(true)),
                            })),
                        },
                    }),
                },
            };
            let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
            for compiled in [false, true] {
                let mut environment = Environment::new();
                environment.insert(trace, Value::Bool(false));
                let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
                let result = if compiled {
                    vm.execute_code(&code, &mut environment)
                } else {
                    vm.eval(&body, &mut environment)
                };
                assert_eq!(result.unwrap_err().kind, ErrorKind::PhaseMismatch);
                assert_eq!(environment.get(&trace), Some(&Value::Bool(false)));
            }
            let mut runtime = Interpreter::new(&package, Budget::default()).unwrap();
            let mut environment = Environment::new();
            environment.insert(trace, Value::Bool(false));
            assert!(runtime.eval(&body, &mut environment).is_ok());
            assert_eq!(environment.get(&trace), Some(&Value::Bool(true)));
        }
    }

    #[test]
    fn product_error_transport_preserves_labels_and_payloads_inside_records() {
        use nir::error_results::Conversion;
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let boolean = Term::Primitive(Primitive::Bool);
        let character = Term::Primitive(Primitive::Char);
        let original = Term::ErrorResult {
            errors: vec![character.clone(), boolean.clone()],
            result: Box::new(boolean.clone()),
        };
        let reordered = Term::ErrorResult {
            errors: vec![boolean, character.clone()],
            result: Box::new(Term::Primitive(Primitive::Bool)),
        };
        let input = Term::Record(vec![("entry".into(), original.clone())]);
        let output = Term::Record(vec![("entry".into(), reordered.clone())]);
        let body = Expr {
            source,
            ty: output,
            kind: K::ErrorConvert {
                conversion: Conversion::Product,
                value: Box::new(Expr {
                    source,
                    ty: input,
                    kind: K::AnonymousRecord {
                        fields: vec![Expr {
                            source,
                            ty: original,
                            kind: K::ErrorConvert {
                                conversion: Conversion::Failure,
                                value: Box::new(Expr {
                                    source,
                                    ty: character,
                                    kind: K::Literal(Literal::Char('x')),
                                }),
                            },
                        }],
                    },
                }),
            },
        };
        let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
        assert!(code.to_string().contains("(error-conversion product"));
        let expected = Value::AnonymousRecord(vec![(
            "entry".into(),
            Value::ErrorResult {
                ty: reordered,
                error: Some(1),
                value: Box::new(Value::Char('x')),
            },
        )]);
        // Product transport preserves the field types; it is not covariance.
        let mut widening = body.clone();
        if let K::ErrorConvert { value, .. } = &mut widening.kind {
            let Term::Record(fields) = &mut value.ty else {
                unreachable!()
            };
            let Term::ErrorResult { errors, .. } = &mut fields[0].1 else {
                unreachable!()
            };
            errors.pop();
            let narrowed = fields[0].1.clone();
            let K::AnonymousRecord { fields } = &mut value.kind else {
                unreachable!()
            };
            fields[0].ty = narrowed;
        }
        let widening_code = Arc::new(comptime_compiler::compile(&widening, &mut 1000).unwrap());
        for compiled in [false, true] {
            let mut environment = Environment::new();
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let K::ErrorConvert { value, .. } = &widening.kind else {
                unreachable!()
            };
            assert!(matches!(
                vm.eval(value, &mut environment).unwrap(),
                Flow::Value(_)
            ));
            let rejected = if compiled {
                vm.execute_code(&widening_code, &mut environment)
            } else {
                vm.eval(&widening, &mut environment)
            };
            assert!(matches!(
                rejected,
                Err(Error {
                    kind: ErrorKind::Type,
                    ..
                })
            ));
            let result = if compiled {
                vm.execute_code(&code, &mut environment)
            } else {
                vm.eval(&body, &mut environment)
            };
            assert!(matches!(result.unwrap(), Flow::Value(value) if value == expected));
        }
    }

    #[test]
    fn record_validation_follows_effects_but_early_exit_skips_remaining_fields() {
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let trace = LocalId { owner: 1, index: 0 };
        let boolean = Term::Primitive(Primitive::Bool);
        let literal = Expr {
            source,
            ty: boolean.clone(),
            kind: K::Literal(Literal::Bool(true)),
        };
        let field = Expr {
            source,
            ty: boolean.clone(),
            kind: K::Block {
                statements: vec![Expr {
                    source,
                    ty: Term::Primitive(Primitive::Void),
                    kind: K::Assign {
                        place: nir::program::Place {
                            root: trace,
                            fields: vec![],
                        },
                        value: Box::new(literal.clone()),
                    },
                }],
                result: Some(Box::new(literal.clone())),
            },
        };
        let invalid = Expr {
            source,
            ty: Term::Record(vec![("flag".into(), Term::Primitive(Primitive::Str))]),
            kind: K::AnonymousRecord {
                fields: vec![field.clone()],
            },
        };
        let early = Expr {
            source,
            ty: Term::Record(vec![
                ("first".into(), boolean.clone()),
                ("second".into(), boolean),
            ]),
            kind: K::AnonymousRecord {
                fields: vec![
                    Expr {
                        source,
                        ty: Term::Primitive(Primitive::Never),
                        kind: K::Return(Some(Box::new(literal))),
                    },
                    field,
                ],
            },
        };
        for (body, exits) in [(invalid, false), (early, true)] {
            let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
            assert!(code.to_string().contains("(record "));
            for compiled in [false, true] {
                let mut environment = Environment::new();
                environment.insert(trace, Value::Bool(false));
                let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
                let result = if compiled {
                    vm.execute_code(&code, &mut environment)
                } else {
                    vm.eval(&body, &mut environment)
                };
                if exits {
                    assert!(matches!(result.unwrap(), Flow::Return(Value::Bool(true))));
                    assert_eq!(environment.get(&trace), Some(&Value::Bool(false)));
                } else {
                    assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
                    assert_eq!(environment.get(&trace), Some(&Value::Bool(true)));
                }
            }
        }
    }

    #[test]
    fn anonymous_field_reads_validate_name_index_and_result_type() {
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let root = LocalId { owner: 1, index: 0 };
        let boolean = Term::Primitive(Primitive::Bool);
        for (name, index, ty, valid) in [
            ("flag", 0, boolean.clone(), true),
            ("other", 0, boolean.clone(), false),
            ("flag", 1, boolean.clone(), false),
            ("flag", 0, Term::Primitive(Primitive::U8), false),
        ] {
            let body = Expr {
                source,
                ty,
                kind: K::AnonymousField {
                    value: Box::new(Expr {
                        source,
                        ty: Term::Record(vec![("flag".into(), boolean.clone())]),
                        kind: K::Local(root),
                    }),
                    name: name.into(),
                    index,
                },
            };
            let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
            assert!(code.to_string().contains("(field "));
            let stored = Value::AnonymousRecord(vec![("flag".into(), Value::Bool(true))]);
            let mut environment = Environment::new();
            environment.insert(root, stored.clone());
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let result = vm.execute_code(&code, &mut environment);
            if valid {
                assert!(matches!(result.unwrap(), Flow::Value(Value::Bool(true))));
            } else {
                assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
            }
            assert_eq!(environment.get(&root), Some(&stored));
        }
    }

    #[test]
    fn missing_assignment_root_prevents_rhs_effects() {
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let trace = LocalId { owner: 1, index: 0 };
        let missing = LocalId { owner: 1, index: 1 };
        let boolean = Term::Primitive(Primitive::Bool);
        let void = Term::Primitive(Primitive::Void);
        let literal = Expr {
            source,
            ty: boolean.clone(),
            kind: K::Literal(Literal::Bool(true)),
        };
        let write = |root, value| Expr {
            source,
            ty: void.clone(),
            kind: K::Assign {
                place: nir::program::Place {
                    root,
                    fields: vec![],
                },
                value: Box::new(value),
            },
        };
        let body = write(
            missing,
            Expr {
                source,
                ty: boolean,
                kind: K::Block {
                    statements: vec![write(trace, literal.clone())],
                    result: Some(Box::new(literal)),
                },
            },
        );
        let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
        let mut environment = Environment::new();
        environment.insert(trace, Value::Bool(false));
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        assert_eq!(
            vm.execute_code(&code, &mut environment).unwrap_err().kind,
            ErrorKind::MissingBinding
        );
        assert_eq!(environment.get(&trace), Some(&Value::Bool(false)));
        assert_eq!(
            vm.eval(&body, &mut environment).unwrap_err().kind,
            ErrorKind::MissingBinding
        );
        assert_eq!(environment.get(&trace), Some(&Value::Bool(false)));
    }

    #[test]
    fn receiver_path_is_revalidated_after_later_arguments_change_storage() {
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let boolean = Term::Primitive(Primitive::Bool);
        let root = LocalId { owner: 1, index: 0 };
        let function = LocalId { owner: 1, index: 1 };
        let parameters = vec![
            LocalId { owner: 2, index: 0 },
            LocalId { owner: 2, index: 1 },
        ];
        let signature = Term::ComptimeFunction(Box::new(Term::Function {
            parameters: parameters
                .iter()
                .map(|_| nir::Parameter {
                    sort: nir::Sort::Runtime,
                    ty: boolean.clone(),
                })
                .collect(),
            result: Box::new(boolean.clone()),
        }));
        let literal = Expr {
            source,
            ty: boolean.clone(),
            kind: K::Literal(Literal::Bool(true)),
        };
        let closure = Value::Closure(Arc::new(Closure {
            definition_source: None,
            parameters,
            environment: Environment::new(),
            capture_order: vec![],
            body: Arc::new(literal.clone()),
            ty: signature.clone(),
        }));
        let receiver = Expr {
            source,
            ty: boolean.clone(),
            kind: K::AnonymousField {
                value: Box::new(Expr {
                    source,
                    ty: Term::Record(vec![("flag".into(), boolean.clone())]),
                    kind: K::Local(root),
                }),
                name: "flag".into(),
                index: 0,
            },
        };
        // Deliberately malformed typed IR invalidates the acquired path after
        // selection. Storage updates must survive failure, but entry must fail.
        let later = Expr {
            source,
            ty: boolean.clone(),
            kind: K::Block {
                statements: vec![Expr {
                    source,
                    ty: Term::Primitive(Primitive::Void),
                    kind: K::Assign {
                        place: nir::program::Place {
                            root,
                            fields: vec![],
                        },
                        value: Box::new(Expr {
                            source,
                            ty: Term::Primitive(Primitive::Void),
                            kind: K::Unit,
                        }),
                    },
                }],
                result: Some(Box::new(literal)),
            },
        };
        let body = Expr {
            source,
            ty: boolean,
            kind: K::Call {
                callee: Box::new(Expr {
                    source,
                    ty: signature,
                    kind: K::Local(function),
                }),
                arguments: vec![
                    nir::program::CallArgument {
                        passing: nir::program::ArgumentPassing::ComptimeReference,
                        parameter: 0,
                        value: receiver,
                        is_default: false,
                    },
                    nir::program::CallArgument {
                        passing: nir::program::ArgumentPassing::Value,
                        parameter: 1,
                        value: later,
                        is_default: false,
                    },
                ],
                env_arguments: vec![],
                parameter_bindings: vec![],
            },
        };
        let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
        let mut environment = Environment::new();
        environment.insert(function, closure);
        environment.insert(
            root,
            Value::AnonymousRecord(vec![("flag".into(), Value::Bool(false))]),
        );
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        assert_eq!(
            vm.execute_code(&code, &mut environment).unwrap_err().kind,
            ErrorKind::InvalidValueReference
        );
        assert_eq!(
            vm.local_value(&environment, root, Some(source)).unwrap(),
            Value::Unit
        );
        assert_eq!(vm.depth, 0);
    }

    #[test]
    fn invalid_call_preparation_is_checked_before_evaluating_the_next_expression() {
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let boolean = Term::Primitive(Primitive::Bool);
        let binding = LocalId { owner: 1, index: 0 };
        let parameters = vec![
            LocalId { owner: 2, index: 0 },
            LocalId { owner: 2, index: 1 },
        ];
        let signature = Term::ComptimeFunction(Box::new(Term::Function {
            parameters: parameters
                .iter()
                .map(|_| nir::Parameter {
                    sort: nir::Sort::Runtime,
                    ty: boolean.clone(),
                })
                .collect(),
            result: Box::new(boolean.clone()),
        }));
        let literal = Expr {
            source,
            ty: boolean.clone(),
            kind: K::Literal(Literal::Bool(true)),
        };
        let closure = Value::Closure(Arc::new(Closure {
            definition_source: None,
            parameters: parameters.clone(),
            environment: Environment::new(),
            capture_order: vec![],
            body: Arc::new(literal.clone()),
            ty: signature.clone(),
        }));
        for fault in 0..5 {
            let mut arguments: Vec<_> = (0..2)
                .map(|parameter| nir::program::CallArgument {
                    passing: nir::program::ArgumentPassing::Value,
                    parameter,
                    is_default: true,
                    value: literal.clone(),
                })
                .collect();
            let mut parameter_bindings = parameters.clone();
            match fault {
                0 => arguments.reverse(),
                1 => arguments[1].is_default = false,
                2 => parameter_bindings.clear(),
                3 => {
                    arguments[0].is_default = false;
                    arguments[1].is_default = false;
                    arguments[1].passing = nir::program::ArgumentPassing::ComptimeReference;
                }
                4 => arguments[0].passing = nir::program::ArgumentPassing::ComptimeReference,
                _ => unreachable!(),
            }
            // This expression would fail with MissingBinding if evaluated.
            arguments[1].value.kind = K::Local(LocalId {
                owner: 99,
                index: 0,
            });
            let body = Expr {
                source,
                ty: boolean.clone(),
                kind: K::Call {
                    callee: Box::new(Expr {
                        source,
                        ty: signature.clone(),
                        kind: K::Local(binding),
                    }),
                    arguments,
                    env_arguments: vec![],
                    parameter_bindings,
                },
            };
            let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
            let mut environment = Environment::new();
            environment.insert(binding, closure.clone());
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            assert_eq!(
                vm.execute_code(&code, &mut environment).unwrap_err().kind,
                ErrorKind::InvalidCallPlan
            );
        }
    }

    #[test]
    fn pending_call_requires_delivery_and_rejects_bad_slots_before_effects() {
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let function = LocalId { owner: 1, index: 0 };
        let trace = LocalId { owner: 1, index: 1 };
        let boolean = Term::Primitive(Primitive::Bool);
        let signature = Term::ComptimeFunction(Box::new(Term::Function {
            parameters: vec![],
            result: Box::new(boolean.clone()),
        }));
        let closure = Value::Closure(Arc::new(Closure {
            definition_source: None,
            parameters: vec![],
            environment: Environment::new(),
            capture_order: vec![],
            body: Arc::new(Expr {
                source,
                ty: boolean.clone(),
                kind: K::Literal(Literal::Bool(true)),
            }),
            ty: signature.clone(),
        }));
        let body = Expr {
            source,
            ty: boolean.clone(),
            kind: K::Call {
                callee: Box::new(Expr {
                    source,
                    ty: signature,
                    kind: K::Local(function),
                }),
                arguments: vec![],
                env_arguments: vec![],
                parameter_bindings: vec![],
            },
        };
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let mut environment = Environment::new();
        environment.insert(function, closure);
        environment.insert(trace, Value::Bool(true));
        let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
        let mut frame = vm.start_frame(&code, &mut environment).unwrap();
        let Progress::Prepare(preparation) = vm.resume_frame(&mut frame, 100).unwrap() else {
            panic!("expected suspended preparation");
        };
        let stopped = frame.to_string();
        assert_eq!(
            vm.resume_frame(&mut frame, 100).unwrap_err().kind,
            ErrorKind::InvalidControlFlow
        );
        assert_eq!(frame.to_string(), stopped);
        vm.prepare_bytecode_request(&mut frame, preparation)
            .unwrap();
        let Progress::Call { callee, arguments } = vm.resume_frame(&mut frame, 100).unwrap() else {
            panic!("expected suspended call");
        };
        let stopped = frame.to_string();
        assert_eq!(
            vm.resume_frame(&mut frame, 100).unwrap_err().kind,
            ErrorKind::InvalidControlFlow
        );
        assert_eq!(frame.to_string(), stopped);
        let result = vm.invoke_value_scoped(callee, arguments, None).unwrap();
        frame.deliver(result).unwrap();
        assert_eq!(
            frame.deliver(Value::Bool(false)).unwrap_err().kind,
            ErrorKind::InvalidControlFlow
        );
        assert!(matches!(
            vm.resume_frame(&mut frame, 100).unwrap(),
            Progress::Complete(Flow::Value(Value::Bool(true)))
        ));
        environment = frame.restore_environment();

        let mut invalid = body;
        let K::Call { arguments, .. } = &mut invalid.kind else {
            unreachable!()
        };
        arguments.push(nir::program::CallArgument {
            passing: nir::program::ArgumentPassing::Value,
            parameter: 0,
            is_default: false,
            value: Expr {
                source,
                ty: Term::Primitive(Primitive::Void),
                kind: K::Assign {
                    place: nir::program::Place {
                        root: trace,
                        fields: vec![],
                    },
                    value: Box::new(Expr {
                        source,
                        ty: boolean,
                        kind: K::Literal(Literal::Bool(false)),
                    }),
                },
            },
        });
        let code = Arc::new(comptime_compiler::compile(&invalid, &mut 1000).unwrap());
        assert_eq!(
            vm.execute_code(&code, &mut environment).unwrap_err().kind,
            ErrorKind::InvalidCallPlan
        );
        assert_eq!(environment.get(&trace), Some(&Value::Bool(true)));
    }

    #[test]
    fn suspended_frame_owns_code_after_source_and_cache_are_released() {
        let package = Package::default();
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let mut environment = Environment::new();
        let mut frame = {
            let body = Expr {
                source: SourceRange { start: 1, end: 2 },
                ty: Term::Primitive(Primitive::Bool),
                kind: K::Not(Box::new(Expr {
                    source: SourceRange { start: 1, end: 2 },
                    ty: Term::Primitive(Primitive::Bool),
                    kind: K::Literal(Literal::Bool(false)),
                })),
            };
            let code = Arc::new(comptime_compiler::compile(&body, &mut 100).unwrap());
            vm.bytecode_cache.insert(
                CodeOrigin::Declaration(DeclarationId {
                    package: 1,
                    local: 0,
                }),
                code.clone(),
            );
            let mut frame = vm.start_frame(&code, &mut environment).unwrap();
            assert!(matches!(
                vm.resume_frame(&mut frame, 1).unwrap(),
                Progress::Suspended
            ));
            frame
        };
        vm.bytecode_cache = CodeCache::default();
        assert!(matches!(
            vm.resume_frame(&mut frame, 100).unwrap(),
            Progress::Complete(Flow::Value(Value::Bool(true)))
        ));
        assert!(frame.restore_environment().is_empty());
    }

    #[test]
    fn execution_slices_preserve_values_scopes_and_work_charges() {
        let package = Package::default();
        let input = LocalId { owner: 1, index: 0 };
        let temporary = LocalId { owner: 1, index: 1 };
        let unrelated = LocalId { owner: 2, index: 0 };
        let expr = |primitive, kind| Expr {
            source: SourceRange { start: 1, end: 2 },
            ty: Term::Primitive(primitive),
            kind,
        };
        let mut statements = vec![expr(
            Primitive::Void,
            K::Let {
                binding: temporary,
                value: Box::new(expr(Primitive::Void, K::Unit)),
            },
        )];
        for _ in 0..3 {
            statements.push(expr(
                Primitive::Void,
                K::Assign {
                    place: nir::program::Place {
                        root: input,
                        fields: vec![],
                    },
                    value: Box::new(expr(
                        Primitive::Bool,
                        K::Not(Box::new(expr(Primitive::Bool, K::Local(input)))),
                    )),
                },
            ));
        }
        let body = expr(
            Primitive::Bool,
            K::Block {
                statements,
                result: Some(Box::new(expr(Primitive::Bool, K::Local(input)))),
            },
        );
        let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
        let mut remaining = None;
        for quantum in [1, 2, 7, 1024] {
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let mut environment = Environment::new();
            environment.insert(input, Value::Bool(true));
            environment.insert(unrelated, Value::Bool(true));
            let mut frame = vm.start_frame(&code, &mut environment).unwrap();
            assert!(environment.is_empty());
            let initial = frame.to_string();
            let before = vm.budget.steps;
            assert!(matches!(
                vm.resume_frame(&mut frame, 0).unwrap(),
                Progress::Suspended
            ));
            assert_eq!(frame.to_string(), initial);
            assert_eq!(vm.budget.steps, before);
            loop {
                match vm.resume_frame(&mut frame, quantum).unwrap() {
                    Progress::Suspended => assert!(!frame.terminal),
                    Progress::Complete(Flow::Value(Value::Bool(false))) => break,
                    progress => panic!("unexpected progress: {progress:?}"),
                }
            }
            assert!(frame.scopes.is_empty());
            assert!(frame.to_string().contains("(terminal true)"));
            let before = vm.budget.steps;
            assert_eq!(
                vm.resume_frame(&mut frame, quantum).unwrap_err().kind,
                ErrorKind::InvalidControlFlow
            );
            assert_eq!(vm.budget.steps, before);
            environment = frame.restore_environment();
            assert_eq!(environment.get(&input), Some(&Value::Bool(false)));
            assert_eq!(environment.get(&unrelated), Some(&Value::Bool(true)));
            assert!(!environment.contains_key(&temporary));
            if let Some(remaining) = remaining {
                assert_eq!(vm.budget.steps, remaining);
            }
            remaining = Some(vm.budget.steps);
        }
    }

    #[test]
    fn unbound_intrinsic_rejects_before_operand_effects() {
        let package = Package::default();
        let trace = LocalId { owner: 1, index: 0 };
        let source = SourceRange { start: 1, end: 2 };
        let body = Expr {
            source,
            ty: Term::Primitive(Primitive::Void),
            kind: K::Intrinsic {
                tag: nir::intrinsics::Tag {
                    family: DeclarationId {
                        package: 1,
                        local: 0,
                    },
                    variant: 0,
                },
                binding: None,
                inputs: vec![Expr {
                    source,
                    ty: Term::Primitive(Primitive::Void),
                    kind: K::Assign {
                        place: nir::program::Place {
                            root: trace,
                            fields: vec![],
                        },
                        value: Box::new(Expr {
                            source,
                            ty: Term::Primitive(Primitive::Bool),
                            kind: K::Literal(Literal::Bool(true)),
                        }),
                    },
                }],
            },
        };
        let code = Arc::new(comptime_compiler::compile(&body, &mut 100).unwrap());
        let dump = code.to_string();
        assert!(dump.contains("(prepare-intrinsic (intrinsic-tag"));
        assert!(dump.contains("(inputs (primitive void)) (output (primitive void))"));
        for compiled in [false, true] {
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let mut environment = Environment::new();
            environment.insert(trace, Value::Bool(false));
            let result = if compiled {
                vm.execute_code(&code, &mut environment)
            } else {
                vm.eval(&body, &mut environment)
            };
            assert_eq!(result.unwrap_err().kind, ErrorKind::Unsupported);
            assert_eq!(environment.get(&trace), Some(&Value::Bool(false)));
        }
    }

    fn cached_unit() -> (Arc<Expr>, Arc<Program>) {
        let body = Arc::new(Expr {
            source: SourceRange { start: 1, end: 2 },
            ty: Term::Primitive(Primitive::Void),
            kind: K::Unit,
        });
        let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
        (body, code)
    }

    #[test]
    fn executable_code_cache_is_bounded_and_eviction_allows_reinsertion() {
        let mut cache = CodeCache::default();
        let (_, code) = cached_unit();
        let weight = CodeCache::program_weight(&code);
        let capacity = 100_000 / weight;
        for local in 0..=capacity as u32 {
            cache.insert(
                CodeOrigin::Declaration(DeclarationId { package: 1, local }),
                code.clone(),
            );
        }
        assert_eq!(cache.entries.len(), capacity);
        assert_eq!(cache.weight, capacity * weight);
        let first = CodeOrigin::Declaration(DeclarationId {
            package: 1,
            local: 0,
        });
        assert!(!cache.entries.contains_key(&first));
        cache.insert(first, code);
        assert!(cache.entries.contains_key(&first));
        assert_eq!(cache.weight, capacity * weight);
    }

    #[test]
    fn cache_recency_survives_hits_replacement_and_clock_exhaustion() {
        let mut cache = CodeCache::default();
        let (body, code) = cached_unit();
        let weight = CodeCache::program_weight(&code);
        let capacity = 100_000 / weight;
        let id = |local| CodeOrigin::Declaration(DeclarationId { package: 1, local });
        cache.insert(id(0), code.clone());
        cache.insert_owned(&body, code.clone());
        // Replacement must remove both old weight and its recency node.
        cache.insert(id(0), code.clone());
        for local in 1..capacity as u32 - 1 {
            cache.insert(id(local), code.clone());
        }
        assert_eq!(cache.weight, capacity * weight);
        cache.clock = u64::MAX;
        assert!(matches!(cache.named(id(0)), Some(retained) if Arc::ptr_eq(&retained, &code)));
        cache.insert(id(capacity as u32 - 1), code.clone());
        // The live owned body is older than the refreshed declaration.
        assert!(cache.owned(&body).is_none());
        assert!(cache.entries.contains_key(&id(0)));
        cache.insert_owned(&body, code.clone());
        assert!(!cache.entries.contains_key(&id(1)));
        assert!(cache.entries.contains_key(&id(2)));
        assert_eq!(cache.weight, capacity * weight);
        for _ in 0..1000 {
            assert!(cache.named(id(0)).is_some());
        }
        assert_eq!(cache.recency.len(), cache.entries.len() + cache.owned.len());
        assert_eq!(cache.order.len(), cache.recency.len());
        assert_eq!(
            cache.weight,
            cache
                .entries
                .values()
                .map(|code| CodeCache::program_weight(code))
                .sum::<usize>()
                + cache
                    .owned
                    .values()
                    .map(|entry| CodeCache::program_weight(&entry.program))
                    .sum::<usize>()
        );
    }

    #[test]
    fn cache_pressure_reclaims_expired_bodies_before_live_code() {
        let mut cache = CodeCache::default();
        let (live, code) = cached_unit();
        let weight = CodeCache::program_weight(&code);
        let capacity = 100_000 / weight;
        cache.insert_owned(&live, code.clone());
        let expired = Arc::new(live.as_ref().clone());
        let expired_key = Arc::as_ptr(&expired) as usize;
        cache.insert_owned(&expired, code.clone());
        drop(expired);
        let named_count = capacity as u32 - 2;
        for local in 0..named_count {
            cache.insert(
                CodeOrigin::Declaration(DeclarationId { package: 1, local }),
                code.clone(),
            );
        }
        assert_eq!(cache.weight, capacity * weight);
        let first = CodeOrigin::Declaration(DeclarationId {
            package: 1,
            local: 0,
        });
        let added = CodeOrigin::Declaration(DeclarationId {
            package: 1,
            local: named_count,
        });
        cache.insert(added, code.clone());
        assert!(cache.entries.contains_key(&first));
        assert!(cache.entries.contains_key(&added));
        assert!(matches!(cache.owned(&live), Some(retained) if Arc::ptr_eq(&retained, &code)));
        assert!(!cache.owned.contains_key(&expired_key));
        assert_eq!(cache.weight, capacity * weight);
        // With no dead entries left, the established bounded eviction policy applies.
        cache.insert(
            CodeOrigin::Declaration(DeclarationId {
                package: 1,
                local: named_count + 1,
            }),
            code.clone(),
        );
        assert_eq!(cache.weight, capacity * weight);
        assert!(!cache.entries.contains_key(&first));
        assert!(matches!(cache.owned(&live), Some(retained) if Arc::ptr_eq(&retained, &code)));
    }

    #[test]
    fn scalar_failures_preserve_signature_and_operand_check_order() {
        let package = Package::default();
        let trace = LocalId { owner: 1, index: 0 };
        let expr = |primitive, kind| Expr {
            ty: Term::Primitive(primitive),
            kind,
            source: SourceRange { start: 1, end: 2 },
        };
        // Malformed typed values exercise the execution boundary independently
        // of frontend admission. Integer operands must fail before right-side
        // effects, while scalar comparisons evaluate both sides before checking.
        for (comparison, invalid_signature, changed) in [
            (false, false, false),
            (true, false, true),
            (true, true, false),
        ] {
            let domain = if comparison {
                Primitive::Bool
            } else {
                Primitive::Integer
            };
            let left = Box::new(expr(domain, K::Unit));
            let right = Box::new(expr(
                domain,
                K::Block {
                    statements: vec![expr(
                        Primitive::Void,
                        K::Assign {
                            place: nir::program::Place {
                                root: trace,
                                fields: vec![],
                            },
                            value: Box::new(expr(Primitive::Bool, K::Literal(Literal::Bool(true)))),
                        },
                    )],
                    result: Some(Box::new(expr(domain, K::Unit))),
                },
            ));
            let body = expr(
                if invalid_signature {
                    Primitive::Void
                } else {
                    domain
                },
                if comparison {
                    K::ScalarEqual(left, right)
                } else {
                    K::IntegerBinary {
                        op: nir::program::IntegerOp::Add,
                        left,
                        right,
                    }
                },
            );
            let code = Arc::new(comptime_compiler::compile(&body, &mut 1000).unwrap());
            for compiled in [false, true] {
                let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
                let mut environment = Environment::new();
                environment.insert(trace, Value::Bool(false));
                let result = if compiled {
                    vm.execute_code(&code, &mut environment)
                } else {
                    vm.eval(&body, &mut environment)
                };
                assert_eq!(result.unwrap_err().kind, ErrorKind::Type);
                assert_eq!(environment.get(&trace), Some(&Value::Bool(changed)));
            }
        }
    }

    #[test]
    fn failed_frame_preserves_prior_writes_and_does_not_leak_locals() {
        let package = Package::default();
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let input = LocalId {
            owner: 1,
            index: 1000,
        };
        let temporary = LocalId {
            owner: 2,
            index: u32::MAX,
        };
        let expr = |ty, kind| Expr {
            ty,
            kind,
            source: SourceRange { start: 1, end: 2 },
        };
        let boolean = Term::Primitive(Primitive::Bool);
        let void = Term::Primitive(Primitive::Void);
        let body = expr(
            boolean.clone(),
            K::Block {
                statements: vec![
                    expr(
                        void.clone(),
                        K::Assign {
                            place: nir::program::Place {
                                root: input,
                                fields: vec![],
                            },
                            value: Box::new(expr(
                                boolean.clone(),
                                K::Literal(Literal::Bool(false)),
                            )),
                        },
                    ),
                    expr(
                        void.clone(),
                        K::Let {
                            binding: temporary,
                            value: Box::new(expr(void.clone(), K::Unit)),
                        },
                    ),
                ],
                // Deliberately malformed typed input probes the engine's error
                // boundary; source elaboration rejects this operation earlier.
                result: Some(Box::new(expr(
                    boolean.clone(),
                    K::Not(Box::new(expr(void, K::Unit))),
                ))),
            },
        );
        let code = Arc::new(comptime_compiler::compile(&body, &mut 100).unwrap());
        assert!(
            code.registers() < 16,
            "sparse identities must not size the frame"
        );
        let mut environment = Environment::new();
        environment.insert(input, Value::Bool(true));
        let mut frame = vm.start_frame(&code, &mut environment).unwrap();
        let failure = loop {
            match vm.resume_frame(&mut frame, 1) {
                Ok(Progress::Suspended) => continue,
                Ok(
                    Progress::Complete(_)
                    | Progress::Call { .. }
                    | Progress::Default { .. }
                    | Progress::TypeInputPlan { .. }
                    | Progress::Contract { .. }
                    | Progress::Associated { .. }
                    | Progress::Prepare(_),
                ) => {
                    panic!("malformed operation completed")
                }
                Err(error) => break error,
            }
        };
        assert_eq!(failure.kind, ErrorKind::Type);
        let stopped = frame.to_string();
        assert_eq!(
            vm.resume_frame(&mut frame, 1).unwrap_err().kind,
            ErrorKind::InvalidControlFlow
        );
        assert_eq!(frame.to_string(), stopped);
        environment = frame.restore_environment();
        assert_eq!(environment.get(&input), Some(&Value::Bool(false)));
        assert!(!environment.contains_key(&temporary));
        let recovered = expr(boolean, K::Local(input));
        let code = Arc::new(comptime_compiler::compile(&recovered, &mut 100).unwrap());
        assert!(matches!(
            vm.execute_code(&code, &mut environment).unwrap(),
            Flow::Value(Value::Bool(false))
        ));
    }

    #[test]
    fn check_bool_rejects_forged_rhs_and_allows_associated_lhs_short_circuit() {
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let flag = LocalId { owner: 1, index: 0 };
        let assoc_ty = Term::AssociatedType {
            origin: Box::new(nir::AssociatedTypeOrigin {
                interface: DeclarationId {
                    package: 1,
                    local: 1,
                },
                member: DeclarationId {
                    package: 1,
                    local: 2,
                },
            }),
            arguments: vec![],
            subject: Box::new(Term::Primitive(Primitive::Bool)),
        };
        let bool_ty = Term::Primitive(Primitive::Bool);
        let bad_rhs = Expr {
            source,
            ty: bool_ty.clone(),
            kind: K::ComptimeValue(Term::Unit),
        };
        for is_or in [false, true] {
            let lhs = Expr {
                source,
                ty: assoc_ty.clone(),
                kind: K::Local(flag),
            };
            let body = Expr {
                source,
                ty: bool_ty.clone(),
                kind: if is_or {
                    K::Or(Box::new(lhs), Box::new(bad_rhs.clone()))
                } else {
                    K::And(Box::new(lhs), Box::new(bad_rhs.clone()))
                },
            };
            let code = Arc::new(comptime_compiler::compile(&body, &mut 10_000).unwrap());
            assert!(code.to_string().contains("(check-bool"));
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let mut short_env = Environment::from([(flag, Value::Bool(is_or))]);
            assert!(matches!(
                vm.execute_code(&code, &mut short_env).unwrap(),
                Flow::Value(Value::Bool(v)) if v == is_or
            ));
            let mut bad_env = Environment::from([(flag, Value::Bool(!is_or))]);
            assert_eq!(
                vm.execute_code(&code, &mut bad_env).unwrap_err().kind,
                ErrorKind::Type
            );
        }
    }

    #[test]
    fn staged_input_supports_nonzero_initial_depth_and_enforces_limit() {
        let package = Package::default();
        let source = SourceRange { start: 1, end: 2 };
        let input = nir::program::NormalFormArgument::Value(Expr {
            source,
            ty: Term::Primitive(Primitive::Bool),
            kind: K::Literal(Literal::Bool(true)),
        });
        let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
        let mut env = Environment::new();
        let before = vm.bytecode_staged_inputs();
        let std::ops::ControlFlow::Continue(staged) =
            vm.stage_normal_argument(&input, &mut env, 1).unwrap()
        else {
            panic!("expected staged result");
        };
        assert_eq!(vm.bytecode_staged_inputs(), before + 1);
        assert!(matches!(
            staged,
            super::normal_inputs::StagedNormalInput::Value(Value::Bool(true))
        ));

        let mut at_boundary = Environment::new();
        assert!(matches!(
            vm.stage_normal_argument(&input, &mut at_boundary, 127)
                .unwrap(),
            std::ops::ControlFlow::Continue(super::normal_inputs::StagedNormalInput::Value(
                Value::Bool(true)
            ))
        ));
        assert_eq!(vm.depth, 0);

        let mut overflow = Environment::new();
        let Err(err) = vm.stage_normal_argument(&input, &mut overflow, 128) else {
            panic!("expected depth error");
        };
        assert_eq!(err.kind, ErrorKind::DepthExhausted);
        assert_eq!(vm.depth, 0);
    }

    #[test]
    fn template_equal_executes_in_bytecode_and_matches_tree() {
        let source = SourceRange { start: 3, end: 9 };
        let fn_a = DeclarationId {
            package: 1,
            local: 1,
        };
        let fn_b = DeclarationId {
            package: 1,
            local: 2,
        };
        let type_param = DeclarationId {
            package: 9,
            local: 10,
        };
        let fn_ty = Term::Function {
            parameters: vec![nir::Parameter {
                sort: nir::Sort::Type,
                ty: Term::Primitive(Primitive::Type),
            }],
            result: Box::new(Term::Primitive(Primitive::Bool)),
        };
        let args = vec![Term::Primitive(Primitive::Bool)];
        let mut graph = iir::Package::default();
        let mut nir_source = nir::program::Package::default();
        for declaration in [fn_a, fn_b] {
            nir_source
                .runtime_function_identities
                .push(nir::program::RuntimeFunctionIdentity {
                    source,
                    requirements: vec![],
                    capabilities: vec![],
                    declaration,
                    type_parameters: vec![type_param],
                    signature: fn_ty.clone(),
                });
            graph.templates.push(
                iir::template_storage::TemplateStorage::from_package(
                    fn_ty.clone(),
                    vec![iir::InstanceKey {
                        declaration,
                        arguments: args.clone().into(),
                    }],
                    &nir_source,
                    &mut 100_000,
                )
                .unwrap(),
            );
        }
        let instance_a = Expr {
            source,
            ty: fn_ty.clone(),
            kind: K::FunctionInstance {
                declaration: fn_a,
                arguments: args.clone(),
            },
        };
        let instance_b = Expr {
            source,
            ty: fn_ty,
            kind: K::FunctionInstance {
                declaration: fn_b,
                arguments: args,
            },
        };
        for (rhs, expected) in [(&instance_a, true), (&instance_b, false)] {
            let expr = Expr {
                source,
                ty: Term::Primitive(Primitive::Bool),
                kind: K::TemplateEqual(Box::new(instance_a.clone()), Box::new(rhs.clone())),
            };
            let code = Arc::new(comptime_compiler::compile(&expr, &mut 10_000).unwrap());
            assert!(code.to_string().contains("(template-equal "));
            let mut vm = Interpreter::from_iir(&graph, Budget::default()).unwrap();
            let Flow::Value(compiled_value) =
                vm.execute_code(&code, &mut Environment::new()).unwrap()
            else {
                panic!("expected value");
            };
            let Flow::Value(tree_value) = vm.eval(&expr, &mut Environment::new()).unwrap() else {
                panic!("expected value");
            };
            assert_eq!(compiled_value, Value::Bool(expected));
            assert_eq!(tree_value, Value::Bool(expected));
        }
    }

    #[test]
    fn logical_left_executes_symbolic_bool_bitvec_type_error_and_deep_chain_linearly() {
        let source = SourceRange { start: 1, end: 20 };
        let sym_ty = Term::Rigid {
            declaration: DeclarationId {
                package: 1,
                local: 1,
            },
            sort: nir::Sort::Type,
        };
        let assoc_ty = Term::AssociatedType {
            origin: Box::new(nir::AssociatedTypeOrigin {
                interface: DeclarationId {
                    package: 1,
                    local: 2,
                },
                member: DeclarationId {
                    package: 1,
                    local: 3,
                },
            }),
            subject: Box::new(Term::Primitive(Primitive::Bool)),
            arguments: vec![],
        };
        let slot_a = LocalId { owner: 1, index: 0 };
        let slot_b = LocalId { owner: 1, index: 1 };
        let flag = LocalId { owner: 1, index: 2 };

        let local_sym = |id: LocalId, ty: &Term| Expr {
            source,
            ty: ty.clone(),
            kind: K::Local(id),
        };
        let assign_flag_then = |value_expr: Expr, ty: &Term| Expr {
            source,
            ty: ty.clone(),
            kind: K::Block {
                statements: vec![Expr {
                    source,
                    ty: Term::Primitive(Primitive::Void),
                    kind: K::Assign {
                        place: nir::program::Place {
                            root: flag,
                            fields: vec![],
                        },
                        value: Box::new(Expr {
                            source,
                            ty: Term::Primitive(Primitive::Bool),
                            kind: K::Literal(Literal::Bool(true)),
                        }),
                    },
                }],
                result: Some(Box::new(value_expr)),
            },
        };

        let package = Package::default();
        let run_both = |expr: &Expr, env: &Environment| {
            let code = Arc::new(comptime_compiler::compile(expr, &mut 50_000).unwrap());
            let dump = code.to_string();
            assert!(dump.contains("(logical-left "), "{dump}");
            assert!(dump.contains("(logical-finish "), "{dump}");

            let mut byte_vm = Interpreter::new(&package, Budget::default()).unwrap();
            let mut byte_env = env.clone();
            let byte_res = byte_vm
                .execute_code(&code, &mut byte_env)
                .map(|flow| match flow {
                    Flow::Value(v) => v,
                    other => panic!("unexpected bytecode flow: {other:?}"),
                });

            let mut tree_vm = Interpreter::new(&package, Budget::default()).unwrap();
            let mut tree_env = env.clone();
            let tree_res = tree_vm.eval(expr, &mut tree_env).map(|flow| match flow {
                Flow::Value(v) => v,
                other => panic!("unexpected tree flow: {other:?}"),
            });

            assert_eq!(
                byte_res.as_ref().map_err(|e| e.kind.clone()),
                tree_res.as_ref().map_err(|e| e.kind.clone())
            );
            assert_eq!(
                byte_env.get(&flag).cloned(),
                tree_env.get(&flag).cloned(),
                "side effects diverged"
            );
            (code, byte_res, byte_env)
        };

        // 1. Symbolic `bool` short-circuit (`and` with false LHS skips RHS, `or` with true LHS skips RHS).
        let mut bool_env = Environment::new();
        bool_env.insert(slot_a, Value::Bool(false));
        bool_env.insert(slot_b, Value::Bool(true));
        bool_env.insert(flag, Value::Bool(false));
        let expr_and_short = Expr {
            source,
            ty: assoc_ty.clone(),
            kind: K::And(
                Box::new(local_sym(slot_a, &assoc_ty)),
                Box::new(assign_flag_then(local_sym(slot_b, &assoc_ty), &assoc_ty)),
            ),
        };
        let (_, res, env_after) = run_both(&expr_and_short, &bool_env);
        assert_eq!(res.unwrap(), Value::Bool(false));
        assert_eq!(env_after.get(&flag), Some(&Value::Bool(false)));

        let expr_or_short = Expr {
            source,
            ty: assoc_ty.clone(),
            kind: K::Or(
                Box::new(local_sym(slot_b, &assoc_ty)),
                Box::new(assign_flag_then(local_sym(slot_a, &assoc_ty), &assoc_ty)),
            ),
        };
        let (_, res, env_after) = run_both(&expr_or_short, &bool_env);
        assert_eq!(res.unwrap(), Value::Bool(true));
        assert_eq!(env_after.get(&flag), Some(&Value::Bool(false)));

        // Non-short-circuiting branch evaluates RHS and updates `flag`.
        let expr_and_eval = Expr {
            source,
            ty: assoc_ty.clone(),
            kind: K::And(
                Box::new(local_sym(slot_b, &assoc_ty)),
                Box::new(assign_flag_then(local_sym(slot_a, &assoc_ty), &assoc_ty)),
            ),
        };
        let (_, res, env_after) = run_both(&expr_and_eval, &bool_env);
        assert_eq!(res.unwrap(), Value::Bool(false));
        assert_eq!(env_after.get(&flag), Some(&Value::Bool(true)));

        // 2. Symbolic `BitVec` evaluates both sides eagerly.
        let bv_ty = Term::Primitive(Primitive::BitVec(4));
        let bv4 = |word: u32| {
            Value::BitVec(
                comptime_runtime::bitvec::BitVec::from_words(
                    4,
                    &[word],
                    &mut comptime_runtime::Budget::default(),
                )
                .unwrap(),
            )
        };
        let mut bv_env = Environment::new();
        bv_env.insert(slot_a, bv4(0b1100));
        bv_env.insert(slot_b, bv4(0b1010));
        bv_env.insert(flag, Value::Bool(false));

        let expr_bv_and = Expr {
            source,
            ty: bv_ty.clone(),
            kind: K::And(
                Box::new(local_sym(slot_a, &sym_ty)),
                Box::new(assign_flag_then(local_sym(slot_b, &sym_ty), &sym_ty)),
            ),
        };
        let (_, res, env_after) = run_both(&expr_bv_and, &bv_env);
        assert_eq!(res.unwrap(), bv4(0b1000));
        assert_eq!(env_after.get(&flag), Some(&Value::Bool(true)));

        let expr_bv_or = Expr {
            source,
            ty: bv_ty,
            kind: K::Or(
                Box::new(local_sym(slot_a, &sym_ty)),
                Box::new(assign_flag_then(local_sym(slot_b, &sym_ty), &sym_ty)),
            ),
        };
        let (_, res, env_after) = run_both(&expr_bv_or, &bv_env);
        assert_eq!(res.unwrap(), bv4(0b1110));
        assert_eq!(env_after.get(&flag), Some(&Value::Bool(true)));

        // 3. Invalid dynamic LHS type rejects with ErrorKind::Type BEFORE evaluating RHS.
        let mut bad_env = Environment::new();
        bad_env.insert(slot_a, Value::UnsignedInteger(7));
        bad_env.insert(slot_b, Value::Bool(true));
        bad_env.insert(flag, Value::Bool(false));
        let (_, res, env_after) = run_both(&expr_and_short, &bad_env);
        assert_eq!(res.unwrap_err().kind, ErrorKind::Type);
        assert_eq!(env_after.get(&flag), Some(&Value::Bool(false)));

        // 4. 20-deep right-associated symbolic chain stays O(N) linear in instructions and executes cleanly.
        let mut deep_env = Environment::new();
        deep_env.insert(flag, Value::Bool(false));
        let mut chain_locals = Vec::new();
        for i in 0..20 {
            let id = LocalId { owner: 2, index: i };
            deep_env.insert(id, Value::Bool(true));
            chain_locals.push(id);
        }
        let mut deep_expr = local_sym(chain_locals[19], &assoc_ty);
        for &id in chain_locals[..19].iter().rev() {
            deep_expr = Expr {
                source,
                ty: assoc_ty.clone(),
                kind: K::And(Box::new(local_sym(id, &assoc_ty)), Box::new(deep_expr)),
            };
        }
        let (code, res, _) = run_both(&deep_expr, &deep_env);
        assert!(
            code.instructions().len() <= 120,
            "expected O(N) linear bytecode for 20-deep symbolic chain, got {} instructions",
            code.instructions().len()
        );
        assert_eq!(res.unwrap(), Value::Bool(true));
    }
}

#[cfg(test)]
#[path = "bytecode_type_equality.rs"]
mod type_equality_tests;

#[cfg(test)]
#[path = "bytecode_type_constructors.rs"]
mod type_constructor_tests;

#[cfg(test)]
#[path = "bytecode_object_borrows.rs"]
mod object_borrow_tests;

#[cfg(test)]
#[path = "bytecode_closures.rs"]
mod closure_tests;

#[cfg(test)]
#[path = "bytecode_bits.rs"]
mod bit_tests;

#[cfg(test)]
#[path = "bytecode_lists.rs"]
mod list_tests;

#[cfg(test)]
#[path = "bytecode_compilation.rs"]
mod compilation_tests;

#[cfg(test)]
#[path = "normal_types/tests.rs"]
mod normal_type_tests;

#[cfg(test)]
#[path = "input_preparation_tests.rs"]
mod input_preparation_tests;

#[cfg(test)]
#[path = "bytecode_observations.rs"]
mod observation_tests;

#[cfg(test)]
#[path = "bytecode_patterns.rs"]
mod pattern_tests;

#[cfg(test)]
#[path = "bytecode_snapshots.rs"]
mod snapshots;

#[cfg(test)]
#[path = "bytecode_associated.rs"]
mod associated;
