//! Explicit, bounded invocation of completed comptime declarations.
mod entry;
mod scope;

pub use crate::memoization::Invocation as MemoizedInvocation;
use comptime_interpretor::{Budget, Value};
use elaboration::materialization::{DeclarationSnapshot, DeclarationSource};
use nir::program::{FunctionPhase, Package};
use nir::{DeclarationId, Term};
use scope::InvocationScope;

/// Reusable preparation for one entry in an immutable compilation snapshot.
/// Code is shared; values, mutable storage and evidence are fresh on each call.
pub struct PreparedInvocation {
    source: DeclarationSnapshot,
    invocation: entry::Entry,
    entry: String,
    code: comptime_interpretor::CodeSession,
    last_stats: InvocationStats,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct InvocationStats {
    pub bytecode_compilations: usize,
    pub bytecode_invocations: usize,
}

impl PreparedInvocation {
    pub fn new(
        package: std::sync::Arc<Package>,
        entry: &str,
        identity: Option<u64>,
    ) -> Result<Self, String> {
        Self::new_in_budget(package, entry, identity, &mut Budget::default().steps)
    }

    /// Select an entry using the caller's construction allowance. Later source
    /// projection and execution consume the allowance supplied to `invoke`.
    pub fn new_in_budget(
        package: std::sync::Arc<Package>,
        entry: &str,
        identity: Option<u64>,
        fuel: &mut u64,
    ) -> Result<Self, String> {
        let invocation =
            entry::select_in(&package, entry, FunctionPhase::Comptime, identity, fuel)?;
        *fuel = fuel
            .checked_sub(entry.len() as u64)
            .ok_or("entry name retention budget exhausted")?;
        let code = comptime_interpretor::CodeSession::new(package.clone());
        Ok(Self {
            code,
            source: DeclarationSnapshot::new(package),
            invocation,
            entry: entry.into(),
            last_stats: InvocationStats::default(),
        })
    }

    pub fn invoke(&mut self, fuel: u64) -> Result<Value, String> {
        self.last_stats = InvocationStats::default();
        if fuel == 0 {
            return Err("invocation fuel must be positive".into());
        }
        InvocationScope::with(DeclarationSource::Snapshot(&self.source), fuel, |scope| {
            scope.execute(
                &mut self.invocation,
                &self.entry,
                None,
                Some(&mut self.code),
                &mut self.last_stats,
            )
        })
    }

    pub fn last_stats(&self) -> InvocationStats {
        self.last_stats
    }
}

/// Reusable invocation session for a compiled macro provider package.
pub struct MacroPackageSession {
    source: DeclarationSnapshot,
    code: comptime_interpretor::CodeSession,
}

impl MacroPackageSession {
    pub fn new(package: std::sync::Arc<Package>) -> Self {
        let code = comptime_interpretor::CodeSession::new(package.clone());
        Self {
            source: DeclarationSnapshot::new(package),
            code,
        }
    }

    pub fn package(&self) -> &Package {
        DeclarationSource::Snapshot(&self.source).package()
    }

    pub fn invoke_declaration(
        &mut self,
        declaration: DeclarationId,
        args: Vec<Value>,
        fuel: u64,
    ) -> Result<Value, String> {
        if fuel == 0 {
            return Err("invocation fuel must be positive".into());
        }
        validate_declaration_callable(self.package(), declaration, args.len())?;
        InvocationScope::with(DeclarationSource::Snapshot(&self.source), fuel, |scope| {
            scope.execute_declaration(
                declaration,
                args,
                Some(&mut self.code),
                &mut InvocationStats::default(),
            )
        })
    }
}

pub fn invoke_declaration_with_args(
    package: &Package,
    declaration: DeclarationId,
    args: Vec<Value>,
    fuel: u64,
) -> Result<Value, String> {
    if fuel == 0 {
        return Err("invocation fuel must be positive".into());
    }
    validate_declaration_callable(package, declaration, args.len())?;
    InvocationScope::with(DeclarationSource::Borrowed(package), fuel, |scope| {
        scope.execute_declaration(declaration, args, None, &mut InvocationStats::default())
    })
}

fn validate_declaration_callable(
    package: &Package,
    declaration: DeclarationId,
    arg_count: usize,
) -> Result<(), String> {
    let function = package
        .functions
        .iter()
        .find(|f| f.interface.declaration == declaration)
        .ok_or_else(|| format!("missing comptime declaration {declaration}"))?;
    let iface = &function.interface;
    if iface.phase != FunctionPhase::Comptime {
        return Err(format!(
            "declaration '{}' ({declaration}) is not a comptime function",
            iface.name
        ));
    }
    if !iface.type_parameters.is_empty() {
        return Err(format!(
            "macro handler '{}' cannot have generic type parameters",
            iface.name
        ));
    }
    if !iface.env_parameters.is_empty() {
        return Err(format!(
            "macro handler '{}' cannot have runtime environment parameters",
            iface.name
        ));
    }
    if iface.parameters.len() != arg_count {
        return Err(format!(
            "macro handler '{}' expects {} argument(s), got {}",
            iface.name,
            iface.parameters.len(),
            arg_count
        ));
    }
    Ok(())
}

pub fn invoke(package: &Package, entry: &str, fuel: u64) -> Result<Value, String> {
    invoke_selected(package, entry, None, fuel)
}

/// Invoke an entry belonging to a driver-selected semantic package identity.
pub fn invoke_in_package(
    package: &Package,
    identity: u64,
    entry: &str,
    fuel: u64,
) -> Result<Value, String> {
    invoke_selected(package, entry, Some(identity), fuel)
}

/// Invoke through the ordinary driver preparation with a checked HIR publisher.
/// The caller retains the publisher and can recover its latest NIR afterward.
pub fn invoke_in_package_with_struct_publisher(
    package: &Package,
    identity: u64,
    entry: &str,
    fuel: u64,
    publisher: &elaboration::definitions::StructPublisher<'_>,
) -> Result<Value, String> {
    invoke_selected_with_publisher(package, entry, Some(identity), fuel, Some(publisher))
}

pub(crate) fn invoke_selected(
    package: &Package,
    entry: &str,
    identity: Option<u64>,
    fuel: u64,
) -> Result<Value, String> {
    invoke_selected_with_publisher(package, entry, identity, fuel, None)
}

fn with_selected_invocation<T>(
    package: &Package,
    entry: &str,
    identity: Option<u64>,
    mut fuel: u64,
    run: impl FnOnce(InvocationScope<'_>, &mut entry::Entry) -> Result<T, String>,
) -> Result<T, String> {
    if fuel == 0 {
        return Err("invocation fuel must be positive".into());
    }
    let mut invocation =
        entry::select_in(package, entry, FunctionPhase::Comptime, identity, &mut fuel)?;
    InvocationScope::with(DeclarationSource::Borrowed(package), fuel, |scope| {
        run(scope, &mut invocation)
    })
}

fn invoke_selected_with_publisher(
    package: &Package,
    entry: &str,
    identity: Option<u64>,
    fuel: u64,
    publisher: Option<&dyn elaboration::definitions::StructBuildService>,
) -> Result<Value, String> {
    with_selected_invocation(package, entry, identity, fuel, |scope, invocation| {
        scope.execute(
            invocation,
            entry,
            publisher,
            None,
            &mut InvocationStats::default(),
        )
    })
}

pub(crate) fn invoke_publishing(
    package: &Package,
    entry: &str,
    identity: u64,
    next: u32,
    structural_fuel: &mut usize,
    fuel: u64,
) -> Result<(Value, elaboration::definitions::PublishedDefinitions, u32), String> {
    with_selected_invocation(package, entry, Some(identity), fuel, |scope, invocation| {
        let publisher =
            elaboration::definitions::AllocatedDefinitionPublisher::new_with_type_solver(
                package,
                identity,
                next,
                std::mem::take(structural_fuel),
                scope.resolvers.types,
            );
        let value = scope.execute(
            invocation,
            entry,
            Some(&publisher),
            None,
            &mut InvocationStats::default(),
        );
        *structural_fuel = publisher.remaining_structural_fuel();
        let (definitions, next) = publisher.finish();
        Ok((value?, definitions, next))
    })
}

/// Prepare the normal zero-supplied-argument call plan, preserving default scope.
pub(crate) fn prepare_runtime_entry<'a>(
    package: &'a Package,
    entry: &str,
    identity: Option<u64>,
    mut fuel: u64,
) -> Result<(std::borrow::Cow<'a, Package>, nir::DeclarationId), String> {
    let selected = entry::select_in(package, entry, FunctionPhase::Runtime, identity, &mut fuel)?;
    if !selected.has_defaults() {
        return Ok((std::borrow::Cow::Borrowed(package), selected.declaration));
    }
    use nir::program::Function;
    let call = selected.default_call(package, &mut fuel)?;
    let mut declaration = nir::DeclarationId {
        package: u64::MAX,
        local: u32::MAX,
    };
    while package
        .functions
        .iter()
        .any(|item| item.declaration == declaration)
    {
        declaration.local = declaration
            .local
            .checked_sub(1)
            .ok_or("invocation declaration space exhausted")?;
    }
    let wrapper = Function {
        interface: nir::program::FunctionDeclaration {
            source: call.source,
            declaration,
            name: "<command-line-invocation>".into(),
            phase: FunctionPhase::Runtime,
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
            type_parameters: vec![],
            requirements: vec![],
            capabilities: vec![],
            parameters: vec![],
            env_parameters: vec![],
            defaults: vec![],
            signature: nir::Term::Function {
                parameters: vec![],
                result: Box::new(call.ty.clone()),
            },
        },
        body: call,
        runtime_deliveries: Default::default(),
    };
    let mut owned = package.clone();
    owned.functions.push(wrapper);
    Ok((std::borrow::Cow::Owned(owned), declaration))
}
