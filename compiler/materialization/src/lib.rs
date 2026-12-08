//! Compile-time closure of concrete function/interface dependencies. Templates
//! stay in NIR; only fixed selections are exported to the execution table.
mod associated_selection;

#[cfg(test)]
mod callable_tests;

pub use associated_selection::resolve_associated_value_for_invocation;

mod captured_templates;
mod conditional_calls;
mod dead_tails;
mod input_admission;
mod mutable_callbacks;
mod publication;
mod query_budget;
mod source_queries;

pub use source_queries::{
    AssociatedAnswer, SelectedSourceRequest, SourceInvocationQueries, check_world_predicate,
    resolve_method_for_invocation,
};

mod recursive_factories;
mod staged;
mod template_factories;

use crate::ptc::{Budget, Context};
use type_resolution::{associated, capabilities, ptc};

mod dispatch_function;
mod expansion;

pub use expansion::{DefinitionPublisher, Expansion};
use nir::program::{self as n, ExprKind as K, Pattern as P};
use nir::{DeclarationId as Id, OrderedTerm, Term};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

pub(crate) struct PackageSurfaceNames<'a>(pub(crate) &'a n::Package);

impl nir::surface_fmt::SurfaceNames for PackageSurfaceNames<'_> {
    fn declaration_name(&self, id: Id) -> Option<String> {
        if let Some(path) = self.0.declaration_paths.get(&id)
            && !path.name.is_empty()
        {
            return Some(path.name.clone());
        }
        if let Some(f) = self.0.functions.iter().find(|f| f.declaration == id)
            && !f.name.is_empty()
        {
            return Some(f.name.clone());
        }
        if let Some(s) = self.0.structs.iter().find(|s| s.declaration == id)
            && !s.name.is_empty()
        {
            return Some(s.name.clone());
        }
        if let Some(e) = self.0.enums.iter().find(|e| e.declaration == id)
            && !e.name.is_empty()
        {
            return Some(e.name.clone());
        }
        if let Some(nt) = self.0.newtypes.iter().find(|nt| nt.declaration == id)
            && !nt.name.is_empty()
        {
            return Some(nt.name.clone());
        }
        for tr in &self.0.traits {
            if tr.declaration == id && !tr.name.is_empty() {
                return Some(tr.name.clone());
            }
            if let Some(m) = tr.methods.iter().find(|m| m.declaration == id)
                && !m.name.is_empty()
            {
                return Some(m.name.clone());
            }
        }
        if let Some(s) = self.0.statics.iter().find(|s| s.declaration == id)
            && !s.name.is_empty()
        {
            return Some(s.name.clone());
        }
        if let Some(e) = self.0.effects.iter().find(|e| e.declaration == id)
            && !e.name.is_empty()
        {
            return Some(e.name.clone());
        }
        None
    }

    fn is_variadic_param(&self, head: Id, arg_index: usize) -> bool {
        self.0
            .normal_forms
            .iter()
            .find(|nf| nf.declaration == head)
            .and_then(|nf| nf.collector.as_ref())
            .is_some_and(|collector| collector.slot == arg_index)
    }

    fn variant_name(&self, decl: Id, index: u32) -> Option<String> {
        self.0
            .enums
            .iter()
            .find(|e| e.declaration == decl)
            .and_then(|e| e.variants.get(index as usize))
            .map(|v| v.name.clone())
    }
}

pub(crate) fn fmt_copy_budget(reason: nir::copy_budget::CopyBudgetExhausted) -> &'static str {
    match reason {
        nir::copy_budget::CopyBudgetExhausted::Steps => "step limit reached",
        nir::copy_budget::CopyBudgetExhausted::Depth => "depth limit reached",
    }
}

pub(crate) fn fmt_comptime_error_kind(kind: comptime_interpretor::ErrorKind) -> String {
    comptime_interpretor::Error { kind, source: None }.to_string()
}

#[derive(Clone, PartialEq, Eq)]
struct OrderedFunctionKey(Id, Vec<OrderedTerm>);

impl OrderedFunctionKey {
    fn new(id: Id, arguments: &[Term]) -> Self {
        Self(id, arguments.iter().cloned().map(OrderedTerm).collect())
    }
}

impl Ord for OrderedFunctionKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0).then_with(|| self.1.cmp(&other.1))
    }
}

impl PartialOrd for OrderedFunctionKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct OrderedFunctionKeyRef<'a>(Id, &'a [Term]);

impl Ord for OrderedFunctionKeyRef<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .cmp(&other.0)
            .then_with(|| nir::cmp_term_slice(self.1, other.1))
    }
}

impl PartialOrd for OrderedFunctionKeyRef<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct OrderedInstanceKey(iir::InstanceKey);

impl Ord for OrderedInstanceKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .declaration
            .cmp(&other.0.declaration)
            .then_with(|| nir::cmp_term_slice(&self.0.arguments, &other.0.arguments))
    }
}

impl PartialOrd for OrderedInstanceKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct OrderedInterfaceSubject(n::InterfaceInstance, OrderedTerm);

impl OrderedInterfaceSubject {
    fn new(interface: n::InterfaceInstance, subject: Term) -> Self {
        Self(interface, OrderedTerm(subject))
    }
}

impl Ord for OrderedInterfaceSubject {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .declaration
            .cmp(&other.0.declaration)
            .then_with(|| nir::cmp_term_slice(&self.0.arguments, &other.0.arguments))
            .then_with(|| self.1.cmp(&other.1))
    }
}

impl PartialOrd for OrderedInterfaceSubject {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct OrderedOperation(nir::effects::Operation);

impl Ord for OrderedOperation {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        nir::cmp_effect_operation(&self.0, &other.0)
    }
}

impl PartialOrd for OrderedOperation {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

use type_resolution::dispatch::DeclarationWorld;
pub use type_resolution::dispatch::{
    BorrowedCatalog, ClosedDeclarations, DeclarationSnapshot, DeclarationSource, MemberDataSource,
    PreparedCatalog,
};

// Interface defaults use interface parameter identities, independently of the
// selected body's parameter names. Only their free references move to the body
// namespace; closure-owned bindings remain local to that closure.
fn rebind_default_locals(
    expression: &mut n::Expr,
    aliases: &std::collections::BTreeMap<n::LocalId, n::LocalId>,
    fuel: &mut usize,
    depth: usize,
) -> Result<(), String> {
    if depth >= 128 {
        return Err("staged method default scope depth exceeded".into());
    }
    iir::visit::expression_mut_pruned(expression, fuel, |expr, fuel| {
        if let K::Closure {
            captures,
            parameters,
            body,
        } = &mut expr.kind
        {
            *fuel = fuel
                .checked_sub(aliases.len() + captures.len() + parameters.len())
                .ok_or("staged method default binding budget exhausted")?;
            let mut inner = aliases.clone();
            for parameter in parameters {
                inner.remove(parameter);
            }
            for capture in captures {
                inner.remove(&capture.binding);
                if let Some(value) = &mut capture.value {
                    rebind_default_locals(value, aliases, fuel, depth + 1)?;
                } else if let Some(binding) = aliases.get(&capture.binding) {
                    capture.value = Some(Box::new(n::Expr {
                        source: expr.source,
                        ty: capture.ty.clone(),
                        kind: K::Local(*binding),
                    }));
                }
            }
            rebind_default_locals(std::sync::Arc::make_mut(body), &inner, fuel, depth + 1)?;
            return Ok(false);
        }
        match &mut expr.kind {
            K::Local(binding) => {
                if let Some(replacement) = aliases.get(binding) {
                    *binding = *replacement;
                }
            }
            K::Assign { place, .. } | K::BitAssign { place, .. } | K::BitUpdate { place, .. } => {
                if let Some(replacement) = aliases.get(&place.root) {
                    place.root = *replacement;
                }
            }
            _ => {}
        }
        Ok(true)
    })
}

enum Task {
    Function(Id, Vec<Term>),
    Interface(n::InterfaceInstance, Term),
    Type(Term),
    Static(Id),
}

#[derive(Clone)]
struct ClosureScope {
    allowed: BTreeSet<n::LocalId>,
    env_parameters: Vec<n::RuntimeEnvParameter>,
}

struct MaterializationIndexes {
    functions: HashMap<Id, usize>,
    quote_templates: HashMap<Id, usize>,
    implementations: HashMap<Id, usize>,
    traits: HashMap<Id, usize>,
    structs: HashMap<Id, usize>,
    enums: HashMap<Id, usize>,
    newtypes: HashMap<Id, usize>,
    statics: HashMap<Id, usize>,
}

impl MaterializationIndexes {
    fn build(package: &n::Package) -> Self {
        let mut functions = HashMap::with_capacity(package.functions.len());
        for (idx, f) in package.functions.iter().enumerate() {
            functions.entry(f.declaration).or_insert(idx);
        }
        let mut quote_templates = HashMap::with_capacity(package.quote_templates.len());
        for (idx, f) in package.quote_templates.iter().enumerate() {
            quote_templates.entry(f.declaration).or_insert(idx);
        }
        let mut implementations = HashMap::with_capacity(package.implementations.len());
        for (idx, item) in package.implementations.iter().enumerate() {
            implementations.entry(item.declaration).or_insert(idx);
        }
        let mut traits = HashMap::with_capacity(package.traits.len());
        for (idx, item) in package.traits.iter().enumerate() {
            traits.entry(item.declaration).or_insert(idx);
        }
        let mut structs = HashMap::with_capacity(package.structs.len());
        for (idx, item) in package.structs.iter().enumerate() {
            structs.entry(item.declaration).or_insert(idx);
        }
        let mut enums = HashMap::with_capacity(package.enums.len());
        for (idx, item) in package.enums.iter().enumerate() {
            enums.entry(item.declaration).or_insert(idx);
        }
        let mut newtypes = HashMap::with_capacity(package.newtypes.len());
        for (idx, item) in package.newtypes.iter().enumerate() {
            newtypes.entry(item.declaration).or_insert(idx);
        }
        let mut statics = HashMap::with_capacity(package.statics.len());
        for (idx, item) in package.statics.iter().enumerate() {
            statics.entry(item.declaration).or_insert(idx);
        }
        Self {
            functions,
            quote_templates,
            implementations,
            traits,
            structs,
            enums,
            newtypes,
            statics,
        }
    }

    #[inline]
    fn function<'a>(&self, package: &'a n::Package, id: Id) -> Option<&'a n::Function> {
        self.functions.get(&id).and_then(|&idx| package.functions.get(idx))
    }

    #[inline]
    fn function_or_quote<'a>(&self, package: &'a n::Package, id: Id) -> Option<&'a n::Function> {
        self.functions
            .get(&id)
            .and_then(|&idx| package.functions.get(idx))
            .or_else(|| {
                self.quote_templates
                    .get(&id)
                    .and_then(|&idx| package.quote_templates.get(idx))
            })
    }

    #[inline]
    fn implementation<'a>(&self, package: &'a n::Package, id: Id) -> Option<&'a n::Implementation> {
        self.implementations
            .get(&id)
            .and_then(|&idx| package.implementations.get(idx))
    }

    #[inline]
    fn trait_def<'a>(&self, package: &'a n::Package, id: Id) -> Option<&'a n::Trait> {
        self.traits.get(&id).and_then(|&idx| package.traits.get(idx))
    }

    #[inline]
    fn struct_def<'a>(&self, package: &'a n::Package, id: Id) -> Option<&'a n::Struct> {
        self.structs.get(&id).and_then(|&idx| package.structs.get(idx))
    }

    #[inline]
    fn enum_def<'a>(&self, package: &'a n::Package, id: Id) -> Option<&'a n::Enum> {
        self.enums.get(&id).and_then(|&idx| package.enums.get(idx))
    }

    #[inline]
    fn newtype_def<'a>(
        &self,
        package: &'a n::Package,
        id: Id,
    ) -> Option<&'a nir::newtypes::Newtype> {
        self.newtypes
            .get(&id)
            .and_then(|&idx| package.newtypes.get(idx))
    }

    #[inline]
    fn static_def<'a>(&self, package: &'a n::Package, id: Id) -> Option<&'a n::Static> {
        self.statics.get(&id).and_then(|&idx| package.statics.get(idx))
    }
}

struct Builder<'a, 'e> {
    expansion: Option<&'e dyn Expansion>,
    quote_cursor: u32,
    inline_effects: BTreeSet<Id>,
    active_staged_inlines: BTreeSet<Id>,
    quote_sources: Vec<n::ExpansionSource>,
    retain_templates: bool,
    package: &'a n::Package,
    indexes: std::sync::Arc<MaterializationIndexes>,
    world: DeclarationWorld<'a>,
    value_scope: input_admission::ValueScope,
    queue: VecDeque<Task>,
    functions: BTreeSet<OrderedFunctionKey>,
    staged_functions: BTreeMap<OrderedFunctionKey, n::Function>,
    generated_functions: BTreeMap<Id, n::Function>,
    recursive_factories: BTreeMap<OrderedInstanceKey, recursive_factories::Selection>,
    invocation_snapshot: Option<staged::Snapshot>,
    staged_memo: staged::StagedMemoCache,
    snapshot_preseed: Option<staged::OwnedSnapshotPreseed>,
    types: BTreeSet<OrderedTerm>,
    // Definition-side views may retain abstract projections. Never feed this
    // cache into strict normalization or publish it as completed IIR evidence.
    staging_views: HashMap<Term, Term>,
    interfaces: BTreeMap<OrderedInterfaceSubject, usize>,
    associated_demands: BTreeSet<(usize, Id)>,
    output: Vec<n::DispatchInstance>,
    fuel: usize,
    budget: Budget,
    instances: Option<Vec<iir::FunctionInstance>>,
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    runtime_domains: BTreeMap<nir::RuntimeId, Term>,
    global_runtime_deliveries: BTreeMap<nir::RuntimeId, n::Expr>,
    nominals: Vec<iir::NominalInstance>,
    interface_contracts: Vec<iir::InterfaceContract>,
    dyn_interfaces: Vec<iir::DynInterface>,
    dyn_vtables: Vec<iir::DynVtable>,
    effect_contracts: Vec<iir::effects::Contract>,
    effect_instances: BTreeSet<OrderedOperation>,
    statics: Vec<n::Static>,
    static_declarations: BTreeSet<Id>,
    frozen_methods: Vec<n::Expr>,
    callable_identities: Vec<iir::CallableIdentity>,
    type_cores: nir::TypeInterner,
    expression_owner: Option<u64>,
    active_caller_env: Option<(
        Vec<n::RuntimeEnvParameter>,
        BTreeMap<nir::RuntimeId, n::Expr>,
    )>,
    active_closure_scopes: Vec<ClosureScope>,
}

/// Pre-computed concrete dispatch instances for a verified upstream package
/// prefix, reusable across downstream edits without re-draining upstream items.
#[derive(Clone, Debug, PartialEq)]
pub struct CachedUpstreamDispatch {
    pub packages: Vec<u64>,
    pub instances: Vec<n::DispatchInstance>,
}

/// Bounded, transactional: failure returns no partially materialized world.
pub fn dispatch_instances(
    package: &n::Package,
    budget: Budget,
) -> Result<Vec<n::DispatchInstance>, String> {
    build(
        DeclarationSource::Borrowed(package),
        budget,
        Roots::All,
        BTreeSet::new(),
        &[],
        None,
        None,
    )
    .map(|result| result.dispatch)
}

/// Incremental variant of [`dispatch_instances`] that reuses a cached upstream
/// package-prefix dispatch table when all prefix packages are verified and
/// unchanged, and optionally snapshots the verified upstream prefix for
/// downstream reuse.
pub fn dispatch_instances_incremental(
    package: &n::Package,
    budget: Budget,
    verified_upstream_packages: &BTreeSet<u64>,
    seed: Option<&CachedUpstreamDispatch>,
    record_upstream_packages: &BTreeSet<u64>,
) -> Result<(Vec<n::DispatchInstance>, Option<CachedUpstreamDispatch>), String> {
    dispatch_instances_incremental_with_options(
        package,
        budget,
        verified_upstream_packages,
        seed,
        record_upstream_packages,
        false,
    )
}

/// Like [`dispatch_instances_incremental`], with `allow_partial_upstream` for
/// reachable-only `check` mode where verified upstream packages may omit
/// unreachable function bodies from `package.functions`.
pub fn dispatch_instances_incremental_with_options(
    package: &n::Package,
    budget: Budget,
    verified_upstream_packages: &BTreeSet<u64>,
    seed: Option<&CachedUpstreamDispatch>,
    record_upstream_packages: &BTreeSet<u64>,
    allow_partial_upstream: bool,
) -> Result<(Vec<n::DispatchInstance>, Option<CachedUpstreamDispatch>), String> {
    dispatch_instances_incremental_with_source(
        DeclarationSource::Borrowed(package),
        budget,
        verified_upstream_packages,
        seed,
        record_upstream_packages,
        allow_partial_upstream,
    )
}

/// Like [`dispatch_instances_incremental_with_options`], accepting a prepared
/// [`DeclarationSource`] so callers can share its declaration theory and
/// implementation index with subsequent analyses.
pub fn dispatch_instances_incremental_with_source(
    source: DeclarationSource<'_>,
    budget: Budget,
    verified_upstream_packages: &BTreeSet<u64>,
    seed: Option<&CachedUpstreamDispatch>,
    record_upstream_packages: &BTreeSet<u64>,
    allow_partial_upstream: bool,
) -> Result<(Vec<n::DispatchInstance>, Option<CachedUpstreamDispatch>), String> {
    let package = source.package();
    let package_order = collect_dispatch_package_order(package);
    let active_seed = seed.filter(|s| {
        if s.packages.is_empty()
            || !s
                .packages
                .iter()
                .all(|pkg| verified_upstream_packages.contains(pkg))
        {
            return false;
        }
        if allow_partial_upstream {
            true
        } else {
            s.packages.len() <= package_order.len()
                && package_order[..s.packages.len()] == s.packages[..]
        }
    });
    if let Some(seed) = active_seed {
        let seeded_pkgs: BTreeSet<u64> = seed.packages.iter().copied().collect();
        let all_seeded = if allow_partial_upstream {
            package_order.iter().all(|pkg| seeded_pkgs.contains(pkg))
        } else {
            seed.packages.len() == package_order.len()
        };
        if all_seeded {
            let record_prefix_len = package_order
                .iter()
                .take_while(|pkg| record_upstream_packages.contains(pkg))
                .count();
            let recorded = (!allow_partial_upstream && record_prefix_len == seed.packages.len())
                .then(|| seed.clone());
            return Ok((seed.instances.clone(), recorded));
        }
    }
    let mut recorded = None;
    let result = build(
        source,
        budget,
        Roots::AllIncremental {
            verified_upstream: verified_upstream_packages,
            seed: active_seed,
            record_upstream: record_upstream_packages,
            recorded: &mut recorded,
            allow_partial_upstream,
        },
        BTreeSet::new(),
        &[],
        None,
        None,
    )?;
    Ok((result.dispatch, recorded))
}

/// Prepare transitive dispatch dependencies of explicit entry points and the
/// parent/capability closure of concrete implementations retained by the NIR VM.
/// Unrelated function bodies remain unvisited.
/// This preserves NIR function bodies and does not impose runtime IIR closure
/// or layout requirements on a comptime invocation.
pub fn dispatch_instances_for_roots(
    package: &n::Package,
    roots: &[iir::InstanceKey],
    budget: Budget,
) -> Result<Vec<n::DispatchInstance>, String> {
    build(
        DeclarationSource::Borrowed(package),
        budget,
        Roots::Dispatch(roots),
        BTreeSet::new(),
        &[],
        None,
        None,
    )
    .map(|result| result.dispatch)
}

/// Prepare reachable dispatch while retaining ordinary comptime input telescopes
/// for binding by the interpreter at invocation time. Type and value inputs both
/// remain invocation binders; this does not authorize their IIR materialization.
pub fn dispatch_instances_for_invocation(
    package: &n::Package,
    roots: &[iir::InstanceKey],
    budget: Budget,
) -> Result<Vec<n::DispatchInstance>, String> {
    build(
        DeclarationSource::Borrowed(package),
        budget,
        Roots::Invocation(roots),
        BTreeSet::new(),
        &[],
        None,
        None,
    )
    .map(|result| result.dispatch)
}

/// Resolve one concrete method through the same checked dispatch closure used
/// by execution. Consumers must still enforce the interface's call contract;
/// the selected body identity alone is not permission to access memory.
pub fn resolve_method_instance(
    package: &n::Package,
    callee: &n::Expr,
    fuel: &mut usize,
) -> Result<n::MethodInstance, String> {
    resolve_method_instance_in_source(DeclarationSource::Borrowed(package), callee, fuel)
}

pub fn resolve_method_instance_in_source(
    source: DeclarationSource<'_>,
    callee: &n::Expr,
    fuel: &mut usize,
) -> Result<n::MethodInstance, String> {
    let mut selected = None;
    let budget = Budget {
        steps: *fuel,
        ..Budget::default()
    };
    let result = build_metered(
        source,
        budget,
        fuel,
        Roots::Method(callee, &mut selected),
        BTreeSet::new(),
        &[],
        None,
        None,
    )?;
    *fuel = result.remaining;
    selected.ok_or_else(|| "method selection produced no body identity".into())
}

/// Prepare an invocation-demanded method identity in the frozen source world.
/// No implementation body is traversed or executed by this selection.
pub fn resolve_method_identity_in_context(
    package: &n::Package,
    callee: &n::Expr,
    context: &Context,
    assumptions: &[n::TraitRequirement],
    fuel: &mut usize,
) -> Result<n::MethodInstance, nir::NominalAdmissionError> {
    SourceInvocationQueries::new(package, context, assumptions).identity(callee, fuel)
}

/// Normalize annotations on a private expansion candidate without invoking
/// code, selecting bodies or publishing an executable instance. Unresolved
/// definition-side projections remain views; opaque heads retain identity.
struct StagingAnnotationRewriter<F>(F);

impl<F: FnMut(&Term) -> Result<Term, String>> n::Rewriter for StagingAnnotationRewriter<F> {
    const SPECIALIZE: bool = true;

    type Error = String;

    fn ty(&mut self, ty: &mut Term) -> Result<(), String> {
        if matches!(ty, Term::Primitive(_)) {
            return Ok(());
        }
        *ty = (self.0)(ty)?;
        Ok(())
    }

    fn expression(&mut self, expression: &mut n::Expr) -> Result<bool, String> {
        // An interface reference retains the declaration-side signature. Its
        // associated result is normalized on the enclosing call, not erased
        // from the method contract before dispatch/materialization checks it.
        Ok(!matches!(expression.kind, K::TraitMethod { .. }))
    }
}

pub fn normalize_inline_annotations(
    package: &n::Package,
    function: &mut n::Function,
    fuel: &mut usize,
) -> Result<(), String> {
    let budget = Budget {
        steps: *fuel,
        ..Budget::default()
    };
    let result = build_metered(
        DeclarationSource::Borrowed(package),
        budget,
        fuel,
        Roots::Annotations(function),
        BTreeSet::new(),
        &[],
        None,
        None,
    )?;
    *fuel = result.remaining;
    Ok(())
}

/// Select a quote body without enqueueing it as an executable function.
pub fn resolve_quote_method_instance(
    package: &n::Package,
    callee: &n::Expr,
    fuel: &mut usize,
) -> Result<n::MethodInstance, String> {
    resolve_quote_method_instance_in_source(DeclarationSource::Borrowed(package), callee, fuel)
}

/// Select a quote body using a shared declaration source without enqueueing it
/// as an executable function.
pub fn resolve_quote_method_instance_in_source(
    source: DeclarationSource<'_>,
    callee: &n::Expr,
    fuel: &mut usize,
) -> Result<n::MethodInstance, String> {
    let mut selected = None;
    let budget = Budget {
        steps: *fuel,
        ..Budget::default()
    };
    let result = build_metered(
        source,
        budget,
        fuel,
        Roots::QuoteMethod(callee, &mut selected),
        BTreeSet::new(),
        &[],
        None,
        None,
    )?;
    *fuel = result.remaining;
    selected.ok_or("quote selection produced no body identity".into())
}

/// Private comptime snapshots may retain admitted rigid binder premises.
pub fn dispatch_instances_in_context(
    package: &n::Package,
    context: &Context,
    assumptions: &[n::TraitRequirement],
    value_parameters: &[(Id, Term)],
    live_methods: &[comptime_interpretor::TraitMethodIdentity],
    budget: &mut Budget,
) -> Result<Vec<n::DispatchInstance>, String> {
    let result = build(
        DeclarationSource::Borrowed(package),
        *budget,
        Roots::AllWithMethods(live_methods),
        BTreeSet::new(),
        &[],
        Some(DispatchContext {
            types: context,
            assumptions,
            value_parameters,
        }),
        None,
    );
    match result {
        Ok(result) => {
            budget.steps = result.remaining;
            Ok(result.dispatch)
        }
        Err(reason) => {
            // A failed private build publishes no graph and cannot refund
            // work performed before its diagnostic was produced.
            budget.steps = 0;
            Err(reason)
        }
    }
}

/// Materialize an explicit set of function instances. Failure publishes no
/// partial graph; recursive calls reuse the same instance identity.
pub fn instantiate(
    package: &n::Package,
    roots: &[iir::InstanceKey],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: Budget,
    expansion: &dyn Expansion,
) -> Result<iir::Package, String> {
    instantiate_with_types(package, roots, &[], runtime_bindings, budget, expansion)
}

/// Retain layouts needed by external concrete operations, including cleanup.
pub fn instantiate_with_types(
    package: &n::Package,
    roots: &[iir::InstanceKey],
    types: &[nir::Term],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: Budget,
    expansion: &dyn Expansion,
) -> Result<iir::Package, String> {
    instantiate_with_types_in_source(
        DeclarationSource::Borrowed(package),
        roots,
        types,
        runtime_bindings,
        budget,
        expansion,
    )
}

/// Reuse immutable declaration metadata; every materialization still owns its
/// proof context, expansion state, work queue and transactional output graph.
pub fn instantiate_in_source(
    source: DeclarationSource<'_>,
    roots: &[iir::InstanceKey],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: Budget,
    expansion: &dyn Expansion,
) -> Result<iir::Package, String> {
    instantiate_with_types_in_source(source, roots, &[], runtime_bindings, budget, expansion)
}

/// Retain external layout roots in the same source-bound materialization.
pub fn instantiate_with_types_in_source(
    source: DeclarationSource<'_>,
    roots: &[iir::InstanceKey],
    types: &[nir::Term],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    mut budget: Budget,
    expansion: &dyn Expansion,
) -> Result<iir::Package, String> {
    instantiate_with_types_in_source_in_budget(
        source,
        roots,
        types,
        runtime_bindings,
        &mut budget,
        expansion,
    )
}

/// One construction allowance covers input phase checks, dependency discovery,
/// expansion, retained metadata and final graph validation. Failed construction
/// reserves the granted allowance and never returns a partial graph.
pub fn instantiate_with_types_in_source_in_budget(
    source: DeclarationSource<'_>,
    roots: &[iir::InstanceKey],
    types: &[nir::Term],
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    budget: &mut Budget,
    expansion: &dyn Expansion,
) -> Result<iir::Package, String> {
    InstantiationSession::new(source).instantiate(roots, types, runtime_bindings, budget, expansion)
}

struct IncrementalIir<'a> {
    roots: Vec<iir::InstanceKey>,
    type_roots: Vec<nir::Term>,
    quote_cursor: u32,
    inline_effects: BTreeSet<Id>,
    quote_sources: Vec<n::ExpansionSource>,
    world: DeclarationWorld<'a>,
    value_scope: input_admission::ValueScope,
    functions: BTreeSet<OrderedFunctionKey>,
    staged_functions: BTreeMap<OrderedFunctionKey, n::Function>,
    generated_functions: BTreeMap<Id, n::Function>,
    recursive_factories: BTreeMap<OrderedInstanceKey, recursive_factories::Selection>,
    invocation_snapshot: Option<staged::Snapshot>,
    staged_memo: staged::StagedMemoCache,
    types: BTreeSet<OrderedTerm>,
    staging_views: HashMap<Term, Term>,
    interfaces: BTreeMap<OrderedInterfaceSubject, usize>,
    associated_demands: BTreeSet<(usize, Id)>,
    output: Vec<n::DispatchInstance>,
    instances: Vec<iir::FunctionInstance>,
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    runtime_domains: BTreeMap<nir::RuntimeId, Term>,
    global_runtime_deliveries: BTreeMap<nir::RuntimeId, n::Expr>,
    nominals: Vec<iir::NominalInstance>,
    interface_contracts: Vec<iir::InterfaceContract>,
    dyn_interfaces: Vec<iir::DynInterface>,
    dyn_vtables: Vec<iir::DynVtable>,
    effect_contracts: Vec<iir::effects::Contract>,
    effect_instances: BTreeSet<OrderedOperation>,
    statics: Vec<n::Static>,
    static_declarations: BTreeSet<Id>,
    frozen_methods: Vec<n::Expr>,
    callable_identities: Vec<iir::CallableIdentity>,
    type_cores: nir::TypeInterner,
    validated_counts: (usize, usize, usize, usize, usize, usize, usize, usize),
}

fn term_is_phase_certified(
    term: &Term,
    checked_declarations: &BTreeSet<nir::DeclarationId>,
    checked_runtime_ids: &BTreeSet<nir::RuntimeId>,
    checked_primitives: &BTreeSet<nir::Primitive>,
    checked_structural: &[bool; 8],
) -> bool {
    for t in term.structural_terms() {
        match t {
            Term::Primitive(p) => {
                if !checked_primitives.contains(p) {
                    return false;
                }
            }
            Term::Optional(_) => {
                if !checked_structural[0] {
                    return false;
                }
            }
            Term::ErrorResult { .. } | Term::DeferredErrorResult { .. } => {
                if !checked_structural[1] {
                    return false;
                }
            }
            Term::Pointer(_) => {
                if !checked_structural[2] {
                    return false;
                }
            }
            Term::Tuple(_) => {
                if !checked_structural[3] {
                    return false;
                }
            }
            Term::Record(_) => {
                if !checked_structural[4] {
                    return false;
                }
            }
            Term::Function { .. }
            | Term::ComptimeFunction(_)
            | Term::NormalFormFunction(_, _)
            | Term::UnsafeFunction(_)
            | Term::PureFunction(_)
            | Term::Closure { .. }
            | Term::ContextualClosure { .. } => {
                if !checked_structural[5] {
                    return false;
                }
            }
            Term::Lift(_) => {
                if !checked_structural[6] {
                    return false;
                }
            }
            Term::Computation { effects, .. } => {
                if !checked_structural[7] {
                    return false;
                }
                for op in effects {
                    if !checked_declarations.contains(&op.declaration) {
                        return false;
                    }
                }
            }
            Term::Nominal { declaration, .. }
            | Term::TraitObject {
                interface: declaration,
                ..
            }
            | Term::Rigid { declaration, .. }
            | Term::NormalForm {
                head: declaration, ..
            }
            | Term::FunctionValue { declaration, .. }
            | Term::ClosureSnapshot {
                factory: declaration,
                ..
            } => {
                if !checked_declarations.contains(declaration) {
                    return false;
                }
            }
            Term::AssociatedType { origin, .. } => {
                if !checked_declarations.contains(&origin.interface)
                    || !checked_declarations.contains(&origin.member)
                {
                    return false;
                }
            }
            Term::AssociatedValue(proj) => {
                if !checked_declarations.contains(&proj.origin.interface)
                    || !checked_declarations.contains(&proj.origin.member)
                {
                    return false;
                }
            }
            Term::AssociatedTypeCall(call) => {
                if !checked_declarations.contains(&call.origin.interface)
                    || !checked_declarations.contains(&call.origin.member)
                {
                    return false;
                }
            }
            Term::ComptimeCall(call) => {
                if !checked_declarations.contains(&call.declaration) {
                    return false;
                }
            }
            Term::MethodValue(method) => {
                if !checked_declarations.contains(&method.interface.declaration)
                    || !checked_declarations.contains(&method.member)
                {
                    return false;
                }
            }
            Term::Runtime(id) => {
                if !checked_runtime_ids.contains(id) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

fn record_certified_term_shapes(
    term: &Term,
    checked_primitives: &mut BTreeSet<nir::Primitive>,
    checked_structural: &mut [bool; 8],
) {
    for t in term.structural_terms() {
        match t {
            Term::Primitive(p) => {
                checked_primitives.insert(*p);
            }
            Term::Optional(_) => checked_structural[0] = true,
            Term::ErrorResult { .. } | Term::DeferredErrorResult { .. } => {
                checked_structural[1] = true;
            }
            Term::Pointer(_) => checked_structural[2] = true,
            Term::Tuple(_) => checked_structural[3] = true,
            Term::Record(_) => checked_structural[4] = true,
            Term::Function { .. }
            | Term::ComptimeFunction(_)
            | Term::NormalFormFunction(_, _)
            | Term::UnsafeFunction(_)
            | Term::PureFunction(_)
            | Term::Closure { .. }
            | Term::ContextualClosure { .. } => checked_structural[5] = true,
            Term::Lift(_) => checked_structural[6] = true,
            Term::Computation { .. } => checked_structural[7] = true,
            _ => {}
        }
    }
}

/// Repeated graph construction in one immutable source. Only completed source
/// phase validation survives `instantiate`; `extend` transactionally retains
/// monotonic incremental IIR state across prefix-growing requests.
pub struct InstantiationSession<'a> {
    source: DeclarationSource<'a>,
    indexes: std::sync::Arc<MaterializationIndexes>,
    phase_checked: bool,
    checked_declarations: BTreeSet<nir::DeclarationId>,
    checked_implementations: BTreeSet<nir::DeclarationId>,
    checked_runtime_ids: BTreeSet<nir::RuntimeId>,
    checked_primitives: BTreeSet<nir::Primitive>,
    checked_structural: [bool; 8],
    checked_global_deliveries: bool,
    incremental: Option<IncrementalIir<'a>>,
}

impl<'a> InstantiationSession<'a> {
    pub fn new(source: DeclarationSource<'a>) -> Self {
        let indexes = std::sync::Arc::new(MaterializationIndexes::build(source.package()));
        Self {
            source,
            indexes,
            phase_checked: false,
            checked_declarations: BTreeSet::new(),
            checked_implementations: BTreeSet::new(),
            checked_runtime_ids: BTreeSet::new(),
            checked_primitives: BTreeSet::new(),
            checked_structural: [false; 8],
            checked_global_deliveries: false,
            incremental: None,
        }
    }

    /// Clone only the already-verified reachable-phase sets into a fresh session
    /// without incremental IIR state, enabling lock-free parallel checking of
    /// independent roots against the same immutable `DeclarationSource`.
    pub fn clone_phase_state(&self) -> Self {
        Self {
            source: self.source,
            indexes: std::sync::Arc::clone(&self.indexes),
            phase_checked: self.phase_checked,
            checked_declarations: self.checked_declarations.clone(),
            checked_implementations: self.checked_implementations.clone(),
            checked_runtime_ids: self.checked_runtime_ids.clone(),
            checked_primitives: self.checked_primitives.clone(),
            checked_structural: self.checked_structural,
            checked_global_deliveries: self.checked_global_deliveries,
            incremental: None,
        }
    }

    fn check_reachable_phase(
        &mut self,
        package: &nir::program::Package,
        roots: &[iir::InstanceKey],
        types: &[nir::Term],
        runtime_bindings: &BTreeSet<nir::RuntimeId>,
        fuel: &mut usize,
    ) -> Result<(), String> {
        if self.checked_global_deliveries
            && roots.iter().all(|root| {
                self.checked_declarations.contains(&root.declaration)
                    && root.arguments.iter().all(|arg| {
                        term_is_phase_certified(
                            arg,
                            &self.checked_declarations,
                            &self.checked_runtime_ids,
                            &self.checked_primitives,
                            &self.checked_structural,
                        )
                    })
            })
            && types.iter().all(|ty| {
                term_is_phase_certified(
                    ty,
                    &self.checked_declarations,
                    &self.checked_runtime_ids,
                    &self.checked_primitives,
                    &self.checked_structural,
                )
            })
            && runtime_bindings
                .iter()
                .all(|rt| self.checked_runtime_ids.contains(rt))
        {
            self.phase_checked = true;
            return Ok(());
        }
        let mut seed_decls: Vec<_> = roots.iter().map(|root| root.declaration).collect();
        let mut seed_rts: Vec<_> = runtime_bindings.iter().copied().collect();
        let mut seed_terms: Vec<&nir::Term> = roots
            .iter()
            .flat_map(|root| root.arguments.iter())
            .chain(types.iter())
            .collect();
        let mut seed_exprs: Vec<&nir::program::Expr> = Vec::new();
        if !self.checked_global_deliveries {
            seed_decls.extend(package.statics.iter().map(|s| s.declaration).filter(|id| {
                !package
                    .builtin_implementation_packages
                    .contains(&id.package)
            }));
            for (rt, domain) in &package.runtime_domains {
                seed_rts.push(*rt);
                seed_terms.push(domain);
            }
            for expr in package.global_runtime_deliveries.values() {
                seed_exprs.push(expr);
            }
        }
        let seeds = nir::reachable::Seeds {
            declarations: &seed_decls,
            runtime_ids: &seed_rts,
            terms: &seed_terms,
            expressions: &seed_exprs,
            include_package_zero: false,
            programs: None,
        };
        self.source
            .phase_inspection()
            .check_reachable(
                &seeds,
                &mut self.checked_declarations,
                &mut self.checked_implementations,
                &mut self.checked_runtime_ids,
                &mut self.checked_global_deliveries,
                fuel,
            )
            .map_err(|e| format!("IIR input phase: {}", e.message))?;
        for &term in &seed_terms {
            record_certified_term_shapes(
                term,
                &mut self.checked_primitives,
                &mut self.checked_structural,
            );
        }
        self.phase_checked = true;
        Ok(())
    }

    /// Pre-validate phase reachability across a batch of roots in a single
    /// closure/prune pass so subsequent `extend` or `instantiate` calls over
    /// any subset of those roots hit the O(1) checked-closure fast path.
    pub fn precheck_reachable_roots(
        &mut self,
        roots: &[iir::InstanceKey],
        fuel: &mut usize,
    ) -> Result<(), String> {
        let package = self.source.package();
        let runtime_bindings: BTreeSet<_> = package.runtime_domains.keys().copied().collect();
        self.check_reachable_phase(package, roots, &[], &runtime_bindings, fuel)
    }

    pub fn instantiate(
        &mut self,
        roots: &[iir::InstanceKey],
        types: &[nir::Term],
        runtime_bindings: BTreeSet<nir::RuntimeId>,
        budget: &mut Budget,
        expansion: &dyn Expansion,
    ) -> Result<iir::Package, String> {
        self.incremental = None;
        let mut construction_budget = *budget;
        budget.steps = 0;
        let source = self.source;
        let package = source.package();
        construction_budget.steps = construction_budget
            .steps
            .checked_sub(1)
            .ok_or("IIR phase evidence access budget exhausted")?;
        let mut runtime_bindings = runtime_bindings;
        runtime_bindings.extend(package.runtime_domains.keys().copied());
        self.check_reachable_phase(
            package,
            roots,
            types,
            &runtime_bindings,
            &mut construction_budget.steps,
        )?;
        construction_budget.steps = construction_budget
            .steps
            .checked_sub(runtime_bindings.len())
            .ok_or("IIR runtime binding copy budget exhausted")?;
        let BuildResult {
            published_source,
            mut dispatch,
            functions,
            nominals,
            interfaces,
            dyn_interfaces,
            dyn_vtables,
            expansion_sources,
            effect_contracts,
            statics,
            callable_identities,
            runtime_domains,
            global_runtime_deliveries,
            frozen_methods,
            mut type_cores,
            remaining: mut publication_fuel,
        } = build(
            source,
            construction_budget,
            Roots::Iir(roots),
            runtime_bindings.clone(),
            types,
            None,
            Some(expansion),
        )?;
        let templates = captured_templates::storage(
            &functions,
            &frozen_methods,
            published_source
                .as_ref()
                .map(|s| s.package().as_ref())
                .unwrap_or(package),
            &dispatch,
            &mut type_cores,
            &mut publication_fuel,
        )?;
        // A selected interface may have conditionally available or simply unused
        // methods. Publish executable links only for demanded concrete bodies.
        publication::retain_demanded_methods(
            &functions,
            &templates,
            &callable_identities,
            &mut dispatch,
            &mut publication_fuel,
        )?;
        publication_fuel = publication_fuel
            .checked_sub(roots.len())
            .ok_or("IIR root copy budget exhausted")?;
        let normal_forms =
            publication::copy_normal_forms(&package.normal_forms, &mut publication_fuel)?;
        let source_pkg = published_source
            .as_ref()
            .map_or(package, |snapshot| snapshot.package().as_ref());
        let source_volatile = &source_pkg.volatile_storage;
        publication_fuel = publication_fuel
            .checked_sub(source_volatile.entry_count())
            .ok_or("IIR volatile storage copy budget exhausted")?;
        let source_match_plans = &source_pkg.match_plans;
        publication_fuel = publication_fuel
            .checked_sub(source_match_plans.entry_count())
            .ok_or("IIR match plans copy budget exhausted")?;
        let mut output = iir::Package {
            target: package.target,
            expansion_sources,
            effect_contracts,
            roots: roots.to_vec(),
            functions,
            templates,
            dispatch,
            runtime_bindings,
            runtime_domains,
            global_runtime_deliveries,
            volatile_storage: source_volatile.clone(),
            match_plans: source_match_plans.clone(),
            nominals,
            interfaces,
            dyn_interfaces,
            dyn_vtables,
            normal_forms,
            callable_identities,
            statics,
            layout_alignments: package.layout_alignments.clone(),
        };
        resolve_needs_drop_queries(&mut output, source_pkg, &mut publication_fuel)?;
        validate_materialized_bit_convert_safety(
            &output,
            published_source
                .as_ref()
                .map(|s| s.package().as_ref())
                .unwrap_or(package),
            &mut publication_fuel,
        )?;
        output.validate(&mut publication_fuel)?;
        budget.steps = publication_fuel;
        Ok(output)
    }

    pub fn extend(
        &mut self,
        roots: &[iir::InstanceKey],
        types: &[nir::Term],
        runtime_bindings: BTreeSet<nir::RuntimeId>,
        budget: &mut Budget,
        expansion: &dyn Expansion,
    ) -> Result<iir::Package, String> {
        let mat_timings = staged::mat_timings_enabled();
        let t_extend_start = mat_timings.then(std::time::Instant::now);
        let prior = self.incremental.take();
        let mut construction_budget = *budget;
        budget.steps = 0;
        let source = self.source;
        let package = source.package();
        construction_budget.steps = construction_budget
            .steps
            .checked_sub(1)
            .ok_or("IIR phase evidence access budget exhausted")?;
        let mut runtime_bindings = runtime_bindings;
        runtime_bindings.extend(package.runtime_domains.keys().copied());
        let t_phase = mat_timings.then(std::time::Instant::now);
        self.check_reachable_phase(
            package,
            roots,
            types,
            &runtime_bindings,
            &mut construction_budget.steps,
        )?;
        let phase_ms = t_phase.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1e3);
        construction_budget.steps = construction_budget
            .steps
            .checked_sub(runtime_bindings.len())
            .ok_or("IIR runtime binding copy budget exhausted")?;

        let (mut builder, new_roots, new_types, is_cold, prev_counts) = match prior {
            Some(prev)
                if prev.runtime_bindings == runtime_bindings
                    && roots.starts_with(&prev.roots)
                    && types.starts_with(&prev.type_roots) =>
            {
                let root_prefix = prev.roots.len();
                let type_prefix = prev.type_roots.len();
                let prev_counts = Some(prev.validated_counts);
                let builder = Builder {
                    expansion: Some(expansion),
                    quote_cursor: prev.quote_cursor,
                    inline_effects: prev.inline_effects,
                    active_staged_inlines: BTreeSet::new(),
                    quote_sources: prev.quote_sources,
                    retain_templates: false,
                    package,
                    indexes: std::sync::Arc::clone(&self.indexes),
                    world: prev.world,
                    value_scope: prev.value_scope,
                    queue: VecDeque::new(),
                    functions: prev.functions,
                    staged_functions: prev.staged_functions,
                    generated_functions: prev.generated_functions,
                    recursive_factories: prev.recursive_factories,
                    invocation_snapshot: prev.invocation_snapshot,
                    staged_memo: prev.staged_memo,
                    snapshot_preseed: None,
                    types: prev.types,
                    staging_views: prev.staging_views,
                    interfaces: prev.interfaces,
                    associated_demands: prev.associated_demands,
                    output: prev.output,
                    fuel: construction_budget.steps,
                    budget: construction_budget,
                    instances: Some(prev.instances),
                    runtime_bindings: prev.runtime_bindings,
                    runtime_domains: prev.runtime_domains,
                    global_runtime_deliveries: prev.global_runtime_deliveries,
                    nominals: prev.nominals,
                    interface_contracts: prev.interface_contracts,
                    dyn_interfaces: prev.dyn_interfaces,
                    dyn_vtables: prev.dyn_vtables,
                    effect_contracts: prev.effect_contracts,
                    effect_instances: prev.effect_instances,
                    statics: prev.statics,
                    static_declarations: prev.static_declarations,
                    frozen_methods: prev.frozen_methods,
                    callable_identities: prev.callable_identities,
                    type_cores: prev.type_cores,
                    expression_owner: None,
                    active_caller_env: None,
                    active_closure_scopes: Vec::new(),
                };
                (
                    builder,
                    &roots[root_prefix..],
                    &types[type_prefix..],
                    false,
                    prev_counts,
                )
            }
            _ => {
                let world = source.world(&mut construction_budget, None)?;
                let mut input_fuel = construction_budget.steps;
                let value_scope = input_admission::ValueScope::new(&[], &mut input_fuel)?;
                input_fuel = input_fuel
                    .checked_sub(
                        package
                            .effects
                            .len()
                            .saturating_add(package.expansion_sources.len()),
                    )
                    .ok_or("materialized inline effect index budget exhausted")?;
                let inline_effects = package
                    .effects
                    .iter()
                    .filter(|effect| effect.inline && effect.abi == nir::effects::Abi::Direct)
                    .map(|effect| effect.declaration)
                    .collect();
                let snapshot_preseed = (self.phase_checked && !self.checked_declarations.is_empty())
                    .then(|| staged::OwnedSnapshotPreseed {
                        declarations: self.checked_declarations.clone(),
                        implementations: self.checked_implementations.clone(),
                        runtime_ids: self.checked_runtime_ids.clone(),
                        primitives: self.checked_primitives.clone(),
                        structural: self.checked_structural,
                    });
                let builder = Builder {
                    expansion: Some(expansion),
                    quote_cursor: package.quote_identity_cursor,
                    inline_effects,
                    active_staged_inlines: BTreeSet::new(),
                    quote_sources: package.expansion_sources.as_slice().to_vec(),
                    retain_templates: false,
                    package,
                    indexes: std::sync::Arc::clone(&self.indexes),
                    world,
                    value_scope,
                    queue: VecDeque::new(),
                    functions: BTreeSet::new(),
                    staged_functions: BTreeMap::new(),
                    generated_functions: BTreeMap::new(),
                    recursive_factories: BTreeMap::new(),
                    invocation_snapshot: None,
                    staged_memo: staged::StagedMemoCache::default(),
                    snapshot_preseed,
                    types: BTreeSet::new(),
                    staging_views: HashMap::new(),
                    interfaces: BTreeMap::new(),
                    associated_demands: BTreeSet::new(),
                    output: vec![],
                    fuel: input_fuel,
                    budget: construction_budget,
                    instances: Some(Vec::new()),
                    runtime_bindings,
                    runtime_domains: BTreeMap::new(),
                    global_runtime_deliveries: BTreeMap::new(),
                    nominals: vec![],
                    interface_contracts: vec![],
                    dyn_interfaces: vec![],
                    dyn_vtables: vec![],
                    effect_contracts: vec![],
                    effect_instances: BTreeSet::new(),
                    statics: vec![],
                    static_declarations: BTreeSet::new(),
                    frozen_methods: vec![],
                    callable_identities: vec![],
                    type_cores: nir::TypeInterner::default(),
                    expression_owner: None,
                    active_caller_env: None,
                    active_closure_scopes: Vec::new(),
                };
                (builder, roots, types, true, None)
            }
        };

        for ty in new_types {
            let ty = builder.normalized_type(ty)?;
            builder.queue.push_back(Task::Type(ty));
        }
        for root in new_roots {
            builder.tick(0)?;
            for argument in root.arguments.iter() {
                crate::associated::charge_projection_copy(argument, &mut builder.fuel)
                    .map_err(|_| "dispatch root argument type budget exhausted".to_owned())?;
            }
            builder
                .queue
                .push_back(Task::Function(root.declaration, root.arguments.to_vec()));
        }
        if is_cold {
            for (&id, expr) in &package.global_runtime_deliveries {
                builder.tick(0)?;
                let mut remaining = u64::try_from(builder.fuel).unwrap_or(u64::MAX);
                nir::copy_budget::charge_expression(expr, &mut remaining).map_err(|reason| {
                    format!(
                        "global runtime delivery copy budget exhausted: {}",
                        fmt_copy_budget(reason)
                    )
                })?;
                builder.fuel = usize::try_from(remaining).unwrap_or(usize::MAX);
                let mut expr = expr.clone();
                builder.normalize_expression(&mut expr)?;
                builder.expr(&expr, 0, false)?;
                builder.global_runtime_deliveries.insert(id, expr);
            }
            for static_def in &package.statics {
                builder.tick(0)?;
                builder
                    .queue
                    .push_back(Task::Static(static_def.declaration));
            }
        }
        let t_drain = mat_timings.then(std::time::Instant::now);
        drain_queue(&mut builder)?;
        let drain_ms = t_drain.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1e3);
        let t_post = mat_timings.then(std::time::Instant::now);

        let mut publication_fuel = builder.fuel;
        let mut functions = builder.instances.take().unwrap_or_default();
        let source_world_pre = builder.world.scope();
        let source_pkg_pre = source_world_pre
            .published_snapshot()
            .map_or(package, |snapshot| snapshot.package().as_ref());
        let prev_fn_len = prev_counts.map_or(0, |c| c.1);
        let prev_static_len = prev_counts.map_or(0, |c| c.4);
        if prev_fn_len < functions.len() || prev_static_len < builder.statics.len() {
            resolve_needs_drop_queries_slice(
                &mut functions[prev_fn_len..],
                &mut builder.statics[prev_static_len..],
                &builder.nominals,
                source_pkg_pre,
                &mut publication_fuel,
            )?;
        }
        let templates = captured_templates::storage(
            &functions,
            &builder.frozen_methods,
            builder.world.scope().declaration_source().package(),
            &builder.output,
            &mut builder.type_cores,
            &mut publication_fuel,
        )?;
        // Clone dispatch before pruning non-demanded methods so the retained
        // Builder dispatch table keeps all slot indices and specialized methods
        // available for subsequent incremental extension rounds.
        let mut dispatch = builder.output.clone();
        publication::retain_demanded_methods(
            &functions,
            &templates,
            &builder.callable_identities,
            &mut dispatch,
            &mut publication_fuel,
        )?;
        publication_fuel = publication_fuel
            .checked_sub(roots.len())
            .ok_or("IIR root copy budget exhausted")?;
        let normal_forms =
            publication::copy_normal_forms(&package.normal_forms, &mut publication_fuel)?;
        let source_world = builder.world.scope();
        let source_pkg = source_world
            .published_snapshot()
            .map_or(package, |snapshot| snapshot.package().as_ref());
        let source_volatile = &source_pkg.volatile_storage;
        publication_fuel = publication_fuel
            .checked_sub(source_volatile.entry_count())
            .ok_or("IIR volatile storage copy budget exhausted")?;
        let source_match_plans = &source_pkg.match_plans;
        publication_fuel = publication_fuel
            .checked_sub(source_match_plans.entry_count())
            .ok_or("IIR match plans copy budget exhausted")?;
        publication_fuel = publication_fuel
            .checked_sub(builder.statics.len())
            .ok_or("IIR static copy budget exhausted")?;
        for static_def in &builder.statics {
            nir::copy_budget::charge_type_substitution(
                &static_def.ty,
                &[],
                &[],
                &mut publication_fuel,
            )
            .map_err(|reason| {
                format!(
                    "IIR static type copy budget exhausted: {}",
                    fmt_copy_budget(reason)
                )
            })?;
            if let Some(init) = &static_def.initializer {
                let mut remaining = u64::try_from(publication_fuel).unwrap_or(u64::MAX);
                nir::copy_budget::charge_expression(init, &mut remaining).map_err(|reason| {
                    format!(
                        "IIR static initializer copy budget exhausted: {}",
                        fmt_copy_budget(reason)
                    )
                })?;
                publication_fuel = usize::try_from(remaining).unwrap_or(usize::MAX);
            }
        }
        let output = iir::Package {
            target: package.target,
            expansion_sources: builder.quote_sources.clone(),
            effect_contracts: builder.effect_contracts.clone(),
            roots: roots.to_vec(),
            functions: functions.clone(),
            templates,
            dispatch,
            runtime_bindings: builder.runtime_bindings.clone(),
            runtime_domains: builder.runtime_domains.clone(),
            global_runtime_deliveries: builder.global_runtime_deliveries.clone(),
            volatile_storage: source_volatile.clone(),
            match_plans: source_match_plans.clone(),
            nominals: builder.nominals.clone(),
            interfaces: builder.interface_contracts.clone(),
            dyn_interfaces: builder.dyn_interfaces.clone(),
            dyn_vtables: builder.dyn_vtables.clone(),
            normal_forms,
            callable_identities: builder.callable_identities.clone(),
            statics: builder.statics.clone(),
            layout_alignments: package.layout_alignments.clone(),
        };
        let current_counts = (
            output.roots.len(),
            output.functions.len(),
            output.nominals.len(),
            output.dispatch.len(),
            output.statics.len(),
            output.interfaces.len(),
            output.dyn_vtables.len(),
            output.templates.len(),
        );
        if prev_counts != Some(current_counts) {
            validate_materialized_bit_convert_safety(&output, source_pkg, &mut publication_fuel)?;
            output.validate(&mut publication_fuel)?;
        }
        self.incremental = Some(IncrementalIir {
            roots: roots.to_vec(),
            type_roots: types.to_vec(),
            quote_cursor: builder.quote_cursor,
            inline_effects: builder.inline_effects,
            quote_sources: builder.quote_sources,
            world: builder.world,
            value_scope: builder.value_scope,
            functions: builder.functions,
            staged_functions: builder.staged_functions,
            generated_functions: builder.generated_functions,
            recursive_factories: builder.recursive_factories,
            invocation_snapshot: builder.invocation_snapshot,
            staged_memo: builder.staged_memo,
            types: builder.types,
            staging_views: builder.staging_views,
            interfaces: builder.interfaces,
            associated_demands: builder.associated_demands,
            output: builder.output,
            instances: functions,
            runtime_bindings: builder.runtime_bindings,
            runtime_domains: builder.runtime_domains,
            global_runtime_deliveries: builder.global_runtime_deliveries,
            nominals: builder.nominals,
            interface_contracts: builder.interface_contracts,
            dyn_interfaces: builder.dyn_interfaces,
            dyn_vtables: builder.dyn_vtables,
            effect_contracts: builder.effect_contracts,
            effect_instances: builder.effect_instances,
            statics: builder.statics,
            static_declarations: builder.static_declarations,
            frozen_methods: builder.frozen_methods,
            callable_identities: builder.callable_identities,
            type_cores: builder.type_cores,
            validated_counts: current_counts,
        });
        if let Some(t_start) = t_extend_start {
            let total_ms = t_start.elapsed().as_secs_f64() * 1e3;
            let post_ms = t_post.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1e3);
            eprintln!(
                "[mat:extend] cold={is_cold} total={total_ms:.1}ms phase={phase_ms:.1}ms drain={drain_ms:.1}ms post={post_ms:.1}ms fns={} (+{})",
                output.functions.len(),
                output.functions.len().saturating_sub(prev_fn_len),
            );
            staged::MAT_STATS.dump_and_reset(if is_cold { "cold" } else { "incr" });
        }
        budget.steps = publication_fuel;
        Ok(output)
    }
}

impl std::fmt::Display for InstantiationSession<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(instantiation-session (phase {}) (source {}))",
            if self.phase_checked {
                "checked"
            } else {
                "pending"
            },
            self.source.package()
        )
    }
}

enum Roots<'a> {
    All,
    AllIncremental {
        verified_upstream: &'a BTreeSet<u64>,
        seed: Option<&'a CachedUpstreamDispatch>,
        record_upstream: &'a BTreeSet<u64>,
        recorded: &'a mut Option<CachedUpstreamDispatch>,
        allow_partial_upstream: bool,
    },
    AllWithMethods(&'a [comptime_interpretor::TraitMethodIdentity]),
    Annotations(&'a mut n::Function),
    Dispatch(&'a [iir::InstanceKey]),
    Invocation(&'a [iir::InstanceKey]),
    Iir(&'a [iir::InstanceKey]),
    Method(&'a n::Expr, &'a mut Option<n::MethodInstance>),
    QuoteMethod(&'a n::Expr, &'a mut Option<n::MethodInstance>),
}

// The immutable type arena belongs to the entire materialization, including
// the storage pass that runs after dependency discovery. Analysis-only callers
// discard this private result; no active inference state is retained here.
struct BuildResult {
    published_source: Option<DeclarationSnapshot>,
    dispatch: Vec<n::DispatchInstance>,
    functions: Vec<iir::FunctionInstance>,
    nominals: Vec<iir::NominalInstance>,
    interfaces: Vec<iir::InterfaceContract>,
    dyn_interfaces: Vec<iir::DynInterface>,
    dyn_vtables: Vec<iir::DynVtable>,
    remaining: usize,
    expansion_sources: Vec<n::ExpansionSource>,
    effect_contracts: Vec<iir::effects::Contract>,
    statics: Vec<n::Static>,
    frozen_methods: Vec<n::Expr>,
    callable_identities: Vec<iir::CallableIdentity>,
    runtime_domains: BTreeMap<nir::RuntimeId, Term>,
    global_runtime_deliveries: BTreeMap<nir::RuntimeId, n::Expr>,
    type_cores: nir::TypeInterner,
}

struct DispatchContext<'a> {
    types: &'a Context,
    assumptions: &'a [n::TraitRequirement],
    value_parameters: &'a [(Id, Term)],
}

fn build(
    source: DeclarationSource<'_>,
    budget: Budget,
    roots: Roots<'_>,
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    type_roots: &[nir::Term],
    context: Option<DispatchContext<'_>>,
    expansion: Option<&dyn Expansion>,
) -> Result<BuildResult, String> {
    let mut remaining = budget.steps;
    build_metered(
        source,
        budget,
        &mut remaining,
        roots,
        runtime_bindings,
        type_roots,
        context,
        expansion,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_metered(
    source: DeclarationSource<'_>,
    budget: Budget,
    remaining_fuel: &mut usize,
    roots: Roots<'_>,
    runtime_bindings: BTreeSet<nir::RuntimeId>,
    type_roots: &[nir::Term],
    context: Option<DispatchContext<'_>>,
    expansion: Option<&dyn Expansion>,
) -> Result<BuildResult, String> {
    let package = source.package();
    let body_free_selection = matches!(roots, Roots::QuoteMethod(..));
    // NIR interpretation retains all unconditional concrete implementations.
    // Their parent/capability worlds must remain closed even when only a few
    // function bodies are reachable. IIR instead owns its reachable world.
    let retain_concrete_world = matches!(
        roots,
        Roots::AllWithMethods(_) | Roots::Dispatch(_) | Roots::Invocation(_)
    );
    let mut construction_budget = Budget {
        steps: *remaining_fuel,
        ..budget
    };
    let world_res = source.world(
        &mut construction_budget,
        context.as_ref().map(|c| (c.types, c.assumptions)),
    );
    *remaining_fuel = construction_budget.steps;
    let world = world_res?;
    let mut input_fuel = *remaining_fuel;
    let mut runtime_bindings = runtime_bindings;
    let before_runtime_bindings = runtime_bindings.len();
    runtime_bindings.extend(package.runtime_domains.keys().copied());
    let added_runtime_bindings = runtime_bindings
        .len()
        .saturating_sub(before_runtime_bindings);
    if added_runtime_bindings > 0 {
        match input_fuel.checked_sub(added_runtime_bindings) {
            Some(next) => {
                input_fuel = next;
                *remaining_fuel = input_fuel;
            }
            None => {
                *remaining_fuel = 0;
                return Err("materialization runtime binding budget exhausted".into());
            }
        }
    }
    let value_scope_res = input_admission::ValueScope::new(
        context.as_ref().map_or(&[], |c| c.value_parameters),
        &mut input_fuel,
    );
    *remaining_fuel = input_fuel;
    let value_scope = value_scope_res?;
    let inline_effects = if matches!(roots, Roots::Iir(_)) {
        match input_fuel.checked_sub(
            package
                .effects
                .len()
                .saturating_add(package.expansion_sources.len()),
        ) {
            Some(next) => {
                input_fuel = next;
                *remaining_fuel = input_fuel;
            }
            None => {
                *remaining_fuel = 0;
                return Err("materialized inline effect index budget exhausted".into());
            }
        }
        package
            .effects
            .iter()
            .filter(|effect| effect.inline && effect.abi == nir::effects::Abi::Direct)
            .map(|effect| effect.declaration)
            .collect()
    } else {
        BTreeSet::new()
    };
    let mut builder = Builder {
        expansion,
        inline_effects,
        active_staged_inlines: BTreeSet::new(),
        quote_cursor: package.quote_identity_cursor,
        quote_sources: if matches!(roots, Roots::Iir(_)) {
            package.expansion_sources.as_slice().to_vec()
        } else {
            Vec::new()
        },
        retain_templates: matches!(
            roots,
            Roots::All
                | Roots::AllIncremental { .. }
                | Roots::AllWithMethods(_)
                | Roots::Invocation(_)
        ),
        package,
        indexes: std::sync::Arc::new(MaterializationIndexes::build(package)),
        world,
        value_scope,
        queue: VecDeque::new(),
        functions: BTreeSet::new(),
        staged_functions: BTreeMap::new(),
        generated_functions: BTreeMap::new(),
        recursive_factories: BTreeMap::new(),
        invocation_snapshot: None,
        staged_memo: staged::StagedMemoCache::default(),
        snapshot_preseed: None,
        types: BTreeSet::new(),
        staging_views: HashMap::new(),
        interfaces: BTreeMap::new(),
        associated_demands: BTreeSet::new(),
        output: vec![],
        fuel: input_fuel,
        budget,
        instances: matches!(roots, Roots::Iir(_)).then(Vec::new),
        runtime_bindings,
        runtime_domains: BTreeMap::new(),
        global_runtime_deliveries: BTreeMap::new(),
        nominals: vec![],
        interface_contracts: vec![],
        dyn_interfaces: vec![],
        dyn_vtables: vec![],
        effect_contracts: vec![],
        effect_instances: BTreeSet::new(),
        statics: vec![],
        static_declarations: BTreeSet::new(),
        frozen_methods: vec![],
        callable_identities: vec![],
        type_cores: nir::TypeInterner::default(),
        expression_owner: None,
        active_caller_env: None,
        active_closure_scopes: Vec::new(),
    };
    let build_outcome = (|| -> Result<(), String> {
        for ty in type_roots {
            let ty = builder.normalized_type(ty)?;
            builder.queue.push_back(Task::Type(ty));
        }
        if let Roots::Annotations(function) = roots {
            function.signature = builder.staging_type_view(&function.signature)?;
            for env in &mut function.interface.env_parameters {
                env.ty = builder.staging_type_view(&env.ty)?;
            }
            for expression in std::iter::once(&mut function.body)
                .chain(
                    function
                        .interface
                        .defaults
                        .iter_mut()
                        .map(|(_, value)| value),
                )
                .chain(&mut function.interface.preconditions)
                .chain(&mut function.interface.postconditions)
            {
                expression.rewrite_with(&mut StagingAnnotationRewriter(|ty: &Term| {
                    builder.staging_type_view(ty)
                }))?;
            }
        } else if let Roots::Dispatch(roots) | Roots::Invocation(roots) | Roots::Iir(roots) = roots {
            for root in roots {
                builder.tick(0)?;
                for argument in root.arguments.iter() {
                    crate::associated::charge_projection_copy(argument, &mut builder.fuel)
                        .map_err(|_| "dispatch root argument type budget exhausted".to_owned())?;
                }
                builder
                    .queue
                    .push_back(Task::Function(root.declaration, root.arguments.to_vec()));
            }
        } else if let Roots::Method(callee, selected) | Roots::QuoteMethod(callee, selected) = roots {
            let K::TraitMethod {
                interface,
                interface_arguments,
                subject,
                member,
                method_arguments,
            } = &callee.kind
            else {
                return Err("method selection requires a trait method expression".into());
            };
            let slot = builder.interface(
                n::InterfaceInstance {
                    declaration: *interface,
                    arguments: interface_arguments.clone(),
                },
                subject.clone(),
            )?;
            let instance = builder.output[slot].interface_instance();
            let subject = builder.output[slot].subject.clone();
            let method =
                builder.specialize_method(slot, &instance, &subject, *member, method_arguments)?;
            if !body_free_selection {
                builder
                    .queue
                    .push_back(Task::Function(method.body, method.arguments.clone()));
            }
            *selected = Some(method);
        } else if matches!(roots, Roots::All | Roots::AllIncremental { .. }) {
            let empty = BTreeSet::new();
            let mut unused_recorded = None;
            let (verified_upstream, seed, record_upstream, recorded, allow_partial_upstream) =
                match roots {
                    Roots::All => (&empty, None, &empty, &mut unused_recorded, false),
                    Roots::AllIncremental {
                        verified_upstream,
                        seed,
                        record_upstream,
                        recorded,
                        allow_partial_upstream,
                    } => (
                        verified_upstream,
                        seed,
                        record_upstream,
                        recorded,
                        allow_partial_upstream,
                    ),
                    _ => unreachable!(),
                };
            run_package_grouped_dispatch_all(
                &mut builder,
                package,
                verified_upstream,
                seed,
                record_upstream,
                recorded,
                allow_partial_upstream,
            )?;
        } else {
            if let Roots::AllWithMethods(methods) = roots {
                for method in methods {
                    builder.tick(0)?;
                    for term in std::iter::once(&method.subject)
                        .chain(&method.interface.arguments)
                        .chain(&method.method_arguments)
                    {
                        crate::associated::charge_projection_copy(term, &mut builder.fuel)?;
                    }
                    let slot = builder.interface(method.interface.clone(), method.subject.clone())?;
                    let interface = builder.output[slot].interface_instance();
                    let subject = builder.output[slot].subject.clone();
                    let selected = builder.specialize_method(
                        slot,
                        &interface,
                        &subject,
                        method.member,
                        &method.method_arguments,
                    )?;
                    builder
                        .queue
                        .push_back(Task::Function(selected.body, selected.arguments));
                }
            }
            for function in &package.functions {
                if function.type_parameters.is_empty() && function.requirements.is_empty() {
                    builder
                        .queue
                        .push_back(Task::Function(function.declaration, vec![]));
                }
            }
        }
        if retain_concrete_world {
            for implementation in &package.implementations {
                builder.tick(0)?;
                if package.is_named_implementation(implementation.declaration) {
                    continue;
                }
                if let Some(interface) = implementation.interface {
                    if implementation.type_parameters.is_empty()
                        && implementation.requirements.is_empty()
                    {
                        for term in std::iter::once(&implementation.subject)
                            .chain(&implementation.interface_arguments)
                        {
                            crate::associated::charge_projection_copy(term, &mut builder.fuel)?;
                        }
                        builder.queue.push_back(Task::Interface(
                            n::InterfaceInstance {
                                declaration: interface,
                                arguments: implementation.interface_arguments.clone(),
                            },
                            implementation.subject.clone(),
                        ));
                    }
                }
            }
        }
        if builder.instances.is_some() {
            for (&id, expr) in &package.global_runtime_deliveries {
                builder.tick(0)?;
                let mut remaining = u64::try_from(builder.fuel).unwrap_or(u64::MAX);
                nir::copy_budget::charge_expression(expr, &mut remaining).map_err(|reason| {
                    format!(
                        "global runtime delivery copy budget exhausted: {}",
                        fmt_copy_budget(reason)
                    )
                })?;
                builder.fuel = usize::try_from(remaining).unwrap_or(usize::MAX);
                let mut expr = expr.clone();
                builder.normalize_expression(&mut expr)?;
                builder.expr(&expr, 0, false)?;
                builder.global_runtime_deliveries.insert(id, expr);
            }
            for static_def in &package.statics {
                builder.tick(0)?;
                builder
                    .queue
                    .push_back(Task::Static(static_def.declaration));
            }
        }
        drain_queue(&mut builder)
    })();
    *remaining_fuel = builder.fuel;
    build_outcome?;
    Ok(BuildResult {
        published_source: builder.world.scope().published_snapshot().cloned(),
        dispatch: builder.output,
        functions: builder.instances.unwrap_or_default(),
        nominals: builder.nominals,
        interfaces: builder.interface_contracts,
        dyn_interfaces: builder.dyn_interfaces,
        dyn_vtables: builder.dyn_vtables,
        remaining: builder.fuel,
        expansion_sources: builder.quote_sources,
        effect_contracts: builder.effect_contracts,
        statics: builder.statics,
        frozen_methods: builder.frozen_methods,
        callable_identities: builder.callable_identities,
        runtime_domains: builder.runtime_domains,
        global_runtime_deliveries: builder.global_runtime_deliveries,
        type_cores: builder.type_cores,
    })
}

fn collect_dispatch_package_order(package: &n::Package) -> Vec<u64> {
    const GENERATED_PACKAGE: u64 = u64::MAX - 1;
    let mut min_local: BTreeMap<u64, u32> = BTreeMap::new();
    let mut has_generated = false;
    let mut observe = |decl: nir::DeclarationId| {
        if decl.package == GENERATED_PACKAGE {
            has_generated = true;
        } else {
            min_local
                .entry(decl.package)
                .and_modify(|min| *min = (*min).min(decl.local))
                .or_insert(decl.local);
        }
    };
    for function in &package.functions {
        if function.type_parameters.is_empty() && function.requirements.is_empty() {
            observe(function.declaration);
        }
    }
    for implementation in &package.implementations {
        if !package.is_named_implementation(implementation.declaration)
            && implementation.interface.is_some()
            && implementation.type_parameters.is_empty()
            && implementation.requirements.is_empty()
        {
            observe(implementation.declaration);
        }
    }
    let mut ordered: Vec<(u32, u64)> = min_local
        .into_iter()
        .map(|(pkg, local)| (local, pkg))
        .collect();
    ordered.sort_unstable();
    let mut result: Vec<u64> = ordered.into_iter().map(|(_, pkg)| pkg).collect();
    if has_generated {
        result.push(GENERATED_PACKAGE);
    }
    result
}

fn run_package_grouped_dispatch_all(
    builder: &mut Builder<'_, '_>,
    package: &n::Package,
    verified_upstream: &BTreeSet<u64>,
    seed: Option<&CachedUpstreamDispatch>,
    record_upstream: &BTreeSet<u64>,
    recorded: &mut Option<CachedUpstreamDispatch>,
    allow_partial_upstream: bool,
) -> Result<(), String> {
    let package_order = collect_dispatch_package_order(package);
    let active_seed = seed.filter(|s| {
        if s.packages.is_empty() || !s.packages.iter().all(|pkg| verified_upstream.contains(pkg)) {
            return false;
        }
        if allow_partial_upstream {
            true
        } else {
            s.packages.len() <= package_order.len()
                && package_order[..s.packages.len()] == s.packages[..]
        }
    });
    let mut seeded_pkgs: BTreeSet<u64> = BTreeSet::new();
    let start_index = if let Some(seed) = active_seed {
        builder.output = seed.instances.clone();
        for (slot, instance) in builder.output.iter().enumerate() {
            let key = OrderedInterfaceSubject::new(
                instance.interface_instance(),
                instance.subject.clone(),
            );
            builder.interfaces.insert(key, slot);
            for (member, _) in &instance.associated {
                builder.associated_demands.insert((slot, *member));
            }
            for (member, _) in &instance.associated_initializers {
                builder.associated_demands.insert((slot, *member));
            }
        }
        seeded_pkgs = seed.packages.iter().copied().collect();
        for function in &package.functions {
            if seeded_pkgs.contains(&function.declaration.package)
                && function.type_parameters.is_empty()
                && function.requirements.is_empty()
            {
                builder
                    .functions
                    .insert(OrderedFunctionKey::new(function.declaration, &[]));
            }
        }
        if allow_partial_upstream {
            0
        } else {
            seed.packages.len()
        }
    } else {
        0
    };
    let record_prefix_len = if allow_partial_upstream {
        0
    } else {
        package_order
            .iter()
            .take_while(|pkg| record_upstream.contains(pkg))
            .count()
    };
    if record_prefix_len > 0 && start_index >= record_prefix_len {
        *recorded = Some(CachedUpstreamDispatch {
            packages: package_order[..record_prefix_len].to_vec(),
            instances: builder.output.clone(),
        });
    }
    let mut fns_by_pkg: BTreeMap<u64, Vec<nir::DeclarationId>> = BTreeMap::new();
    for function in &package.functions {
        if function.type_parameters.is_empty() && function.requirements.is_empty() {
            fns_by_pkg
                .entry(function.declaration.package)
                .or_default()
                .push(function.declaration);
        }
    }
    let mut impls_by_pkg: BTreeMap<u64, Vec<&n::Implementation>> = BTreeMap::new();
    for implementation in &package.implementations {
        if !package.is_named_implementation(implementation.declaration)
            && implementation.interface.is_some()
            && implementation.type_parameters.is_empty()
            && implementation.requirements.is_empty()
        {
            impls_by_pkg
                .entry(implementation.declaration.package)
                .or_default()
                .push(implementation);
        }
    }
    for (idx, &pkg_id) in package_order.iter().enumerate().skip(start_index) {
        if allow_partial_upstream && seeded_pkgs.contains(&pkg_id) {
            continue;
        }
        if let Some(decls) = fns_by_pkg.get(&pkg_id) {
            for &decl in decls {
                builder.queue.push_back(Task::Function(decl, vec![]));
            }
        }
        if let Some(impls) = impls_by_pkg.get(&pkg_id) {
            for implementation in impls {
                builder.tick(0)?;
                let interface = implementation
                    .interface
                    .expect("filtered concrete trait implementation");
                for term in std::iter::once(&implementation.subject)
                    .chain(&implementation.interface_arguments)
                {
                    crate::associated::charge_projection_copy(term, &mut builder.fuel)?;
                }
                builder.queue.push_back(Task::Interface(
                    n::InterfaceInstance {
                        declaration: interface,
                        arguments: implementation.interface_arguments.clone(),
                    },
                    implementation.subject.clone(),
                ));
            }
        }
        drain_queue(builder)?;
        if record_prefix_len > 0 && idx + 1 == record_prefix_len {
            *recorded = Some(CachedUpstreamDispatch {
                packages: package_order[..record_prefix_len].to_vec(),
                instances: builder.output.clone(),
            });
        }
    }
    Ok(())
}

fn drain_queue(builder: &mut Builder<'_, '_>) -> Result<(), String> {
    while let Some(task) = builder.queue.pop_front() {
        builder.tick(0)?;
        match task {
            Task::Function(id, arguments) => builder.function(id, arguments)?,
            Task::Interface(interface, subject) => {
                // A premise can discharge the type obligation, but it cannot
                // grant scope or representation evidence to its value inputs.
                let capability = builder.normalized_capability(&n::TraitRequirement {
                    interface: interface.declaration,
                    interface_arguments: interface.arguments,
                    subject,
                })?;
                // A given obligation has no executable dispatch identity.
                // Method/value demands still call interface() directly.
                let world = builder.world.capabilities();
                let given = query_budget::run(&mut builder.fuel, builder.budget, |budget| {
                    world.given_metered(&capability, budget)
                })?
                .is_some();
                if !given {
                    builder.interface(capability.interface_instance(), capability.subject)?;
                }
            }
            Task::Type(ty) => builder.ty(ty)?,
            Task::Static(id) => builder.static_def(id)?,
        }
    }
    Ok(())
}

impl Builder<'_, '_> {
    fn tick(&mut self, depth: usize) -> Result<(), String> {
        if depth >= self.budget.max_depth.min(128) || self.fuel == 0 {
            return Err("dispatch materialization budget exhausted".into());
        }
        self.fuel -= 1;
        Ok(())
    }

    fn input_binders(&self, parameters: &[Id]) -> Vec<nir::DeclarationParameter> {
        self.world.input_binders(parameters)
    }

    fn function(&mut self, id: Id, arguments: Vec<Term>) -> Result<(), String> {
        // Dispatch-only traversal can encounter ever-growing generic recursion
        // even when argument types do not occur in the function signature.
        // Bound terms before hashing/cloning instance keys or substituting them.
        for argument in &arguments {
            crate::associated::charge_projection_copy(argument, &mut self.fuel)
                .map_err(|_| "dispatch instance argument type budget exhausted".to_owned())?;
        }
        if let Some(identity) = self.world.runtime_function_identity(id) {
            if self.instances.is_some() {
                let names = PackageSurfaceNames(self.package);
                return Err(format!(
                    "runtime function identity `{}` (signature `{}`) has no executable definition for IIR",
                    nir::surface_fmt::fmt_decl(id, &names),
                    nir::surface_fmt::fmt_term(&identity.signature, &names),
                ));
            }
            let domains = self
                .world
                .input_domains(&identity.type_parameters, &mut self.fuel)?;
            let substitution = nir::DeclarationSubstitution::bounded(
                &identity.type_parameters,
                &domains,
                &arguments,
                &[],
                &mut self.fuel,
            )
            .map_err(|e| e.to_string())?;
            self.callable_formation(identity.into(), &substitution)?;
            let signature = substitution
                .instantiate_bounded(&identity.signature, &mut self.fuel)
                .map_err(|e| e.to_string())?;
            self.queue.push_back(Task::Type(signature));
            return Ok(());
        }
        let function_key = OrderedFunctionKey::new(id, &arguments);
        if !self.functions.insert(function_key.clone()) {
            return Ok(());
        }
        if self.instances.is_none() {
            let function = self
                .world
                .function_declaration(id)
                .ok_or("missing dispatch function")?;
            return self.dispatch_function(function, &arguments);
        }
        let f = self
            .world
            .function_declaration(id)
            .or_else(|| self.generated_functions.get(&id))
            .ok_or("missing dispatch function")?;
        if f.phase == n::FunctionPhase::NormalForm {
            return Err(
                "normal-form heads are type identities, not executable IIR functions".into(),
            );
        }
        if self.package.safety_contracts.is_spec(id) {
            // Specification-only `spec fn` bodies are erased at zero cost and
            // never enter executable IIR.
            return Ok(());
        }
        for argument in &arguments {
            iir::completed_type(argument, &self.runtime_bindings, &mut self.fuel)?;
            self.queue.push_back(Task::Type(argument.clone()));
        }
        // Already-staged functions only need a bounded copy; ordinary templates
        // own their complete expansion preflight inside declaration substitution.
        let mut function = if let Some(staged) = self.staged_functions.get(&function_key) {
            nir::copy_budget::charge_function_substitution(staged, &[], &[], &mut self.fuel)
                .map_err(|reason| {
                    format!(
                        "dispatch template copy budget exhausted: {}",
                        fmt_copy_budget(reason)
                    )
                })?;
            staged.clone()
        } else {
            if f.phase == n::FunctionPhase::Runtime
                && matches!(f.signature.callable_signature(),Term::Function {parameters,..} if parameters.iter().any(|p|p.sort!=nir::Sort::Runtime))
            {
                return Err("staged runtime function requires a specialized direct call".into());
            }
            self.world
                .instantiate_function(f, &arguments, &mut self.fuel)?
        };
        if function.phase == n::FunctionPhase::Runtime {
            let implicit = nir::program::implicit_runtime_env_parameters(
                &self.package.runtime_domains,
                &self.package.global_runtime_deliveries,
                &arguments,
                &function.interface.env_parameters,
            )?;
            function.interface.env_parameters.extend(implicit);
        }
        if function.phase == n::FunctionPhase::Comptime
            && matches!(function.signature.callable_signature(), Term::Function { parameters, .. }
                if parameters.iter().any(|parameter| parameter.sort != nir::Sort::Runtime))
        {
            return Err(format!(
                "comptime function `{}` requires invocation input staging before IIR materialization",
                function.name
            ));
        }
        function.signature = self.normalized_type(&function.signature)?;
        iir::completed_type(&function.signature, &self.runtime_bindings, &mut self.fuel)?;
        self.queue.push_back(Task::Type(function.signature.clone()));
        for env in &mut function.env_parameters {
            env.ty = self.normalized_type(&env.ty)?;
            iir::completed_type(&env.ty, &self.runtime_bindings, &mut self.fuel)?;
            self.queue.push_back(Task::Type(env.ty.clone()));
        }
        for requirement in &mut function.requirements {
            *requirement = self.normalized_predicate(requirement, 0)?;
            self.tick(0)?;
            if !matches!(
                self.prove_requirement(requirement)?,
                crate::ptc::Outcome::Entailed(_)
            ) {
                let names = PackageSurfaceNames(self.package);
                return Err(format!(
                    "IIR function type requirement is not established: {}",
                    nir::surface_fmt::fmt_predicate(requirement, &names)
                ));
            }
        }
        for capability in &mut function.capabilities {
            *capability = self.normalized_capability(capability)?;
        }
        for capability in &function.capabilities {
            self.queue.push_back(Task::Interface(
                capability.interface_instance(),
                capability.subject.clone(),
            ));
        }
        iir::staging::forward_closed_locals_with_layouts(
            self.world.scope().declaration_source().package(),
            &mut function,
            &mut self.fuel,
        )?;
        let saved_caller_env = self.active_caller_env.take();
        let saved_closure_scopes = std::mem::take(&mut self.active_closure_scopes);
        self.active_caller_env = Some((function.interface.env_parameters.clone(), BTreeMap::new()));
        for expression in function.runtime_deliveries.values_mut() {
            self.normalize_owned_expression(id.package, expression)?;
        }
        self.active_caller_env = Some((
            function.interface.env_parameters.clone(),
            function.runtime_deliveries.clone(),
        ));
        self.normalize_owned_expression(id.package, &mut function.body)?;
        for expression in function
            .interface
            .preconditions
            .iter_mut()
            .chain(&mut function.interface.postconditions)
            .chain(
                function
                    .interface
                    .defaults
                    .iter_mut()
                    .map(|(_, expression)| expression),
            )
        {
            self.normalize_owned_expression(id.package, expression)?;
        }
        if function.phase == n::FunctionPhase::Runtime {
            let caller_envs = &function.interface.env_parameters;
            let caller_deliveries = &function.runtime_deliveries;
            self.deliver_missing_call_env_arguments(
                &mut function.body,
                caller_envs,
                caller_deliveries,
                None,
            )?;
            for expression in function
                .interface
                .preconditions
                .iter_mut()
                .chain(&mut function.interface.postconditions)
                .chain(
                    function
                        .interface
                        .defaults
                        .iter_mut()
                        .map(|(_, expression)| expression),
                )
            {
                self.deliver_missing_call_env_arguments(
                    expression,
                    caller_envs,
                    caller_deliveries,
                    None,
                )?;
            }
            let deliveries_snapshot = caller_deliveries.clone();
            for expression in function.runtime_deliveries.values_mut() {
                self.deliver_missing_call_env_arguments(
                    expression,
                    caller_envs,
                    &deliveries_snapshot,
                    None,
                )?;
            }
        }
        self.active_closure_scopes = saved_closure_scopes;
        self.active_caller_env = saved_caller_env;
        function.type_parameters.clear();
        // Interface and body predicates may substitute the same staged
        // input expression. Each predicate executes at a distinct boundary,
        // even when those copies retain the same original source range.
        for predicate in function
            .interface
            .preconditions
            .iter_mut()
            .chain(&mut function.interface.postconditions)
        {
            nir::error_results::specialize::anchor_expression_copy(
                predicate,
                function.body.source,
                &mut self.quote_sources,
                &mut self.fuel,
            )?;
        }
        for expression in std::iter::once(&mut function.body)
            .chain(&mut function.interface.preconditions)
            .chain(&mut function.interface.postconditions)
            .chain(
                function
                    .interface
                    .defaults
                    .iter_mut()
                    .map(|(_, expression)| expression),
            )
        {
            nir::error_results::specialize::anchor_completed_projections(
                expression,
                &mut self.quote_sources,
                &mut self.fuel,
            )?;
        }
        let comptime = function.phase == n::FunctionPhase::Comptime;
        let separated_params = if !comptime {
            extract_separated_param_pairs(self.package, &function)
        } else {
            Vec::new()
        };
        if !comptime {
            // Zero-cost erasure of specification-only constructs before IIR emission.
            let package = self.package;
            function.interface.outcomes = None;
            function.interface.result_reachability.clear();
            function.interface.preconditions.retain(|e| {
                !nir::program::is_spec_only_predicate_in_package(e, package, &mut 100_000)
                    .unwrap_or(false)
            });
            function.interface.postconditions.retain(|e| {
                !nir::program::is_spec_only_predicate_in_package(e, package, &mut 100_000)
                    .unwrap_or(false)
            });
            erase_spec_artifacts_in_expr(&mut function.body, package, &mut self.fuel)?;
            for (_, default_expr) in &mut function.interface.defaults {
                erase_spec_artifacts_in_expr(default_expr, package, &mut self.fuel)?;
            }
        }
        self.expr(&function.body, 0, comptime)?;
        for expression in function
            .interface
            .preconditions
            .iter()
            .chain(&function.interface.postconditions)
            .chain(function.interface.defaults.iter().map(|(_, e)| e))
        {
            self.expr(expression, 0, comptime)?;
        }
        for expression in function.runtime_deliveries.values() {
            self.expr(expression, 0, false)?;
        }
        let mut instance = iir::FunctionInstance::new(
            iir::InstanceKey {
                declaration: id,
                arguments: arguments.into(),
            },
            function,
        );
        instance.separated_params = separated_params;
        self.instances
            .as_mut()
            .ok_or("missing IIR function collection")?
            .push(instance);
        Ok(())
    }

    fn static_def(&mut self, declaration: Id) -> Result<(), String> {
        if !self.static_declarations.insert(declaration) {
            return Ok(());
        }
        self.tick(0)?;
        let static_def = self
            .indexes
            .static_def(self.package, declaration)
            .ok_or_else(|| {
                let names = PackageSurfaceNames(self.package);
                format!(
                    "missing static declaration {}",
                    nir::surface_fmt::fmt_decl(declaration, &names)
                )
            })?;
        self.fuel = self
            .fuel
            .checked_sub(static_def.name.len().saturating_add(1))
            .ok_or("static declaration copy budget exhausted")?;
        crate::associated::charge_projection_copy(&static_def.ty, &mut self.fuel)
            .map_err(|_| "static declaration type copy budget exhausted".to_owned())?;
        let ty = self.normalized_type(&static_def.ty)?;
        if self.instances.is_some() {
            iir::completed_type(&ty, &self.runtime_bindings, &mut self.fuel)?;
        }
        self.queue.push_back(Task::Type(ty.clone()));
        let initializer = if let Some(init) = &static_def.initializer {
            let mut remaining = u64::try_from(self.fuel).unwrap_or(u64::MAX);
            nir::copy_budget::charge_expression(init, &mut remaining).map_err(|reason| {
                format!(
                    "static initializer copy budget exhausted: {}",
                    fmt_copy_budget(reason)
                )
            })?;
            self.fuel = usize::try_from(remaining).unwrap_or(usize::MAX);
            let mut init = init.clone();
            self.normalize_owned_expression(declaration.package, &mut init)?;
            if self.instances.is_some() {
                if !nir::free_bindings::collect(&init, &mut self.fuel)?.is_empty() {
                    let names = PackageSurfaceNames(self.package);
                    return Err(format!(
                        "static initializer for {} cannot depend on local bindings",
                        nir::surface_fmt::fmt_decl(static_def.declaration, &names)
                    ));
                }
                nir::error_results::specialize::anchor_completed_projections(
                    &mut init,
                    &mut self.quote_sources,
                    &mut self.fuel,
                )?;
            }
            self.expr(&init, 0, false)?;
            Some(init)
        } else {
            None
        };
        if self.instances.is_some() {
            self.statics.push(n::Static {
                declaration: static_def.declaration,
                name: static_def.name.clone(),
                ty,
                initializer,
            });
        }
        Ok(())
    }

    fn interface(
        &mut self,
        mut interface: n::InterfaceInstance,
        mut subject: Term,
    ) -> Result<usize, String> {
        let selected_subject = self.normalized_type(&subject)?;
        if selected_subject != subject {
            self.queue.push_back(Task::Type(subject));
            subject = selected_subject;
        }
        let arguments = self.normalized_interface_arguments(
            interface.declaration,
            &subject,
            &interface.arguments,
        )?;
        for (argument, selected) in interface.arguments.iter_mut().zip(arguments) {
            if selected != *argument {
                self.queue.push_back(Task::Type(argument.clone()));
                *argument = selected;
            }
        }
        let interface_key = OrderedInterfaceSubject::new(interface.clone(), subject.clone());
        if let Some(index) = self.interfaces.get(&interface_key) {
            return Ok(*index);
        }
        let (id, implementation_arguments) =
            query_budget::run(&mut self.fuel, self.budget, |budget| {
                self.world.select_interface(&interface, &subject, budget)
            })?;
        let implementation = self
            .indexes
            .implementation(self.package, id)
            .ok_or("missing selected implementation")?;
        let implementation_substitution = nir::DeclarationSubstitution::bounded(
            &implementation.type_parameters,
            &implementation.parameter_types,
            &implementation_arguments,
            &[],
            &mut self.fuel,
        )
        .map_err(|e| e.to_string())?;
        for capability in &implementation.capabilities {
            let capability = implementation_substitution
                .instantiate_requirement_bounded(capability, &mut self.fuel)
                .map_err(|e| e.to_string())?;
            self.queue.push_back(Task::Interface(
                capability.interface_instance(),
                capability.subject,
            ));
        }
        let contract = self
            .indexes
            .trait_def(self.package, interface.declaration)
            .ok_or("missing dispatch interface")?;
        let parameters = contract.parameters_with_self();
        let parameter_domains = self.world.input_domains(&parameters, &mut self.fuel)?;
        let inputs: Vec<_> = std::iter::once(subject.clone())
            .chain(interface.arguments.iter().cloned())
            .collect();
        let substitution = nir::DeclarationSubstitution::bounded(
            &parameters,
            &parameter_domains,
            &inputs,
            &[],
            &mut self.fuel,
        )
        .map_err(|e| e.to_string())?;
        for requirement in &contract.requirements {
            let requirement = substitution
                .instantiate_predicate_bounded(requirement, &mut self.fuel)
                .map_err(|e| e.to_string())?;
            if !matches!(
                self.prove_requirement(&requirement)?,
                crate::ptc::Outcome::Entailed(_)
            ) {
                return Err(
                    "interface parameter requirement is not established during materialization"
                        .into(),
                );
            }
        }
        for capability in &contract.capabilities {
            let n::TypePredicate::Trait(capability) = substitution
                .instantiate_predicate_bounded(
                    &n::TypePredicate::Trait(capability.clone()),
                    &mut self.fuel,
                )
                .map_err(|e| e.to_string())?
            else {
                unreachable!()
            };
            self.queue.push_back(Task::Interface(
                capability.interface_instance(),
                capability.subject,
            ));
        }
        // Selecting an interface establishes its own contract. Method-local
        // signatures and conditions are dependencies only when that member is
        // demanded; another member may be usable without those conditions.
        if self.instances.is_some() {
            // Unconditional interface signatures remain part of the exported
            // contract even when their bodies are unused. Conditional members
            // are added by specialize_method only when actually demanded.
            let mut methods = Vec::new();
            for template in &contract.methods {
                // Runtime interface retention must not instantiate a different
                // trait phase's signatures or its associated values. A type
                // can implement this phase without a comptime contribution.
                if template.phase != n::TraitPhase::Runtime
                    || template.is_spec
                    || template.signature.is_comptime_callable()
                    || !template.type_parameters.is_empty()
                    || !template.requirements.is_empty()
                    || !template.capabilities.is_empty()
                {
                    continue;
                }
                let mut method = template.clone();
                method.default = None;
                method.signature = method
                    .signature
                    .try_map_types(|ty| substitution.instantiate_bounded(ty, &mut self.fuel))
                    .map_err(|e| e.to_string())?;
                let frames = match template.signature.callable_signature() {
                    Ok(Term::Function { parameters, .. }) => {
                        vec![parameters.iter().map(|p| p.sort).collect()]
                    }
                    _ => vec![],
                };
                method.program = method
                    .program
                    .instantiate_declaration_parameters(
                        &parameters,
                        &parameter_domains,
                        &inputs,
                        &frames,
                        &mut self.fuel,
                    )
                    .map_err(|e| e.to_string())?;
                self.normalize_method_contract(&mut method)?;
                method.program.outcomes = None;
                method.program.result_reachability.clear();
                let package = self.package;
                method.program.preconditions.retain(|e| {
                    !nir::program::is_spec_only_predicate_in_package(e, package, &mut 100_000)
                        .unwrap_or(false)
                });
                method.program.postconditions.retain(|e| {
                    !nir::program::is_spec_only_predicate_in_package(e, package, &mut 100_000)
                        .unwrap_or(false)
                });
                self.queue.push_back(Task::Type(
                    method
                        .signature
                        .ordinary()
                        .map_err(|e| e.to_string())?
                        .clone(),
                ));
                for expression in method
                    .program
                    .preconditions
                    .iter()
                    .chain(&method.program.postconditions)
                {
                    self.expr(expression, 0, method.signature.is_comptime_callable())?;
                }
                methods.push(method);
            }
            self.interface_contracts.push(iir::InterfaceContract {
                interface: interface.clone(),
                subject: subject.clone(),
                methods,
            });
            for argument in &interface.arguments {
                self.queue.push_back(Task::Type(argument.clone()));
            }
            self.queue.push_back(Task::Type(subject.clone()));
        }
        let slot = self.output.len();
        self.output.push(n::DispatchInstance {
            associated_initializers: vec![],
            interface: interface.declaration,
            interface_arguments: interface.arguments.clone(),
            subject: subject.clone(),
            implementation: id,
            arguments: implementation_arguments,
            associated: vec![],
            methods: vec![],
        });
        self.interfaces.insert(interface_key, slot);
        for parent in &contract.parents {
            let arguments = parent
                .arguments
                .iter()
                .map(|ty| substitution.instantiate_bounded(ty, &mut self.fuel))
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?;
            self.queue.push_back(Task::Interface(
                n::InterfaceInstance {
                    declaration: parent.declaration,
                    arguments,
                },
                subject.clone(),
            ));
        }
        Ok(slot)
    }

    fn record_dyn_interface(
        &mut self,
        interface: &n::InterfaceInstance,
    ) -> Result<Option<iir::DynInterface>, String> {
        if let Some(existing) = self
            .dyn_interfaces
            .iter()
            .find(|item| item.interface == *interface)
        {
            return Ok(Some(existing.clone()));
        }
        let Some(contract) = self
            .package
            .traits
            .iter()
            .find(|t| t.declaration == interface.declaration)
            .cloned()
        else {
            return Ok(None);
        };
        let self_param = contract.self_parameter;
        let substitution = if contract.type_parameters.is_empty() {
            None
        } else {
            let parameter_domains = self
                .world
                .input_domains(&contract.type_parameters, &mut self.fuel)?;
            Some(
                nir::DeclarationSubstitution::bounded(
                    &contract.type_parameters,
                    &parameter_domains,
                    &interface.arguments,
                    &[],
                    &mut self.fuel,
                )
                .map_err(|e| e.to_string())?,
            )
        };
        let mut methods = Vec::new();
        for method in &contract.methods {
            if method.phase != n::TraitPhase::Runtime
                || method.is_quote
                || !method.type_parameters.is_empty()
            {
                continue;
            }
            let Ok(raw_sig) = method.signature.ordinary() else {
                continue;
            };
            let Term::Function { parameters, result } = raw_sig.callable_signature() else {
                continue;
            };
            let skip_self_param = parameters.iter().skip(1).any(|p| {
                nir::type_computations::mentions_rigid_bounded(&p.ty, &mut 10_000, |id| {
                    id == self_param
                })
                .unwrap_or(true)
            });
            if skip_self_param {
                continue;
            }
            let mentions_self_result =
                nir::type_computations::mentions_rigid_bounded(result, &mut 10_000, |id| {
                    id == self_param
                })
                .unwrap_or(true);
            let exact_self_result = matches!(
                result.as_ref(),
                Term::Rigid { declaration, sort: nir::Sort::Type } if *declaration == self_param
            );
            if mentions_self_result && !exact_self_result {
                continue;
            }

            let mut inst_params = Vec::with_capacity(parameters.len());
            for (idx, param) in parameters.iter().enumerate() {
                if idx == 0 {
                    inst_params.push(param.clone());
                    continue;
                }
                let ty = if let Some(sub) = &substitution {
                    sub.instantiate_bounded(&param.ty, &mut self.fuel)
                        .map_err(|e| e.to_string())?
                } else {
                    param.ty.clone()
                };
                let ty = self.normalized_type(&ty)?;
                inst_params.push(nir::Parameter {
                    sort: param.sort,
                    ty,
                });
            }
            let inst_result = if exact_self_result {
                Term::TraitObject {
                    interface: interface.declaration,
                    arguments: interface.arguments.clone(),
                }
            } else {
                let res = if let Some(sub) = &substitution {
                    sub.instantiate_bounded(result, &mut self.fuel)
                        .map_err(|e| e.to_string())?
                } else {
                    result.as_ref().clone()
                };
                self.normalized_type(&res)?
            };

            methods.push(iir::DynInterfaceMethod {
                member: method.declaration,
                returns_self: exact_self_result,
                by_reference_receiver: method.by_reference_receiver,
                parameters: inst_params,
                result: inst_result,
            });
        }
        let item = iir::DynInterface {
            interface: interface.clone(),
            methods,
        };
        self.dyn_interfaces.push(item.clone());
        Ok(Some(item))
    }

    fn specialize_method(
        &mut self,
        slot: usize,
        interface: &n::InterfaceInstance,
        subject: &Term,
        member: Id,
        method_arguments: &[Term],
    ) -> Result<n::MethodInstance, String> {
        if let Some(method) = self.output[slot]
            .methods
            .iter()
            .find(|m| m.member == member && m.method_arguments == method_arguments)
        {
            return Ok(method.clone());
        }
        let (method, mut specialized) = self.world.prepare_method(
            &self.output[slot],
            member,
            method_arguments,
            self.instances.is_some(),
            &mut self.fuel,
        )?;
        if self.instances.is_some() {
            self.normalize_method_contract(&mut specialized)?;
        }
        // prepare_method has already instantiated these predicates in the
        // member signature's frame. Do not recheck them in an empty frame.
        for requirement in &specialized.requirements {
            self.formation_requirement(requirement)?;
        }
        for capability in &specialized.capabilities {
            self.queue.push_back(Task::Interface(
                capability.interface_instance(),
                capability.subject.clone(),
            ));
        }
        self.output[slot].methods.push(method.clone());
        let contract_signature = specialized
            .signature
            .ordinary()
            .map_err(|e| e.to_string())?
            .clone();
        self.queue.push_back(Task::Type(contract_signature.clone()));
        if self.instances.is_none() {
            if let Some(body_signature) = self
                .world
                .callable_signature(method.body, &method.arguments, &[], &mut self.fuel)
                .map_err(|e| e.to_string())?
            {
                if body_signature != contract_signature {
                    self.queue.push_back(Task::Type(body_signature));
                }
            }
        }
        if self.instances.is_some() {
            for argument in method_arguments {
                self.queue.push_back(Task::Type(argument.clone()));
            }
            let retained = self
                .interface_contracts
                .iter_mut()
                .find(|c| c.interface == *interface && c.subject == *subject)
                .ok_or("missing retained interface contract")?;
            if !retained
                .methods
                .iter()
                .any(|m| m.declaration == member && m.type_arguments == method_arguments)
            {
                retained.methods.push(specialized.clone());
            }
        }
        specialized.program.outcomes = None;
        specialized.program.result_reachability.clear();
        let package = self.package;
        specialized.program.preconditions.retain(|e| {
            !nir::program::is_spec_only_predicate_in_package(e, package, &mut 100_000)
                .unwrap_or(false)
        });
        specialized.program.postconditions.retain(|e| {
            !nir::program::is_spec_only_predicate_in_package(e, package, &mut 100_000)
                .unwrap_or(false)
        });
        for expression in specialized
            .program
            .preconditions
            .iter()
            .chain(&specialized.program.postconditions)
        {
            self.expr(expression, 0, specialized.signature.is_comptime_callable())?;
        }
        Ok(method)
    }

    fn predicate_dependencies(
        &mut self,
        predicate: &n::TypePredicate,
        depth: usize,
    ) -> Result<(), String> {
        self.tick(depth)?;
        match predicate {
            n::TypePredicate::Trait(requirement) => {
                // A logical atom is not an unconditional executable capability.
                for ty in
                    std::iter::once(&requirement.subject).chain(&requirement.interface_arguments)
                {
                    crate::associated::charge_projection_copy(ty, &mut self.fuel)?;
                    self.queue.push_back(Task::Type(ty.clone()));
                }
            }
            n::TypePredicate::Equal(a, b) => {
                for ty in [a, b] {
                    crate::associated::charge_projection_copy(ty, &mut self.fuel)?;
                    self.queue.push_back(Task::Type(ty.clone()));
                }
            }
            n::TypePredicate::Kind(ty, _)
            | n::TypePredicate::NotSized(ty)
            | n::TypePredicate::InUniverse(ty, _)
            | n::TypePredicate::Qualified(ty, _)
            | n::TypePredicate::HasSlot { subject: ty, .. } => {
                crate::associated::charge_projection_copy(ty, &mut self.fuel)?;
                self.queue.push_back(Task::Type(ty.clone()));
            }
            n::TypePredicate::HasField { subject, field } => {
                crate::associated::charge_projection_copy(subject, &mut self.fuel)?;
                crate::associated::charge_projection_copy(field, &mut self.fuel)?;
                self.queue.push_back(Task::Type(subject.clone()));
                self.queue.push_back(Task::Type(field.clone()));
            }
            n::TypePredicate::Matches {
                subject, pattern, ..
            } => {
                crate::associated::charge_projection_copy(subject, &mut self.fuel)?;
                self.queue.push_back(Task::Type(subject.clone()));
                let mut stack = vec![pattern];
                while let Some(pat) = stack.pop() {
                    self.tick(depth + 1)?;
                    match pat {
                        nir::MatchPattern::Wild | nir::MatchPattern::Head(_) => {}
                        nir::MatchPattern::Exact(term) => {
                            crate::associated::charge_projection_copy(term, &mut self.fuel)?;
                            self.queue.push_back(Task::Type(term.clone()));
                        }
                        nir::MatchPattern::Tuple(items) | nir::MatchPattern::Or(items) => {
                            stack.extend(items);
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
                for ty in [left, right] {
                    crate::associated::charge_projection_copy(ty, &mut self.fuel)?;
                    self.queue.push_back(Task::Type(ty.clone()));
                }
            }
            n::TypePredicate::HasHeadShape { subject, .. } => {
                crate::associated::charge_projection_copy(subject, &mut self.fuel)?;
                self.queue.push_back(Task::Type(subject.clone()));
            }
            n::TypePredicate::IntCongruent { .. } => {}
            n::TypePredicate::RowContains { row, label, .. } => {
                crate::associated::charge_projection_copy(row, &mut self.fuel)?;
                self.queue.push_back(Task::Type(row.clone()));
                let mut label_terms = Vec::new();
                label.collect_terms(&mut label_terms);
                for ty in label_terms {
                    crate::associated::charge_projection_copy(ty, &mut self.fuel)?;
                    self.queue.push_back(Task::Type(ty.clone()));
                }
            }
            n::TypePredicate::PredicateCall { arguments, .. } => {
                for arg in arguments {
                    crate::associated::charge_projection_copy(arg, &mut self.fuel)?;
                    self.queue.push_back(Task::Type(arg.clone()));
                }
            }
            n::TypePredicate::Not(inner) => self.predicate_dependencies(inner, depth + 1)?,
            n::TypePredicate::And(items) | n::TypePredicate::Or(items) => {
                for item in items {
                    self.predicate_dependencies(item, depth + 1)?;
                }
            }
            n::TypePredicate::Bool(_) | n::TypePredicate::IntLe(..) => {}
        }
        Ok(())
    }

    fn prove_requirement(
        &mut self,
        requirement: &n::TypePredicate,
    ) -> Result<crate::ptc::Outcome, nir::NominalAdmissionError> {
        let world = self.world.capabilities();
        query_budget::run(&mut self.fuel, self.budget, |budget| {
            world.check_predicate_metered(requirement, budget)
        })
    }

    fn callable_formation(
        &mut self,
        formation: nir::callable_source::Formation<'_>,
        substitution: &nir::DeclarationSubstitution<'_>,
    ) -> Result<(), String> {
        self.formation_requirements(formation.requirements, substitution)?;
        for capability in formation.capabilities {
            let bound = substitution
                .instantiate_requirement_bounded(capability, &mut self.fuel)
                .map_err(|error| error.to_string())?;
            self.queue
                .push_back(Task::Interface(bound.interface_instance(), bound.subject));
        }
        Ok(())
    }

    fn formation_requirements(
        &mut self,
        requirements: &[n::TypePredicate],
        substitution: &nir::DeclarationSubstitution<'_>,
    ) -> Result<(), String> {
        for requirement in requirements {
            let requirement = substitution
                .instantiate_predicate_bounded(requirement, &mut self.fuel)
                .map_err(|e| e.to_string())?;
            self.formation_requirement(&requirement)?;
        }
        Ok(())
    }

    fn formation_requirement(&mut self, requirement: &n::TypePredicate) -> Result<(), String> {
        self.tick(0)?;
        if self.instances.is_none() {
            return self.predicate_dependencies(requirement, 0);
        }
        let requirement = self.normalized_predicate(requirement, 0)?;
        if !matches!(
            self.prove_requirement(&requirement)?,
            crate::ptc::Outcome::Entailed(_)
        ) {
            let names = PackageSurfaceNames(self.package);
            return Err(format!(
                "IIR type formation requirement is not established: {}",
                nir::surface_fmt::fmt_predicate(&requirement, &names)
            ));
        }
        Ok(())
    }

    fn normalize_method_contract(&mut self, method: &mut n::MethodContract) -> Result<(), String> {
        method.signature = self
            .normalized_type(method.signature.ordinary().map_err(|e| e.to_string())?)?
            .into();
        for argument in &mut method.type_arguments {
            *argument = self.normalized_interface_input(argument)?;
        }
        for requirement in &mut method.requirements {
            *requirement = self.normalized_predicate(requirement, 0)?;
        }
        for capability in &mut method.capabilities {
            *capability = self.normalized_capability(capability)?;
        }
        for expression in method
            .program
            .preconditions
            .iter_mut()
            .chain(&mut method.program.postconditions)
        {
            self.normalize_owned_expression(method.declaration.package, expression)?;
        }
        Ok(())
    }

    fn normalize_owned_expression(
        &mut self,
        owner: u64,
        expression: &mut n::Expr,
    ) -> Result<(), String> {
        let previous = self.expression_owner.replace(owner);
        let result = self.normalize_expression(expression);
        self.expression_owner = previous;
        result
    }

    fn static_type_predicate_expr(
        &mut self,
        expr: &n::Expr,
        depth: usize,
    ) -> Result<Option<n::TypePredicate>, String> {
        if depth >= 128 {
            return Err("static conditional folding depth exceeded".into());
        }
        self.tick(depth)?;
        match &expr.kind {
            K::Literal(n::Literal::Bool(value)) => Ok(Some(n::TypePredicate::Bool(*value))),
            K::Not(inner) => Ok(self
                .static_type_predicate_expr(inner, depth + 1)?
                .map(|pred| n::TypePredicate::Not(Box::new(pred)))),
            K::And(left, right) => {
                let Some(left) = self.static_type_predicate_expr(left, depth + 1)? else {
                    return Ok(None);
                };
                let Some(right) = self.static_type_predicate_expr(right, depth + 1)? else {
                    return Ok(None);
                };
                Ok(Some(n::TypePredicate::And(vec![left, right])))
            }
            K::Or(left, right) => {
                let Some(left) = self.static_type_predicate_expr(left, depth + 1)? else {
                    return Ok(None);
                };
                let Some(right) = self.static_type_predicate_expr(right, depth + 1)? else {
                    return Ok(None);
                };
                Ok(Some(n::TypePredicate::Or(vec![left, right])))
            }
            K::TypeEqual(left, right) => {
                let (K::TypeValue(lhs), K::TypeValue(rhs)) = (&left.kind, &right.kind) else {
                    return Ok(None);
                };
                let lhs = self.normalized_type(lhs)?;
                let rhs = self.normalized_type(rhs)?;
                Ok(Some(n::TypePredicate::Equal(lhs, rhs)))
            }
            K::TypeKind { kind, operand } => {
                let K::TypeValue(ty) = &operand.kind else {
                    return Ok(None);
                };
                let ty = self.normalized_type(ty)?;
                Ok(Some(n::TypePredicate::Kind(ty, *kind)))
            }
            K::TypeQualified { qualifier, operand } => {
                let K::TypeValue(ty) = &operand.kind else {
                    return Ok(None);
                };
                let ty = self.normalized_type(ty)?;
                Ok(Some(n::TypePredicate::Qualified(ty, *qualifier)))
            }
            K::TypeNotSized { operand } => {
                let K::TypeValue(ty) = &operand.kind else {
                    return Ok(None);
                };
                let ty = self.normalized_type(ty)?;
                Ok(Some(n::TypePredicate::NotSized(ty)))
            }
            K::TypeHasField { subject, field } => {
                let K::TypeValue(subject) = &subject.kind else {
                    return Ok(None);
                };
                let field = match &field.kind {
                    K::TypeValue(ty) => self.normalized_type(ty)?,
                    K::ComptimeValue(val) if val.sort() == nir::Sort::Type => {
                        self.normalized_type(val)?
                    }
                    K::ComptimeValue(val) => val.clone(),
                    K::Literal(n::Literal::Symbol(sym)) => Term::Symbol(sym.clone().into()),
                    _ => return Ok(None),
                };
                let subject = self.normalized_type(subject)?;
                Ok(Some(n::TypePredicate::HasField { subject, field }))
            }
            _ => Ok(None),
        }
    }

    fn eval_static_if_condition(
        &mut self,
        condition: &n::Expr,
        depth: usize,
    ) -> Result<Option<bool>, String> {
        if depth >= 128 {
            return Err("static conditional evaluation depth exceeded".into());
        }
        self.tick(depth)?;
        match &condition.kind {
            K::Literal(n::Literal::Bool(value)) => Ok(Some(*value)),
            K::Not(inner) => Ok(self.eval_static_if_condition(inner, depth + 1)?.map(|b| !b)),
            K::And(left, right) => match self.eval_static_if_condition(left, depth + 1)? {
                Some(false) => Ok(Some(false)),
                Some(true) => self.eval_static_if_condition(right, depth + 1),
                None => Ok(None),
            },
            K::Or(left, right) => match self.eval_static_if_condition(left, depth + 1)? {
                Some(true) => Ok(Some(true)),
                Some(false) => self.eval_static_if_condition(right, depth + 1),
                None => Ok(None),
            },
            K::TypeEqual(..)
            | K::TypeKind { .. }
            | K::TypeQualified { .. }
            | K::TypeNotSized { .. }
            | K::TypeHasField { .. } => {
                let Some(predicate) = self.static_type_predicate_expr(condition, depth + 1)? else {
                    return Ok(None);
                };
                if predicate.trivial_truth() == Some(true)
                    || matches!(
                        self.prove_requirement(&predicate)?,
                        crate::ptc::Outcome::Entailed(_)
                    )
                {
                    return Ok(Some(true));
                }
                let negated = n::TypePredicate::Not(Box::new(predicate));
                if matches!(
                    self.prove_requirement(&negated)?,
                    crate::ptc::Outcome::Entailed(_)
                ) {
                    return Ok(Some(false));
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn fold_static_inline_conditionals(&mut self, expression: &mut n::Expr) -> Result<(), String> {
        let mut fuel = self.fuel;
        let result = iir::visit::expression_mut_pruned(expression, &mut fuel, |expr, fuel| {
            self.fuel = *fuel;
            while let K::If { condition, .. } = &expr.kind {
                let Some(selected) = self.eval_static_if_condition(condition, 0)? else {
                    break;
                };
                let K::If {
                    then_branch,
                    else_branch,
                    ..
                } = std::mem::replace(&mut expr.kind, K::Unit)
                else {
                    unreachable!()
                };
                *expr = if selected {
                    *then_branch
                } else {
                    else_branch
                        .map(|branch| *branch)
                        .unwrap_or_else(|| n::Expr {
                            source: expr.source,
                            ty: Term::Primitive(nir::Primitive::Void),
                            kind: K::Unit,
                        })
                };
            }
            *fuel = self.fuel;
            Ok(true)
        });
        self.fuel = fuel.min(self.fuel);
        result.map_err(Into::into)
    }

    fn normalize_expression(&mut self, expression: &mut n::Expr) -> Result<(), String> {
        // Private working copies are discarded on any failure. Selected values
        // are substituted before dependency discovery, including nested patterns.
        if self.instances.is_some() {
            self.fold_static_inline_conditionals(expression)?;
            dead_tails::prune(expression, &mut self.fuel)?;
            // Expose runtime template factories before collecting local target
            // choices. Their argument frames and effects remain runtime code.
            self.walk_pruned_tracking_closures(expression, &mut |this, expr| {
                let factory = matches!(&expr.kind, K::Call { callee, .. }
                    if matches!(callee.ty.callable_signature(), Term::Function { result, .. }
                        if matches!(result.callable_signature(), Term::Function { parameters, .. }
                            if parameters.iter().any(|p| p.sort != nir::Sort::Runtime))));
                if factory {
                    this.stage_direct_call(expr)
                } else {
                    Ok(true)
                }
            })?;
        }
        let mut fuel = self.fuel;
        let result = iir::visit::expression_mut(expression, &mut fuel, |expr, fuel| {
            self.fuel = *fuel;
            Self::resolve_immediate_callable(
                expr,
                !self.active_staged_inlines.is_empty(),
                &mut self.fuel,
            )?;
            Self::resolve_conditional_callable(
                expr,
                !self.active_staged_inlines.is_empty(),
                &mut self.quote_cursor,
                &mut self.quote_sources,
                &mut self.fuel,
            )?;
            if matches!(expr.kind, K::ComptimeValue(_)) {
                *expr = if let Some(fast) = self.try_fast_freeze_comptime_value(expr)? {
                    fast
                } else {
                    self.invoke_staged_input(expr)?
                };
            }
            if let K::Call {
                callee, arguments, ..
            } = &mut expr.kind
            {
                if let Term::Function { parameters, .. } = callee.ty.callable_signature() {
                    for argument in arguments {
                        let parameter = parameters
                            .get(argument.parameter)
                            .ok_or("staged argument parameter index is invalid")?;
                        if parameter.sort == nir::Sort::Runtime || argument.is_default {
                            continue;
                        }
                        let mut captures = false;
                        iir::visit::expression(&argument.value, &mut self.fuel, |node, _| {
                            captures |= matches!(node.kind, K::AssociatedValue { .. })
                                && node.ty.is_comptime_callable()
                                && matches!(&node.ty, Term::Closure { environment, .. } if !environment.is_empty());
                            Ok(())
                        })?;
                        if captures
                            && nir::free_bindings::collect(&argument.value, &mut self.fuel)?
                                .is_empty()
                        {
                            // The required input is the freezing boundary, not an
                            // intermediate callback. Its local bindings and mutable
                            // capture graph must share one interpreter invocation.
                            argument.value = self.invoke_staged_input(&argument.value)?;
                        }
                    }
                }
            }
            let captured_associated_call = if let K::Call { callee, .. } = &expr.kind {
                let mut target = callee.as_ref();
                while let K::Block {
                    statements,
                    result: Some(result),
                } = &target.kind
                {
                    if !statements.is_empty() {
                        break;
                    }
                    self.tick(0)?;
                    target = result;
                }
                callee.ty.is_comptime_callable()
                    && matches!(&callee.ty, Term::Closure { environment, .. } if !environment.is_empty())
                    && matches!(target.kind, K::AssociatedValue { .. })
            } else {
                false
            };
            if captured_associated_call
                && nir::free_bindings::collect(expr, &mut self.fuel)?.is_empty()
            {
                // Keep the initialized callable and its capture graph inside
                // one invocation. Only its result crosses the freezing boundary.
                *expr = self.invoke_staged_input(expr)?;
            }
            if let K::AssociatedValue {
                interface,
                member,
                subject,
            } = &expr.kind
            {
                let interface = n::InterfaceInstance {
                    declaration: interface.declaration,
                    arguments: self.normalized_interface_arguments(
                        interface.declaration,
                        subject,
                        &interface.arguments,
                    )?,
                };
                let subject = self.normalized_type(subject)?;
                let expected = self.normalized_type(&expr.ty)?;
                let selected = self.associated_value_plan(&interface, *member, &subject)?;
                if selected.supply.expression().ty != expected {
                    return Err("associated expression type disagrees with selected member".into());
                }
                let source = expr.source;
                *expr = match selected.supply {
                    nir::associated_initializers::AssociatedSelection::Initializer(template) => {
                        self.invoke_staged_input(template.expression())?
                    }
                    nir::associated_initializers::AssociatedSelection::Completed(value) => {
                        value.into_expression()
                    }
                };
                expr.source = source;
                // Selection can expose a completed captured input after the
                // visitor has already handled the original node's kind.
                if matches!(expr.kind, K::ComptimeValue(_)) {
                    *expr = if let Some(fast) = self.try_fast_freeze_comptime_value(expr)? {
                        fast
                    } else {
                        self.invoke_staged_input(expr)?
                    };
                }
            }
            *fuel = self.fuel;
            Ok(())
        });
        self.fuel = fuel.min(self.fuel);
        result?;
        expression.rewrite_with(&mut StagingAnnotationRewriter(|ty: &Term| {
            self.staging_type_view(ty)
        }))?;
        nir::float_formation::complete(expression, &mut self.fuel)?;
        nir::integer_formation::complete(expression, self.package.target, &mut self.fuel)?;
        if self.instances.is_some() {
            // Associated initializers can expose runtime template identities.
            // Collect capture domains only after those selections are visible.
            captured_templates::forward(expression, &mut self.quote_cursor, &mut self.fuel)?;
            mutable_callbacks::lower(
                expression,
                &mut self.quote_cursor,
                &mut self.quote_sources,
                &mut self.fuel,
            )?;
            staged::forward_template_aliases(
                expression,
                &mut self.quote_cursor,
                &mut self.quote_sources,
                &mut self.fuel,
            )?;
            template_factories::discard_selections(expression, &mut self.fuel)?;
            let mut generated = Vec::new();
            let empty_deliveries = BTreeMap::new();
            let (caller_envs, caller_deliveries) = match &self.active_caller_env {
                Some((envs, deliveries)) => (envs.as_slice(), deliveries),
                None => (&[][..], &empty_deliveries),
            };
            self.expansion
                .ok_or("IIR materialization lacks an expansion service")?
                .quotes(
                    self.world.scope().declaration_source().package(),
                    expression,
                    caller_envs,
                    caller_deliveries,
                    &mut self.quote_cursor,
                    &mut self.quote_sources,
                    &mut generated,
                    &mut self.fuel,
                )?;
            self.register_quote_layouts(generated)?;
        }
        if self.instances.is_some() {
            self.walk_pruned_tracking_closures(expression, &mut |this, expr| {
                if let Some(plan) = iir::staging::preparation_with_layouts(
                    this.world.scope().declaration_source().package(),
                    expr,
                    &mut this.fuel,
                )? {
                    let completed = this.invoke_staged_input(&plan.expression)?;
                    plan.apply_with_layouts(
                        this.world.scope().declaration_source().package(),
                        expr,
                        completed,
                        &mut this.fuel,
                    )?;
                }
                let mut remaining = this.fuel;
                let completed = conditional_calls::complete_inputs(
                    expr,
                    this,
                    &mut remaining,
                    |this, input, fuel| {
                        this.fuel = *fuel;
                        let result = this.invoke_staged_input(input);
                        *fuel = this.fuel;
                        result
                    },
                );
                this.fuel = remaining.min(this.fuel);
                completed?;
                Self::resolve_conditional_callable(
                    expr,
                    !this.active_staged_inlines.is_empty(),
                    &mut this.quote_cursor,
                    &mut this.quote_sources,
                    &mut this.fuel,
                )?;
                this.stage_direct_call(expr)
            })?;
        }
        expression.rewrite_types(&mut |ty| {
            if ty.sort() == nir::Sort::Type {
                self.normalized_type(ty)
            } else {
                // Staging adds canonical value inputs to instance identities.
                // They are keys, not type annotations to normalize again.
                crate::associated::charge_projection_copy(ty, &mut self.fuel)?;
                Ok(ty.clone())
            }
        })?;
        if self.instances.is_some() {
            // Staged quote calls only became lexical bodies above. Their
            // installations could not be eliminated by the earlier NIR pass.
            let mut generated = Vec::new();
            self.expansion
                .ok_or("IIR materialization lacks an expansion service")?
                .effects(
                    self.world.scope().declaration_source().package(),
                    &self.inline_effects,
                    expression,
                    &mut self.quote_cursor,
                    &mut self.quote_sources,
                    &mut generated,
                    &mut self.fuel,
                )?;
            self.register_quote_layouts(generated)?;
            dead_tails::prune_type_preparations(expression, &mut self.fuel)?;
            staged::forward_symbol_aliases(expression, &mut self.fuel)?;
        }
        Ok(())
    }

    // Move formation of an immediately invoked function value into the callee
    // position. No intervening expression, capture, mutation or escaping use
    // may observe the binding. Formation still precedes all argument evaluation.
    fn resolve_immediate_callable(
        expression: &mut n::Expr,
        include_runtime: bool,
        fuel: &mut usize,
    ) -> Result<(), String> {
        let K::Block {
            statements,
            result: Some(result),
        } = &mut expression.kind
        else {
            return Ok(());
        };
        loop {
            *fuel = fuel
                .checked_sub(1)
                .ok_or("local callable resolution budget exhausted")?;
            let Some(statement) = statements.last() else {
                return Ok(());
            };
            let K::Let { binding, value } = &statement.kind else {
                return Ok(());
            };
            if !matches!(
                value.kind,
                K::Function(_)
                    | K::FunctionInstance { .. }
                    | K::TraitMethod { .. }
                    | K::Local(_)
                    | K::If { .. }
                    | K::Match { .. }
                    | K::Block { .. }
            ) {
                return Ok(());
            }
            if !matches!(value.ty.callable_signature(), Term::Function { parameters, .. }
            if include_runtime || parameters.iter().any(|p| p.sort != nir::Sort::Runtime))
            {
                return Ok(());
            }
            // Running an effect computation does not evaluate any intervening
            // operand before its callee. Preserve the row mapping while looking
            // through this immediate execution wrapper.
            let mut call = result.as_ref();
            while let K::EffectRun { computation, .. } = &call.kind {
                call = computation;
            }
            let K::Call {
                callee, arguments, ..
            } = &call.kind
            else {
                return Ok(());
            };
            if !matches!(callee.kind, K::Local(local) if local == *binding) || callee.ty != value.ty
            {
                return Ok(());
            }
            let mut escapes = false;
            for argument in arguments {
                // Include implicit captures and writes, but not unrelated
                // closures or bindings declared inside the argument itself.
                escapes |= nir::free_bindings::collect(&argument.value, fuel)?.contains(binding);
            }
            if escapes {
                return Ok(());
            }
            let statement = statements
                .pop()
                .ok_or("immediate callable pruning expected statement")?;
            let K::Let { value, .. } = statement.kind else {
                unreachable!()
            };
            let mut call = result.as_mut();
            let callee = loop {
                match &mut call.kind {
                    K::EffectRun { computation, .. } => call = computation,
                    K::Call { callee, .. } => break callee,
                    _ => unreachable!(),
                }
            };
            *callee = value;
        }
    }

    fn register_quote_layouts(&mut self, generated: Vec<n::Enum>) -> Result<(), String> {
        for definition in generated {
            if !definition.type_parameters.is_empty() {
                return Err(
                    "materialized quote return storage retained abstract Type parameters".into(),
                );
            }
            let ty = Term::Nominal {
                declaration: definition.declaration,
                arguments: vec![],
            };
            if !self.types.insert(OrderedTerm(ty.clone())) {
                return Err("materialized quote storage identity collision".into());
            }
            for variant in &definition.variants {
                for field in &variant.fields {
                    self.queue.push_back(Task::Type(field.clone()));
                }
            }
            self.nominals.push(iir::NominalInstance {
                ty,
                definition: iir::NominalDefinition::Enum(definition),
            });
        }
        Ok(())
    }

    fn returns_staged_callable(ty: &Term) -> bool {
        matches!(ty.callable_signature(), Term::Function { result, .. }
            if matches!(result.callable_signature(), Term::Function { parameters, .. }
                if parameters.iter().any(|p| p.sort != nir::Sort::Runtime)))
    }

    fn merge_entry_contract(
        function: &mut n::Function,
        requirements: Vec<n::TypePredicate>,
        capabilities: Vec<n::TraitRequirement>,
        program: nir::contracts::ProgramContract,
    ) {
        function.requirements.extend(requirements);
        function.capabilities.extend(capabilities);
        function
            .interface
            .preconditions
            .extend(program.preconditions);
        function
            .interface
            .postconditions
            .extend(program.postconditions);
        function.result_binding = function.result_binding.or(program.result_binding);
        for snapshot in program.entry_snapshots {
            if !function
                .entry_snapshots
                .iter()
                .any(|s| s.parameter == snapshot.parameter)
            {
                function.entry_snapshots.push(snapshot);
            }
        }
    }

    fn stage_direct_call(&mut self, expression: &mut n::Expr) -> Result<bool, String> {
        if self.lower_recursive_factory_call(expression)? {
            return Ok(true);
        }
        if !self.active_staged_inlines.is_empty() {
            if let K::Call { callee, .. } = &expression.kind {
                if let K::TraitMethod {
                    interface,
                    interface_arguments,
                    subject,
                    member,
                    method_arguments,
                } = &callee.kind
                    && !Self::returns_staged_callable(&callee.ty)
                    && matches!(callee.ty.callable_signature(), Term::Function { parameters, .. }
                        if parameters.iter().all(|p| p.sort == nir::Sort::Runtime))
                {
                    let instance = n::InterfaceInstance {
                        declaration: *interface,
                        arguments: interface_arguments.clone(),
                    };
                    let selected_subject = self.normalized_type(subject)?;
                    let selected_args = self.normalized_interface_arguments(
                        instance.declaration,
                        &selected_subject,
                        &instance.arguments,
                    )?;
                    let norm_instance = n::InterfaceInstance {
                        declaration: instance.declaration,
                        arguments: selected_args,
                    };
                    let (impl_id, impl_args) =
                        query_budget::run(&mut self.fuel, self.budget, |budget| {
                            self.world
                                .select_interface(&norm_instance, &selected_subject, budget)
                        })?;
                    let trait_def = self
                        .indexes
                        .trait_def(self.package, norm_instance.declaration)
                        .ok_or("missing selected inline interface")?;
                    let method_contract = trait_def
                        .methods
                        .iter()
                        .find(|m| m.declaration == *member)
                        .ok_or("missing selected inline method contract")?;
                    let implementation = self
                        .indexes
                        .implementation(self.package, impl_id)
                        .ok_or("missing selected inline implementation")?;
                    let body = implementation
                        .methods
                        .iter()
                        .find(|(name, _)| name == &method_contract.name)
                        .ok_or("missing selected inline method body")?
                        .1;
                    let template = self
                        .indexes
                        .function(self.package, body)
                        .ok_or("missing selected inline method body")?;
                    if !template.inline {
                        return Ok(true);
                    }
                    let mut body_arguments = if method_contract.default == Some(body) {
                        std::iter::once(selected_subject)
                            .chain(norm_instance.arguments.into_iter())
                            .collect::<Vec<_>>()
                    } else {
                        impl_args
                    };
                    body_arguments.extend(method_arguments.iter().cloned());
                    let mut bound = self.world.instantiate_function(
                        template,
                        &body_arguments,
                        &mut self.fuel,
                    )?;
                    if bound.phase == n::FunctionPhase::Runtime {
                        let implicit = nir::program::implicit_runtime_env_parameters(
                            &self.package.runtime_domains,
                            &self.package.global_runtime_deliveries,
                            &body_arguments,
                            &bound.interface.env_parameters,
                        )?;
                        bound.interface.env_parameters.extend(implicit);
                        for env in &mut bound.interface.env_parameters {
                            env.ty = self.normalized_type(&env.ty)?;
                        }
                    }
                    bound.type_parameters.clear();
                    // Keep the TraitMethod callee until expansion has merged its
                    // interface contract and rebound the argument/default frame.
                    return self
                        .expand_inline_instance(&bound, expression)
                        .map(|expanded| !expanded);
                }
            }
        }
        let mut entry_contract = None;
        // A concrete trait selection determines the body before ordinary
        // comptime inputs can be bound. Keep the interface contract, but route
        // this call through the same specialization path as a direct function.
        if let K::Call {
            callee,
            arguments,
            parameter_bindings,
            ..
        } = &mut expression.kind
        {
            if let K::TraitMethod {
                interface,
                interface_arguments,
                subject,
                member,
                method_arguments,
            } = &callee.kind
            {
                if Self::returns_staged_callable(&callee.ty)
                    || matches!(callee.ty.callable_signature(),Term::Function {parameters,..}
                        if parameters.iter().any(|p|p.sort!=nir::Sort::Runtime))
                {
                    let instance = n::InterfaceInstance {
                        declaration: *interface,
                        arguments: interface_arguments.clone(),
                    };
                    let slot = self.interface(instance, subject.clone())?;
                    let instance = self.output[slot].interface_instance();
                    let subject = self.output[slot].subject.clone();
                    let interface_contract = self
                        .indexes
                        .trait_def(self.package, instance.declaration)
                        .ok_or("missing selected staged interface")?;
                    let contract = interface_contract
                        .methods
                        .iter()
                        .find(|m| m.declaration == *member)
                        .ok_or("missing selected staged method contract")?;
                    if contract.type_parameters.len() != method_arguments.len() {
                        return Err("dispatch method type argument count mismatch".into());
                    }
                    let implementation = self
                        .indexes
                        .implementation(self.package, self.output[slot].implementation)
                        .ok_or("missing selected staged implementation")?;
                    let body = implementation
                        .methods
                        .iter()
                        .find(|(name, _)| name == &contract.name)
                        .ok_or("missing selected staged method body")?
                        .1;
                    let mut body_arguments = if contract.default == Some(body) {
                        std::iter::once(subject.clone())
                            .chain(instance.arguments.iter().cloned())
                            .collect::<Vec<_>>()
                    } else {
                        self.output[slot].arguments.clone()
                    };
                    body_arguments.extend(method_arguments.iter().cloned());
                    let method = n::MethodInstance {
                        member: *member,
                        body,
                        arguments: body_arguments,
                        method_arguments: method_arguments.clone(),
                    };
                    let template = self
                        .indexes
                        .function_or_quote(self.package, body)
                        .ok_or("missing selected staged method body")?;
                    let parameters = interface_contract
                        .parameters_with_self()
                        .into_iter()
                        .chain(contract.type_parameters.iter().copied())
                        .collect::<Vec<_>>();
                    let domains = self.world.input_domains(&parameters, &mut self.fuel)?;
                    let inputs = std::iter::once(subject.clone())
                        .chain(instance.arguments.iter().cloned())
                        .chain(method_arguments.iter().cloned())
                        .collect::<Vec<_>>();
                    let frames = match contract.signature.callable_signature() {
                        Ok(Term::Function { parameters, .. }) => {
                            vec![parameters.iter().map(|p| p.sort).collect()]
                        }
                        _ => return Err("staged method needs a function signature".into()),
                    };
                    let substitution = nir::DeclarationSubstitution::bounded(
                        &parameters,
                        &domains,
                        &inputs,
                        &frames,
                        &mut self.fuel,
                    )
                    .map_err(|e| e.to_string())?;
                    let requirements = contract
                        .requirements
                        .iter()
                        .map(|r| substitution.instantiate_predicate_bounded(r, &mut self.fuel))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| e.to_string())?;
                    let capabilities = contract
                        .capabilities
                        .iter()
                        .map(|r| substitution.instantiate_requirement_bounded(r, &mut self.fuel))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| e.to_string())?;
                    let mut program = contract
                        .program
                        .instantiate_declaration_parameters(
                            &parameters,
                            &domains,
                            &inputs,
                            &frames,
                            &mut self.fuel,
                        )
                        .map_err(|e| e.to_string())?;
                    let alignment = program
                        .binding_alignment(
                            &contract.parameter_bindings,
                            &template.parameters,
                            template.result_binding,
                            &template.entry_snapshots,
                            &mut self.fuel,
                        )
                        .map_err(str::to_owned)?;
                    let aliases = alignment.aliases;
                    program.result_binding = alignment.result_binding;
                    program.entry_snapshots = alignment.entry_snapshots;
                    for predicate in program
                        .preconditions
                        .iter_mut()
                        .chain(&mut program.postconditions)
                    {
                        rebind_default_locals(predicate, &aliases, &mut self.fuel, 0)?;
                    }
                    entry_contract = Some((requirements, capabilities, program));
                    if !parameter_bindings.is_empty() {
                        if *parameter_bindings != contract.parameter_bindings
                            || parameter_bindings.len() != template.parameters.len()
                        {
                            return Err(
                                "staged method preparation bindings differ from interface".into()
                            );
                        }
                        let aliases = parameter_bindings
                            .iter()
                            .copied()
                            .zip(template.parameters.iter().copied())
                            .collect();
                        for argument in arguments.iter_mut().filter(|argument| argument.is_default)
                        {
                            rebind_default_locals(
                                &mut argument.value,
                                &aliases,
                                &mut self.fuel,
                                0,
                            )?;
                        }
                        *parameter_bindings = template.parameters.clone();
                    }
                    // The interface entry has been selected. Its callable view
                    // can now use the associated types of this implementation.
                    callee.ty = self.staging_type_view(&callee.ty)?;
                    callee.kind = K::FunctionInstance {
                        declaration: method.body,
                        arguments: method.arguments,
                    };
                }
            }
        }
        let K::Call { callee, .. } = &expression.kind else {
            return Ok(true);
        };
        let (declaration, arguments) = match &callee.kind {
            K::Function(id) => (*id, &[][..]),
            K::FunctionInstance {
                declaration,
                arguments,
            } => (*declaration, arguments.as_slice()),
            _ => return Ok(true),
        };
        if !self.staged_functions.is_empty()
            && self
                .staged_functions
                .contains_key(&OrderedFunctionKey::new(declaration, arguments))
        {
            return Ok(true);
        }
        let Some(template) = self.indexes.function_or_quote(self.package, declaration) else {
            return Ok(true);
        };
        let Term::Function { parameters, .. } = template.signature.callable_signature() else {
            return Ok(true);
        };
        if Self::returns_staged_callable(&callee.ty)
            && self.active_staged_inlines.contains(&declaration)
        {
            return Err(format!(
                "recursive staged-callback factory `{}` is not yet supported; finite target analysis is required",
                template.name
            ));
        }
        if !parameters.iter().any(|p| p.sort != nir::Sort::Runtime) {
            // Continue inline calls exposed inside a staged expansion, and
            // specialize higher-order uses of staged template arguments.
            // Ordinary runtime-only callbacks keep the existing inline policy.
            let staged_callback = parameters.iter().any(|parameter| {
                matches!(parameter.ty.callable_signature(), Term::Function { parameters, .. }
                    if parameters.iter().any(|input| input.sort != nir::Sort::Runtime))
            }) || matches!(callee.ty.callable_signature(), Term::Function { result, .. }
                if matches!(result.callable_signature(), Term::Function { parameters, .. }
                    if parameters.iter().any(|input| input.sort != nir::Sort::Runtime)));
            if !staged_callback && (self.active_staged_inlines.is_empty() || !template.inline) {
                return Ok(true);
            }
            let arguments = arguments.to_vec();
            let mut bound =
                self.world
                    .instantiate_function(template, &arguments, &mut self.fuel)?;
            if bound.phase == n::FunctionPhase::Runtime {
                let implicit = nir::program::implicit_runtime_env_parameters(
                    &self.package.runtime_domains,
                    &self.package.global_runtime_deliveries,
                    &arguments,
                    &bound.interface.env_parameters,
                )?;
                bound.interface.env_parameters.extend(implicit);
                for env in &mut bound.interface.env_parameters {
                    env.ty = self.normalized_type(&env.ty)?;
                }
            }
            bound.type_parameters.clear();
            if let Some((requirements, capabilities, program)) = entry_contract {
                Self::merge_entry_contract(&mut bound, requirements, capabilities, program);
            }
            // A staged callable is a template identity, not a runtime entry
            // address. Expose its uses before producing concrete IIR entries.
            // The normal inline argument frame preserves evaluation and contracts.
            bound.inline |= staged_callback;
            if self.expand_returning_template(&bound, expression)? {
                return Ok(false);
            }
            return self
                .expand_inline_instance(&bound, expression)
                .map(|expanded| !expanded);
        }
        let arguments = arguments.to_vec();
        // Declaration substitution closes the type inputs before staged evaluation.
        let mut template = self
            .world
            .instantiate_function(template, &arguments, &mut self.fuel)?;
        template.type_parameters.clear();
        if let Some((requirements, capabilities, program)) = entry_contract {
            Self::merge_entry_contract(&mut template, requirements, capabilities, program);
        }
        template.signature = self.staging_type_view(&template.signature)?;
        if template.phase == n::FunctionPhase::Runtime {
            let implicit = nir::program::implicit_runtime_env_parameters(
                &self.package.runtime_domains,
                &self.package.global_runtime_deliveries,
                &arguments,
                &template.interface.env_parameters,
            )?;
            template.interface.env_parameters.extend(implicit);
            for env in &mut template.interface.env_parameters {
                env.ty = self.staging_type_view(&env.ty)?;
            }
            self.deliver_staged_call_envs(expression, &template.interface.env_parameters)?;
        }
        let mut fuel = self.fuel;
        let result = iir::staging::bind_call_in_world(
            &template,
            &arguments,
            expression,
            &mut fuel,
            self,
            |this| this.world.scope().declaration_source().package().into(),
            |this, input, fuel| {
                this.fuel = *fuel;
                let result = this.complete_staged_input(input);
                *fuel = this.fuel;
                result
            },
            |this, ty, fuel| {
                this.fuel = *fuel;
                let result = this.staging_type_view(ty);
                *fuel = this.fuel;
                result
            },
        );
        self.fuel = fuel.min(self.fuel);
        let (mut instance, call) = result?;
        *expression = call;
        if instance.function.phase == n::FunctionPhase::Runtime {
            let extra = nir::program::implicit_runtime_env_parameters(
                &self.package.runtime_domains,
                &self.package.global_runtime_deliveries,
                &instance.key.arguments,
                &instance.function.interface.env_parameters,
            )?;
            if !extra.is_empty() {
                let mut normalized_extra = Vec::with_capacity(extra.len());
                for mut env in extra {
                    env.ty = self.normalized_type(&env.ty)?;
                    normalized_extra.push(env);
                }
                self.deliver_call_env_slice(expression, &normalized_extra)?;
                instance
                    .function
                    .interface
                    .env_parameters
                    .extend(normalized_extra);
            }
        }
        if matches!(instance.function.signature.callable_signature(), Term::Function { result, .. }
            if matches!(result.callable_signature(), Term::Function { parameters, .. }
                if parameters.iter().any(|p| p.sort != nir::Sort::Runtime)))
        {
            instance.function.inline = true;
        }
        let quote = self
            .package
            .quote_templates
            .iter()
            .any(|template| template.declaration == declaration);
        if !instance.function.env_parameters.is_empty() && quote {
            return Err(
                "staged quote functions with runtime environment parameters are not yet supported"
                    .into(),
            );
        }
        if quote {
            self.check_expanded_requirements(&instance.function, "quote")?;
            let mut generated = Vec::new();
            let empty_deliveries = BTreeMap::new();
            let (outer_envs, caller_deliveries) = match &self.active_caller_env {
                Some((envs, deliveries)) => (envs.as_slice(), deliveries),
                None => (&[][..], &empty_deliveries),
            };
            let effective_envs;
            let caller_envs = if let Some(scope) = self.active_closure_scopes.last() {
                effective_envs = Self::effective_closure_env_parameters(
                    &scope.env_parameters,
                    outer_envs,
                    &scope.allowed,
                );
                effective_envs.as_slice()
            } else {
                outer_envs
            };
            let in_closure = !self.active_closure_scopes.is_empty();
            self.expansion
                .ok_or("IIR materialization lacks an expansion service")?
                .quote(
                    self.world.scope().declaration_source().package(),
                    &instance.function,
                    expression,
                    caller_envs,
                    caller_deliveries,
                    in_closure,
                    &mut self.quote_cursor,
                    &mut self.quote_sources,
                    &mut generated,
                    &mut self.fuel,
                )?;
            self.register_quote_layouts(generated)?;
        } else if self.expand_returning_template(&instance.function, expression)?
            || self.expand_inline_instance(&instance.function, expression)?
        {
            // The guarded expansion already normalized its descendants. Visiting
            // again after releasing the guard would re-expand recursive calls.
            return Ok(false);
        } else {
            self.staged_functions
                .entry(OrderedFunctionKey::new(
                    instance.key.declaration,
                    &instance.key.arguments,
                ))
                .or_insert(instance.function);
        }
        Ok(true)
    }

    fn check_expanded_requirements(
        &mut self,
        function: &n::Function,
        category: &str,
    ) -> Result<(), String> {
        for requirement in &function.requirements {
            let requirement = self.normalized_predicate(requirement, 0)?;
            self.tick(0)?;
            if !matches!(
                self.prove_requirement(&requirement)?,
                crate::ptc::Outcome::Entailed(_)
            ) {
                let names = PackageSurfaceNames(self.package);
                return Err(format!(
                    "{category} function type requirement is not established: {}",
                    nir::surface_fmt::fmt_predicate(&requirement, &names)
                ));
            }
        }
        for capability in &function.capabilities {
            let capability = self.normalized_capability(capability)?;
            self.queue.push_back(Task::Interface(
                capability.interface_instance(),
                capability.subject,
            ));
        }
        Ok(())
    }

    fn expand_inline_instance(
        &mut self,
        function: &n::Function,
        expression: &mut n::Expr,
    ) -> Result<bool, String> {
        let declaration = function.declaration;
        if !function.inline
            || function.phase != n::FunctionPhase::Runtime
            || self.active_staged_inlines.contains(&declaration)
            || self.active_staged_inlines.len() >= 64
        {
            return Ok(false);
        }
        let mut generated = Vec::new();
        let empty_deliveries = BTreeMap::new();
        let (outer_envs, caller_deliveries) = match &self.active_caller_env {
            Some((envs, deliveries)) => (envs.as_slice(), deliveries),
            None => (&[][..], &empty_deliveries),
        };
        let effective_envs;
        let caller_envs = if let Some(scope) = self.active_closure_scopes.last() {
            effective_envs = Self::effective_closure_env_parameters(
                &scope.env_parameters,
                outer_envs,
                &scope.allowed,
            );
            effective_envs.as_slice()
        } else {
            outer_envs
        };
        let in_closure = !self.active_closure_scopes.is_empty();
        if !self
            .expansion
            .ok_or("IIR materialization lacks an expansion service")?
            .inline(
                self.world.scope().declaration_source().package(),
                function,
                expression,
                caller_envs,
                caller_deliveries,
                in_closure,
                &mut self.quote_cursor,
                &mut self.quote_sources,
                &mut generated,
                &mut self.fuel,
            )?
        {
            return Ok(false);
        }
        self.check_expanded_requirements(function, "inline")?;
        self.register_quote_layouts(generated)?;
        self.active_staged_inlines.insert(declaration);
        let result = self.normalize_expression(expression);
        self.active_staged_inlines.remove(&declaration);
        result?;
        Ok(true)
    }

    fn collect_pattern_binders(
        pattern: &P,
        target: &mut BTreeSet<n::LocalId>,
        fuel: &mut usize,
    ) -> Result<(), String> {
        let mut work = vec![pattern];
        while let Some(current) = work.pop() {
            *fuel = fuel
                .checked_sub(1)
                .ok_or("closure scope pattern budget exhausted")?;
            match current {
                P::Binding { binding, inner } | P::Observe { binding, inner } => {
                    target.insert(*binding);
                    work.push(inner);
                }
                P::Remap { pattern, bindings } => {
                    for (_, to) in bindings {
                        target.insert(*to);
                    }
                    work.push(pattern);
                }
                P::CodeEvidence { outputs } => {
                    for (id, _) in outputs {
                        target.insert(*id);
                    }
                }
                P::OptionalPresent(inner)
                | P::ErrorResult { inner, .. }
                | P::Guard { pattern: inner, .. } => work.push(inner),
                P::Then { first, next, .. } => {
                    work.push(first);
                    work.push(next);
                }
                P::NominalType { fields, .. }
                | P::AnonymousRecord { fields, .. }
                | P::Record { fields, .. }
                | P::Tuple(fields)
                | P::TypeTuple(fields)
                | P::NormalForm {
                    arguments: fields, ..
                }
                | P::Variant { fields, .. }
                | P::Or(fields) => work.extend(fields.iter()),
                P::OptionalAbsent | P::Wild | P::Unit | P::Literal(_) => {}
            }
        }
        Ok(())
    }

    fn collect_closure_allowed_bindings(
        parameters: &[n::LocalId],
        captures: &[n::Capture],
        body: &n::Expr,
        fuel: &mut usize,
    ) -> Result<BTreeSet<n::LocalId>, String> {
        let mut allowed: BTreeSet<n::LocalId> = parameters
            .iter()
            .copied()
            .chain(captures.iter().map(|c| c.binding))
            .collect();
        nir::visit::expression_pruned(body, fuel, |expr, fuel| {
            match &expr.kind {
                K::Let { binding, .. } => {
                    allowed.insert(*binding);
                }
                K::LetPattern { pattern, .. } => {
                    Self::collect_pattern_binders(pattern, &mut allowed, fuel)?;
                }
                K::Match { arms, .. } => {
                    for arm in arms {
                        Self::collect_pattern_binders(&arm.pattern, &mut allowed, fuel)?;
                    }
                }
                K::EffectHandle { handlers, .. } => {
                    for handler in handlers {
                        for arm in &handler.arms {
                            Self::collect_pattern_binders(&arm.pattern, &mut allowed, fuel)?;
                        }
                    }
                }
                K::Closure { .. } => return Ok(false),
                _ => {}
            }
            Ok(true)
        })?;
        Ok(allowed)
    }

    fn closure_env_parameters(
        &mut self,
        closure_ty: &Term,
    ) -> Result<Vec<n::RuntimeEnvParameter>, String> {
        if closure_ty.is_comptime_callable()
            || !matches!(closure_ty.callable_signature(), Term::Function { .. })
        {
            return Ok(vec![]);
        }
        let normalized_ty = self.normalized_type(closure_ty)?;
        let mut envs = nir::program::implicit_runtime_env_parameters(
            &self.package.runtime_domains,
            &self.package.global_runtime_deliveries,
            std::slice::from_ref(&normalized_ty),
            &[],
        )?;
        for env in &mut envs {
            env.ty = self.normalized_type(&env.ty)?;
            if self.instances.is_some()
                && let Some(id) = env.runtime_id
                && !self.runtime_domains.contains_key(&id)
                && let Some(domain) = self.package.runtime_domains.get(&id).cloned()
            {
                let normalized_domain = self.normalized_type(&domain)?;
                self.runtime_domains.insert(id, normalized_domain.clone());
                self.queue.push_back(Task::Type(normalized_domain));
            }
        }
        Ok(envs)
    }

    fn effective_closure_env_parameters(
        closure_envs: &[n::RuntimeEnvParameter],
        outer_envs: &[n::RuntimeEnvParameter],
        allowed: &BTreeSet<n::LocalId>,
    ) -> Vec<n::RuntimeEnvParameter> {
        let mut combined = closure_envs.to_vec();
        for ep in outer_envs {
            if !allowed.contains(&ep.binding) {
                continue;
            }
            let already =
                combined
                    .iter()
                    .any(|existing| match (existing.runtime_id, ep.runtime_id) {
                        (Some(a), Some(b)) => a == b,
                        (None, None) => existing.declaration == ep.declaration,
                        _ => false,
                    });
            if !already {
                combined.push(ep.clone());
            }
        }
        combined
    }

    fn walk_pruned_tracking_closures<F>(
        &mut self,
        expression: &mut n::Expr,
        action: &mut F,
    ) -> Result<(), String>
    where
        F: FnMut(&mut Self, &mut n::Expr) -> Result<bool, String>,
    {
        let mut fuel = self.fuel;
        let result = iir::visit::expression_mut_pruned(expression, &mut fuel, |expr, fuel| {
            self.fuel = *fuel;
            if let K::Closure {
                parameters,
                captures,
                body,
            } = &mut expr.kind
            {
                for capture in captures.iter_mut() {
                    if let Some(value) = &mut capture.value {
                        self.walk_pruned_tracking_closures(value, action)?;
                    }
                }
                let closure_envs = self.closure_env_parameters(&expr.ty)?;
                let mut allowed = Self::collect_closure_allowed_bindings(
                    parameters,
                    captures,
                    body,
                    &mut self.fuel,
                )?;
                allowed.extend(closure_envs.iter().map(|ep| ep.binding));
                self.active_closure_scopes.push(ClosureScope {
                    allowed,
                    env_parameters: closure_envs,
                });
                let res =
                    self.walk_pruned_tracking_closures(std::sync::Arc::make_mut(body), action);
                self.active_closure_scopes.pop();
                res?;
                *fuel = self.fuel;
                return Ok(false);
            }
            let cont = action(self, expr)?;
            *fuel = self.fuel;
            Ok(cont)
        });
        self.fuel = fuel.min(self.fuel);
        result
    }

    fn inner_call_mut(expr: &mut n::Expr) -> Option<&mut n::Expr> {
        if matches!(expr.kind, K::Call { .. }) {
            return Some(expr);
        }
        match &mut expr.kind {
            K::Block {
                result: Some(inner),
                ..
            }
            | K::CallPreparation {
                result: Some(inner),
                ..
            } => Self::inner_call_mut(inner),
            _ => None,
        }
    }

    fn target_env_parameters(
        &mut self,
        callee: &n::Expr,
    ) -> Result<Option<Vec<(n::RuntimeEnvParameter, Option<Term>)>>, String> {
        let (target_decl, target_args) = match &callee.kind {
            K::Function(id) => (*id, vec![]),
            K::FunctionInstance {
                declaration,
                arguments,
            } => (*declaration, arguments.clone()),
            K::TraitMethod {
                interface,
                interface_arguments,
                subject,
                member,
                method_arguments,
            } => {
                let instance = n::InterfaceInstance {
                    declaration: *interface,
                    arguments: interface_arguments.clone(),
                };
                let slot = self.interface(instance, subject.clone())?;
                let instance = self.output[slot].interface_instance();
                let subject = self.output[slot].subject.clone();
                let method =
                    self.specialize_method(slot, &instance, &subject, *member, method_arguments)?;
                (method.body, method.arguments)
            }
            _ => {
                if !callee.ty.is_comptime_callable()
                    && matches!(callee.ty.callable_signature(), Term::Function { .. })
                {
                    let envs = self.closure_env_parameters(&callee.ty)?;
                    return Ok(Some(
                        envs.into_iter()
                            .map(|env| {
                                let id = env.runtime_id.map(Term::Runtime);
                                (env, id)
                            })
                            .collect(),
                    ));
                }
                return Ok(None);
            }
        };
        if let Some(staged) = self
            .staged_functions
            .get(&OrderedFunctionKey::new(target_decl, &target_args))
        {
            if staged.phase != n::FunctionPhase::Runtime {
                return Ok(None);
            }
            return Ok(Some(
                staged
                    .interface
                    .env_parameters
                    .iter()
                    .cloned()
                    .map(|env| {
                        let id = env.runtime_id.map(Term::Runtime);
                        (env, id)
                    })
                    .collect(),
            ));
        }
        let target_fn = self
            .world
            .function_declaration(target_decl)
            .or_else(|| self.generated_functions.get(&target_decl));
        let Some(target_fn) = target_fn else {
            return Ok(None);
        };
        if target_fn.phase != n::FunctionPhase::Runtime {
            return Ok(None);
        }
        let domains = self
            .world
            .input_domains(&target_fn.type_parameters, &mut self.fuel)?;
        let frame =
            [
                nir::function_parameters::ordinary_frame(&target_fn.signature, &mut self.fuel)
                    .map_err(|e| e.to_string())?,
            ];
        let substitution = nir::DeclarationSubstitution::bounded_domains(
            &target_fn.type_parameters,
            &domains,
            &target_args,
            nir::DeclarationInputScope::ClosedInBody(&frame),
            &mut self.fuel,
        )
        .map_err(|e| e.to_string())?;
        let mut envs = Vec::with_capacity(target_fn.interface.env_parameters.len());
        let mut identities = Vec::with_capacity(target_fn.interface.env_parameters.len());
        for env in &target_fn.interface.env_parameters {
            let substituted = substitution
                .instantiate_bounded(
                    &Term::Rigid {
                        declaration: env.declaration,
                        sort: nir::Sort::Runtime,
                    },
                    &mut self.fuel,
                )
                .map_err(|e| e.to_string())?;
            let (declaration, runtime_id, identity) = match &substituted {
                Term::Runtime(id) => (env.declaration, Some(*id), Some(Term::Runtime(*id))),
                Term::RuntimeField { .. } => (env.declaration, None, Some(substituted.clone())),
                Term::Rigid {
                    declaration: next,
                    sort: nir::Sort::Runtime,
                } => (*next, env.runtime_id, env.runtime_id.map(Term::Runtime)),
                _ => (
                    env.declaration,
                    env.runtime_id,
                    env.runtime_id.map(Term::Runtime),
                ),
            };
            let ty = substitution
                .instantiate_bounded(&env.ty, &mut self.fuel)
                .map_err(|e| e.to_string())?;
            envs.push(n::RuntimeEnvParameter {
                declaration,
                runtime_id,
                binding: env.binding,
                ty,
            });
            identities.push(identity);
        }
        let implicit = nir::program::implicit_runtime_env_parameters(
            &self.package.runtime_domains,
            &self.package.global_runtime_deliveries,
            &target_args,
            &envs,
        )?;
        for env in implicit {
            let id = env.runtime_id.map(Term::Runtime);
            envs.push(env);
            identities.push(id);
        }
        let mut result = Vec::with_capacity(envs.len());
        for (mut env, identity) in envs.into_iter().zip(identities) {
            env.ty = self.normalized_type(&env.ty)?;
            result.push((env, identity));
        }
        Ok(Some(result))
    }

    fn deliver_env_requirement(
        &mut self,
        req: &n::RuntimeEnvParameter,
        identity: Option<&Term>,
        source: n::SourceRange,
        caller_env_parameters: &[n::RuntimeEnvParameter],
        caller_runtime_deliveries: &BTreeMap<nir::RuntimeId, n::Expr>,
        closure_allowed: Option<&BTreeSet<n::LocalId>>,
    ) -> Result<n::Expr, String> {
        if let Some(term @ Term::RuntimeField { .. }) = identity {
            let (root, fields) =
                nir::runtime_fields::path(term, &mut self.fuel).map_err(|e| e.to_string())?;
            let (root_decl, root_id, root_ty) = match root {
                Term::Runtime(id) => {
                    let Some(Term::Lift(inner)) = self.package.runtime_domains.get(id) else {
                        return Err(
                            "materialized call runtime projection root domain is missing".into(),
                        );
                    };
                    (
                        nir::DeclarationId {
                            package: nir::program::IMPLICIT_RUNTIME_ENV_PACKAGE,
                            local: id.local,
                        },
                        Some(*id),
                        (**inner).clone(),
                    )
                }
                Term::Rigid {
                    declaration,
                    sort: nir::Sort::Runtime,
                } => {
                    let ep = caller_env_parameters
                        .iter()
                        .find(|ep| ep.declaration == *declaration)
                        .ok_or("materialized call cannot deliver runtime environment parameter")?;
                    (*declaration, ep.runtime_id, ep.ty.clone())
                }
                _ => {
                    return Err(
                        "materialized call cannot deliver runtime environment parameter".into(),
                    );
                }
            };
            let root_req = n::RuntimeEnvParameter {
                declaration: root_decl,
                runtime_id: root_id,
                binding: req.binding,
                ty: root_ty,
            };
            let base = self.deliver_env_requirement(
                &root_req,
                root_id.map(Term::Runtime).as_ref(),
                source,
                caller_env_parameters,
                caller_runtime_deliveries,
                closure_allowed,
            )?;
            let mut delivered = nir::runtime_fields::address(
                base,
                &fields,
                source,
                &mut self.fuel,
                |ty, index, fuel| {
                    nir::runtime_fields::struct_field(ty, index, Some(self.package), &[], fuel)
                },
            )?;
            delivered.ty = self.normalized_type(&delivered.ty)?;
            let expected_ty = self.normalized_type(&req.ty)?;
            if delivered.ty != expected_ty {
                return Err("materialized call runtime environment type mismatch".into());
            }
            return Ok(delivered);
        }
        let mut delivered = if let Some(ep) = caller_env_parameters.iter().find(|ep| {
            let matches_id = match (req.runtime_id, ep.runtime_id) {
                (Some(req_id), Some(ep_id)) => req_id == ep_id,
                (None, _) => ep.declaration == req.declaration,
                (Some(_), None) => false,
            };
            matches_id && closure_allowed.is_none_or(|allowed| allowed.contains(&ep.binding))
        }) {
            n::Expr {
                source,
                ty: ep.ty.clone(),
                kind: K::Local(ep.binding),
            }
        } else if let Some(rt_id) = req.runtime_id {
            if let Some(expr) = caller_runtime_deliveries.get(&rt_id)
                && {
                    let free = nir::free_bindings::collect(expr, &mut self.fuel)
                        .map_err(|e| e.to_string())?;
                    closure_allowed.is_none_or(|allowed| free.iter().all(|b| allowed.contains(b)))
                }
            {
                let mut expr = expr.clone();
                expr.source = source;
                expr
            } else if let Some(expr) = self
                .global_runtime_deliveries
                .get(&rt_id)
                .or_else(|| self.package.global_runtime_deliveries.get(&rt_id))
            {
                let mut expr = expr.clone();
                expr.source = source;
                expr
            } else {
                return Err(
                    "materialized call cannot deliver runtime environment parameter".into(),
                );
            }
        } else {
            return Err("materialized call cannot deliver runtime environment parameter".into());
        };
        delivered.ty = self.normalized_type(&delivered.ty)?;
        let expected_ty = self.normalized_type(&req.ty)?;
        if delivered.ty != expected_ty {
            return Err("materialized call runtime environment type mismatch".into());
        }
        Ok(delivered)
    }

    fn deliver_missing_call_env_arguments(
        &mut self,
        expr: &mut n::Expr,
        caller_env_parameters: &[n::RuntimeEnvParameter],
        caller_runtime_deliveries: &BTreeMap<nir::RuntimeId, n::Expr>,
        closure_allowed: Option<&BTreeSet<n::LocalId>>,
    ) -> Result<(), String> {
        let mut fuel = self.fuel;
        let result = iir::visit::expression_mut_pruned(expr, &mut fuel, |node, fuel| {
            self.fuel = *fuel;
            if let K::Closure {
                parameters,
                captures,
                body,
            } = &mut node.kind
            {
                for capture in captures.iter_mut() {
                    if let Some(value) = &mut capture.value {
                        self.deliver_missing_call_env_arguments(
                            value,
                            caller_env_parameters,
                            caller_runtime_deliveries,
                            closure_allowed,
                        )?;
                    }
                }
                let closure_envs = self.closure_env_parameters(&node.ty)?;
                let mut allowed = Self::collect_closure_allowed_bindings(
                    parameters,
                    captures,
                    body,
                    &mut self.fuel,
                )?;
                allowed.extend(closure_envs.iter().map(|ep| ep.binding));
                let combined_envs = Self::effective_closure_env_parameters(
                    &closure_envs,
                    caller_env_parameters,
                    &allowed,
                );
                self.deliver_missing_call_env_arguments(
                    std::sync::Arc::make_mut(body),
                    &combined_envs,
                    caller_runtime_deliveries,
                    Some(&allowed),
                )?;
                *fuel = self.fuel;
                return Ok(false);
            }
            let call_info = if let K::Call {
                callee,
                env_arguments,
                ..
            } = &node.kind
            {
                self.target_env_parameters(callee)?
                    .map(|envs| (envs, env_arguments.len(), callee.source))
            } else {
                None
            };
            if let Some((target_envs, existing_len, call_source)) = call_info {
                if existing_len > target_envs.len() {
                    return Err("materialized call has excess runtime environment arguments".into());
                }
                if existing_len < target_envs.len() {
                    let mut extra = Vec::with_capacity(target_envs.len() - existing_len);
                    for (req, identity) in &target_envs[existing_len..] {
                        extra.push(self.deliver_env_requirement(
                            req,
                            identity.as_ref(),
                            call_source,
                            caller_env_parameters,
                            caller_runtime_deliveries,
                            closure_allowed,
                        )?);
                    }
                    if let K::Call { env_arguments, .. } = &mut node.kind {
                        env_arguments.extend(extra);
                    }
                }
            }
            *fuel = self.fuel;
            Ok(true)
        });
        self.fuel = fuel.min(self.fuel);
        result
    }

    fn deliver_call_env_slice(
        &mut self,
        call: &mut n::Expr,
        reqs: &[n::RuntimeEnvParameter],
    ) -> Result<(), String> {
        if reqs.is_empty() {
            return Ok(());
        }
        let call_source = match Self::inner_call_mut(call) {
            Some(inner) => match &inner.kind {
                K::Call { callee, .. } => callee.source,
                _ => unreachable!(),
            },
            None => {
                return Err("staged call result lacks a call node for runtime environments".into());
            }
        };
        let active_env = self.active_caller_env.clone();
        let (outer_envs, caller_deliveries) = match &active_env {
            Some((envs, deliveries)) => (envs.as_slice(), deliveries),
            None => (&[][..], &BTreeMap::new()),
        };
        let closure_scope = self.active_closure_scopes.last().cloned();
        let combined_envs;
        let (caller_envs, closure_allowed) = match &closure_scope {
            Some(scope) => {
                combined_envs = Self::effective_closure_env_parameters(
                    &scope.env_parameters,
                    outer_envs,
                    &scope.allowed,
                );
                (combined_envs.as_slice(), Some(&scope.allowed))
            }
            None => (outer_envs, None),
        };
        let mut delivered = Vec::with_capacity(reqs.len());
        for req in reqs {
            delivered.push(self.deliver_env_requirement(
                req,
                req.runtime_id.map(Term::Runtime).as_ref(),
                call_source,
                caller_envs,
                caller_deliveries,
                closure_allowed,
            )?);
        }
        let inner = Self::inner_call_mut(call)
            .ok_or("staged call result lacks a call node for runtime environments")?;
        if let K::Call { env_arguments, .. } = &mut inner.kind {
            env_arguments.extend(delivered);
        }
        Ok(())
    }

    fn deliver_staged_call_envs(
        &mut self,
        call: &mut n::Expr,
        env_params: &[n::RuntimeEnvParameter],
    ) -> Result<(), String> {
        let existing_len = match Self::inner_call_mut(call) {
            Some(inner) => match &inner.kind {
                K::Call { env_arguments, .. } => env_arguments.len(),
                _ => unreachable!(),
            },
            None => return Ok(()),
        };
        if existing_len < env_params.len() {
            self.deliver_call_env_slice(call, &env_params[existing_len..])?;
        }
        Ok(())
    }

    fn normalized_capability(
        &mut self,
        capability: &n::TraitRequirement,
    ) -> Result<n::TraitRequirement, String> {
        Ok(n::TraitRequirement {
            interface: capability.interface,
            subject: self.normalized_type(&capability.subject)?,
            interface_arguments: self.normalized_interface_arguments(
                capability.interface,
                &capability.subject,
                &capability.interface_arguments,
            )?,
        })
    }

    fn normalized_predicate(
        &mut self,
        predicate: &n::TypePredicate,
        depth: usize,
    ) -> Result<n::TypePredicate, String> {
        self.tick(depth)?;
        use n::TypePredicate as P;
        Ok(match predicate {
            P::Bool(value) => P::Bool(*value),
            P::Trait(requirement) => P::Trait(self.normalized_capability(requirement)?),
            P::Equal(a, b) => P::Equal(self.normalized_type(a)?, self.normalized_type(b)?),
            P::IntLe(a, b) => P::IntLe(a.clone(), b.clone()),
            P::Kind(ty, kind) => P::Kind(self.normalized_type(ty)?, *kind),
            P::NotSized(ty) => P::NotSized(self.normalized_type(ty)?),
            P::HasField { subject, field } => P::HasField {
                subject: self.normalized_type(subject)?,
                field: if field.sort() == nir::Sort::Type {
                    self.normalized_type(field)?
                } else {
                    field.clone()
                },
            },
            P::InUniverse(ty, universe) => P::InUniverse(self.normalized_type(ty)?, *universe),
            P::Qualified(ty, qualifier) => P::Qualified(self.normalized_type(ty)?, *qualifier),
            P::HasSlot { subject, slot } => P::HasSlot {
                subject: self.normalized_type(subject)?,
                slot: slot.clone(),
            },
            P::Matches {
                domain,
                subject,
                pattern,
            } => P::Matches {
                domain: *domain,
                subject: if subject.sort() == nir::Sort::Type {
                    self.normalized_type(subject)?
                } else {
                    subject.clone()
                },
                pattern: self.normalized_match_pattern(pattern, depth + 1)?,
            },
            P::Compatible {
                domain,
                left,
                right,
            } => P::Compatible {
                domain: *domain,
                left: if left.sort() == nir::Sort::Type {
                    self.normalized_type(left)?
                } else {
                    left.clone()
                },
                right: if right.sort() == nir::Sort::Type {
                    self.normalized_type(right)?
                } else {
                    right.clone()
                },
            },
            P::Subtype { sub, sup } => P::Subtype {
                sub: self.normalized_type(sub)?,
                sup: self.normalized_type(sup)?,
            },
            P::BvUnsignedLe { left, right, width } => P::BvUnsignedLe {
                left: left.clone(),
                right: right.clone(),
                width: *width,
            },
            P::BvSignedLe { left, right, width } => P::BvSignedLe {
                left: left.clone(),
                right: right.clone(),
                width: *width,
            },
            P::HasHeadShape { subject, head } => P::HasHeadShape {
                subject: self.normalized_type(subject)?,
                head: *head,
            },
            P::IntCongruent {
                term,
                remainder,
                modulus,
            } => P::IntCongruent {
                term: term.clone(),
                remainder: *remainder,
                modulus: *modulus,
            },
            P::RowContains { kind, row, label } => {
                let label = match label {
                    nir::RowLabel::Error(ty) => nir::RowLabel::Error(self.normalized_type(ty)?),
                    nir::RowLabel::Effect(op) => {
                        if op.arguments.len() > self.fuel {
                            return Err("IIR predicate normalization budget exhausted".into());
                        }
                        nir::RowLabel::Effect(nir::effects::Operation {
                            declaration: op.declaration,
                            arguments: op
                                .arguments
                                .iter()
                                .map(|arg| {
                                    if arg.sort() == nir::Sort::Type {
                                        self.normalized_type(arg)
                                    } else {
                                        Ok(arg.clone())
                                    }
                                })
                                .collect::<Result<_, _>>()?,
                        })
                    }
                };
                P::RowContains {
                    kind: *kind,
                    row: self.normalized_type(row)?,
                    label,
                }
            }
            P::RowSubset { kind, left, right } => P::RowSubset {
                kind: *kind,
                left: self.normalized_type(left)?,
                right: self.normalized_type(right)?,
            },
            P::RowDisjoint { kind, left, right } => P::RowDisjoint {
                kind: *kind,
                left: self.normalized_type(left)?,
                right: self.normalized_type(right)?,
            },
            P::PredicateCall {
                definition,
                arguments,
            } => {
                if arguments.len() > self.fuel {
                    return Err("IIR predicate normalization budget exhausted".into());
                }
                P::PredicateCall {
                    definition: *definition,
                    arguments: arguments
                        .iter()
                        .map(|arg| {
                            if arg.sort() == nir::Sort::Type {
                                self.normalized_type(arg)
                            } else {
                                Ok(arg.clone())
                            }
                        })
                        .collect::<Result<_, _>>()?,
                }
            }
            P::Not(inner) => P::Not(Box::new(self.normalized_predicate(inner, depth + 1)?)),
            P::And(items) | P::Or(items) => {
                if items.len() > self.fuel {
                    return Err("IIR predicate normalization budget exhausted".into());
                }
                let items = items
                    .iter()
                    .map(|p| self.normalized_predicate(p, depth + 1))
                    .collect::<Result<_, _>>()?;
                if matches!(predicate, P::And(_)) {
                    P::And(items)
                } else {
                    P::Or(items)
                }
            }
        })
    }

    fn normalized_match_pattern(
        &mut self,
        pattern: &nir::MatchPattern,
        depth: usize,
    ) -> Result<nir::MatchPattern, String> {
        self.tick(depth)?;
        Ok(match pattern {
            nir::MatchPattern::Wild => nir::MatchPattern::Wild,
            nir::MatchPattern::Head(head) => nir::MatchPattern::Head(*head),
            nir::MatchPattern::Exact(term) => {
                nir::MatchPattern::Exact(if term.sort() == nir::Sort::Type {
                    self.normalized_type(term)?
                } else {
                    term.clone()
                })
            }
            nir::MatchPattern::Tuple(items) => {
                if items.len() > self.fuel {
                    return Err("IIR predicate normalization budget exhausted".into());
                }
                nir::MatchPattern::Tuple(
                    items
                        .iter()
                        .map(|item| self.normalized_match_pattern(item, depth + 1))
                        .collect::<Result<_, _>>()?,
                )
            }
            nir::MatchPattern::Or(items) => {
                if items.len() > self.fuel {
                    return Err("IIR predicate normalization budget exhausted".into());
                }
                nir::MatchPattern::Or(
                    items
                        .iter()
                        .map(|item| self.normalized_match_pattern(item, depth + 1))
                        .collect::<Result<_, _>>()?,
                )
            }
        })
    }

    fn admit_nominal_index(&mut self, input: &Term) -> Result<bool, String> {
        let Term::NominalValue { ty, .. } = input else {
            return Ok(false);
        };
        let Term::Nominal { declaration, .. } = ty.as_ref() else {
            return Err("nominal value index has no nominal domain".into());
        };
        nir::validate_declaration_arguments_with_collections_in(
            &[*declaration],
            std::slice::from_ref(ty.as_ref()),
            std::slice::from_ref(input),
            &mut self.fuel,
            |ty, variant, fuel| {
                nir::normal_forms::query_value_fields(
                    self.world.scope().declaration_source().package(),
                    ty,
                    variant,
                    fuel,
                )
            },
            |_, _, _| false,
            |domain, fuel| {
                nir::normal_forms::list_element_budgeted(
                    self.world.scope().declaration_source().package(),
                    domain,
                    fuel,
                )
            },
            self.package.target,
        )
        .map_err(|e| e.to_string())?;
        Ok(true)
    }

    fn normalized_interface_input(&mut self, input: &Term) -> Result<Term, String> {
        if input.sort() == nir::Sort::Type {
            return self.normalized_type(input);
        }
        crate::associated::charge_projection_copy(input, &mut self.fuel)?;
        input.check_scope(&[]).map_err(|e| e.to_string())?;
        if self.admit_nominal_index(input)? || input.is_structural_index_value() {
            return Ok(input.clone());
        }
        let names = PackageSurfaceNames(self.package);
        Err(format!(
            "interface value input normalization requires domain evidence: {}",
            nir::surface_fmt::fmt_term(input, &names)
        ))
    }

    fn retain_associated_supply(
        &mut self,
        slot: usize,
        member: Id,
        depth: usize,
        comptime: bool,
    ) -> Result<(), String> {
        use nir::associated_initializers::AssociatedSelection;
        // Mark the demand before following code that can read the same member.
        // The builder owns this set and drops it with all output on failure.
        if !self.associated_demands.insert((slot, member)) {
            return Ok(());
        }
        let row = &self.output[slot];
        let interface = row.interface_instance();
        let subject = row.subject.clone();
        let supply = self
            .associated_value_plan(&interface, member, &subject)?
            .supply;
        self.expr(supply.expression(), depth, comptime)?;
        let output = &mut self.output[slot];
        match supply {
            AssociatedSelection::Completed(value) => {
                output.associated.push((member, value.into_expression()))
            }
            AssociatedSelection::Initializer(template) => {
                output.associated_initializers.push((member, template))
            }
        }
        Ok(())
    }

    fn associated_value_plan(
        &mut self,
        interface: &n::InterfaceInstance,
        member: Id,
        subject: &Term,
    ) -> Result<crate::associated::AssociatedValueResolution, String> {
        let mut budget = Budget {
            steps: self.fuel,
            ..self.budget
        };
        let selected = self
            .world
            .scope()
            .clone()
            .prepare_associated_member(interface, member, subject, &mut budget)
            .and_then(|selected| selected.read_in_source(&mut budget))
            .and_then(|read| match read {
                associated::AssociatedRead::Ready(value) => Ok(value),
                associated::AssociatedRead::NeedsSource(_) => {
                    Err("selected implementation has no associated value".into())
                }
            });
        self.fuel = budget.steps;
        selected.map_err(String::from)
    }

    fn normalized_type(&mut self, ty: &Term) -> Result<Term, String> {
        if matches!(ty, Term::Primitive(_)) {
            self.fuel = self
                .fuel
                .checked_sub(2)
                .ok_or("associated type normalization budget exhausted")?;
            return Ok(ty.clone());
        }
        if self.instances.is_none() {
            return self
                .world
                .normalized_type(ty, self.budget, &mut self.fuel)
                .map_err(Into::into);
        }
        let preseed = self
            .snapshot_preseed
            .as_ref()
            .map(staged::OwnedSnapshotPreseed::as_ref);
        let mut host = staged::type_initializer_host(
            self.expansion,
            &mut self.invocation_snapshot,
            preseed,
        );
        self.world
            .normalized_type_with_host(ty, self.budget, &mut self.fuel, Some(&mut host))
            .map_err(Into::into)
    }

    fn dispatch_type_view(&mut self, term: &Term) -> Result<Term, String> {
        let mut budget = Budget {
            steps: self.fuel,
            ..self.budget
        };
        let view = self
            .world
            .capabilities()
            .dispatch_type_view_metered(term, &mut budget);
        self.fuel = budget.steps;
        Ok(self.retain_type_dependencies(view?))
    }

    fn staging_term_view(&mut self, term: &Term) -> Result<Term, String> {
        let mut budget = Budget {
            steps: self.fuel,
            ..self.budget
        };
        let world = self.world.capabilities();
        let view = if self.instances.is_some() {
            let preseed = self
                .snapshot_preseed
                .as_ref()
                .map(staged::OwnedSnapshotPreseed::as_ref);
            let mut host = staged::type_initializer_host(
                self.expansion,
                &mut self.invocation_snapshot,
                preseed,
            );
            self.world
                .scoped_type_with_host(term, &mut budget, &mut self.staging_views, &mut host)
        } else {
            world.staged_dispatch_type_view_cached_metered(
                term,
                &mut budget,
                &mut self.staging_views,
            )
        };
        self.fuel = budget.steps;
        Ok(self.retain_type_dependencies(view?))
    }

    fn retain_type_dependencies(
        &mut self,
        view: crate::associated::AssociatedTypeNormalization,
    ) -> Term {
        self.queue.extend(
            view.initializer_dependencies
                .into_iter()
                .filter(|ty| !self.types.contains(&OrderedTerm(ty.clone())))
                .map(Task::Type),
        );
        view.value
    }

    fn staging_type_view(&mut self, ty: &Term) -> Result<Term, String> {
        if matches!(ty, Term::Primitive(_)) {
            self.fuel = self
                .fuel
                .checked_sub(1)
                .ok_or("associated type normalization budget exhausted")?;
            return Ok(ty.clone());
        }
        // The annotation walker also visits complete interface identity inputs.
        if ty.sort() != nir::Sort::Type {
            // This walker also visits invocation identity inputs. Preserve
            // values for their domain-aware staging checks; an annotation view
            // must not submit them to the associated-Type normalizer or impose
            // the narrower trait-index representation rules on them.
            crate::associated::charge_projection_copy(ty, &mut self.fuel)?;
            return Ok(ty.clone());
        }
        self.staging_term_view(ty)
    }

    fn retain_staged_associated_types(&mut self, root: &Term) -> Result<(), String> {
        let mut pending = vec![(root, 0usize)];
        while let Some((node, depth)) = pending.pop() {
            self.tick(depth)?;
            if let Term::ComptimeCall(call) = node
                && node.check_scope(&[]).is_ok()
            {
                let mut normalized_type_arguments = Vec::with_capacity(call.type_arguments.len());
                for argument in &call.type_arguments {
                    normalized_type_arguments.push(self.staging_type_view(argument)?);
                }
                let mut normalized_arguments = Vec::with_capacity(call.arguments.len());
                for argument in &call.arguments {
                    normalized_arguments.push(self.staging_type_view(argument)?);
                }
                let key = Term::ComptimeCall(Box::new(nir::ComptimeCall {
                    declaration: call.declaration,
                    type_arguments: normalized_type_arguments,
                    arguments: normalized_arguments,
                    ty: self.staging_type_view(&call.ty)?,
                }));
                crate::associated::charge_projection_copy(&key, &mut self.fuel)?;
                self.queue.push_back(Task::Type(key));
            } else if let Some((origin, arguments, subject, call_arguments)) = match node {
                Term::AssociatedType {
                    origin,
                    arguments,
                    subject,
                } => Some((origin.as_ref(), arguments, subject.as_ref(), None)),
                Term::AssociatedTypeCall(call) => Some((
                    &call.origin,
                    &call.arguments,
                    &call.subject,
                    Some(&call.call_arguments),
                )),
                _ => None,
            } && node.check_scope(&[]).is_ok()
            {
                if self.world.assumptions().is_empty() {
                    crate::associated::charge_projection_copy(node, &mut self.fuel)?;
                    self.queue.push_back(Task::Type(node.clone()));
                    continue;
                }
                let normalized_subject = self.staging_type_view(subject)?;
                let mut normalized_arguments = Vec::with_capacity(arguments.len());
                for argument in arguments {
                    normalized_arguments.push(self.staging_type_view(argument)?);
                }
                let key = if let Some(call_arguments) = call_arguments {
                    let mut normalized_call_arguments = Vec::with_capacity(call_arguments.len());
                    for argument in call_arguments {
                        normalized_call_arguments.push(self.staging_type_view(argument)?);
                    }
                    Term::AssociatedTypeCall(Box::new(nir::AssociatedTypeCall {
                        origin: origin.clone(),
                        arguments: normalized_arguments,
                        subject: normalized_subject,
                        call_arguments: normalized_call_arguments,
                    }))
                } else {
                    Term::AssociatedType {
                        origin: Box::new(origin.clone()),
                        arguments: normalized_arguments,
                        subject: Box::new(normalized_subject),
                    }
                };
                if self
                    .staging_views
                    .get(&key)
                    .is_some_and(|resolved| resolved != &key)
                {
                    crate::associated::charge_projection_copy(&key, &mut self.fuel)?;
                    self.queue.push_back(Task::Type(key));
                }
            }
            node.visit_children(|child| {
                pending.push((child, depth + 1));
                Ok::<_, String>(())
            })?;
        }
        Ok(())
    }

    fn ty(&mut self, ty: Term) -> Result<(), String> {
        if !self.types.insert(OrderedTerm(ty.clone())) {
            return Ok(());
        }
        if self.instances.is_none()
            && matches!(&ty,Term::Function {parameters,..}
                if parameters.iter().any(|parameter|parameter.sort!=nir::Sort::Runtime))
        {
            // Do not enqueue a dependent child outside the telescope that
            // binds it. Validate the complete retained callable view instead;
            // concrete dependency closure runs after invocation input staging.
            self.staging_type_view(&ty)?;
            self.retain_staged_associated_types(&ty)?;
            return Ok(());
        }
        if self.instances.is_some() {
            iir::completed_dependencies(&ty, &self.runtime_bindings, &mut self.fuel)?;
            if let Term::Runtime(id) = &ty
                && !self.runtime_domains.contains_key(id)
                && let Some(domain) = self.package.runtime_domains.get(id).cloned()
            {
                let normalized = self.normalized_type(&domain)?;
                self.runtime_domains.insert(*id, normalized.clone());
                self.queue.push_back(Task::Type(normalized));
            }
        } else if let Term::Nominal { arguments, .. } = &ty {
            let selected = self.dispatch_type_view(&ty)?;
            if selected != ty {
                // Keep projection evidence as a dependency, but instantiate
                // nominal field/formation contracts with the selected inputs.
                self.queue.extend(arguments.iter().cloned().map(Task::Type));
                self.queue.push_back(Task::Type(selected));
                return Ok(());
            }
        }
        let mut children = Vec::new();
        match &ty {
            Term::MethodValue(method) => {
                let slot = self.interface(method.interface.clone(), method.subject.clone())?;
                let interface = self.output[slot].interface_instance();
                let subject = self.output[slot].subject.clone();
                let selected = self.specialize_method(
                    slot,
                    &interface,
                    &subject,
                    method.member,
                    &method.method_arguments,
                )?;
                if self.instances.is_some() {
                    let contract = self
                        .interface_contracts
                        .iter()
                        .find(|c| c.interface == interface && c.subject == subject)
                        .and_then(|c| {
                            c.methods.iter().find(|m| {
                                m.declaration == method.member
                                    && m.type_arguments == method.method_arguments
                            })
                        })
                        .ok_or("frozen method has no retained contract")?;
                    let signature = contract.signature.ordinary().map_err(|e| e.to_string())?;
                    nir::type_computations::charge_term(signature, &mut self.fuel)
                        .map_err(|e| e.to_string())?;
                    let signature = signature.clone();
                    if signature.is_comptime_callable() {
                        return Err("frozen runtime method has a comptime signature".into());
                    }
                    if matches!(signature.callable_signature(), Term::Function { parameters, .. }
                        if parameters.iter().any(|p| p.sort != nir::Sort::Runtime))
                    {
                        self.frozen_methods.push(n::Expr {
                            source: n::SourceRange { start: 0, end: 0 },
                            ty: signature,
                            kind: K::TraitMethod {
                                interface: interface.declaration,
                                interface_arguments: interface.arguments,
                                subject,
                                member: method.member,
                                method_arguments: method.method_arguments.clone(),
                            },
                        });
                    }
                    self.queue.push_back(Task::Type(Term::FunctionValue {
                        declaration: selected.body,
                        arguments: selected.arguments,
                    }));
                }
                children.extend(method.terms().cloned());
            }
            Term::FunctionValue {
                declaration,
                arguments,
            } => {
                // A callable inside a type identity is data. Validate its
                // declaration and obligations without materializing its body.
                let signature = self
                    .world
                    .callable_signature(*declaration, arguments, &[], &mut self.fuel)
                    .map_err(|error| format!("IIR callable identity: {error}"))?
                    .ok_or("IIR callable identity has no declaration evidence")?;
                // An unapplied NF head carries a public telescope. Its clauses
                // are supplied and checked only when the head is applied.
                if !signature.is_normal_form_callable()
                    && let Some(function) = self.world.function_formation(*declaration)
                {
                    let domains = self
                        .world
                        .input_domains(function.parameters, &mut self.fuel)?;
                    let substitution = nir::DeclarationSubstitution::bounded(
                        function.parameters,
                        &domains,
                        arguments,
                        &[],
                        &mut self.fuel,
                    )
                    .map_err(|e| e.to_string())?;
                    self.callable_formation(function, &substitution)?;
                }
                // Only concrete IIR publishes immutable callable evidence.
                // Annotation and dispatch exploration may still contain binders.
                if self.instances.is_some() {
                    let signature = self.normalized_type(&signature)?;
                    nir::type_computations::charge_term(&signature, &mut self.fuel)
                        .map_err(|e| e.to_string())?;
                    children.push(signature.clone());
                    self.callable_identities.push(iir::CallableIdentity::intern(
                        iir::InstanceKey {
                            declaration: *declaration,
                            arguments: arguments.clone().into(),
                        },
                        signature,
                        &mut self.type_cores,
                        &mut self.fuel,
                    )?);
                } else {
                    children.push(signature);
                }
                children.extend(arguments.iter().cloned());
            }
            Term::Nominal {
                declaration,
                arguments,
            } => {
                children.extend(arguments.iter().cloned());
                let scope = self.world.scope().clone();
                let package = scope.declaration_source().package();
                let base_enum_count = self.package.enums.len();
                let struct_hit = self.indexes.struct_def(package, *declaration);
                let enum_hit = if struct_hit.is_none() {
                    self.indexes.enum_def(package, *declaration).or_else(|| {
                        if package.enums.len() > base_enum_count {
                            package.enums[base_enum_count..]
                                .iter()
                                .find(|e| e.declaration == *declaration)
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };
                let newtype_hit = if struct_hit.is_none() && enum_hit.is_none() {
                    self.indexes.newtype_def(package, *declaration)
                } else {
                    None
                };
                if let Some(s) = struct_hit {
                    if self.instances.is_some() {
                        self.world.with_admission_queries(|queries| {
                            nir::admit_declaration_inputs(
                                &s.type_parameters,
                                &s.parameter_types,
                                arguments,
                                nir::DeclarationInputScope::Caller(&[]),
                                0,
                                &mut self.fuel,
                                queries,
                            )
                            .map_err(|failure| failure.reason)
                        })?;
                    }
                    let substitution = nir::DeclarationSubstitution::bounded(
                        &s.type_parameters,
                        &s.parameter_types,
                        arguments,
                        &[],
                        &mut self.fuel,
                    )
                    .map_err(|e| e.to_string())?;
                    self.formation_requirements(&s.requirements, &substitution)?;
                    let fields = if self.instances.is_some() {
                        let mut definition = s
                            .instantiate_definition_bounded(arguments, &[], &mut self.fuel)
                            .map_err(|e| e.to_string())?;
                        for (_, field) in &mut definition.fields {
                            *field = self.normalized_type(field)?;
                        }
                        for capability in &mut definition.capabilities {
                            *capability = self.normalized_capability(capability)?;
                        }
                        for requirement in &mut definition.requirements {
                            *requirement = self.normalized_predicate(requirement, 0)?;
                        }
                        let fields = definition
                            .fields
                            .iter()
                            .map(|(_, field)| {
                                nir::copy_budget::clone_term(field, &mut self.fuel).map_err(|e| {
                                    format!(
                                        "nominal dependency copy budget: {}",
                                        fmt_copy_budget(e)
                                    )
                                })
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        if definition.packed == nir::program::PackedMode::Bit {
                            validate_materialized_bit_packed_struct(
                                &definition,
                                &fields,
                                package,
                                &self.nominals,
                                &mut self.fuel,
                            )?;
                        }
                        self.nominals.push(iir::NominalInstance {
                            ty: ty.clone(),
                            definition: iir::NominalDefinition::Struct(definition),
                        });
                        fields
                    } else {
                        s.instantiate_stored_fields(arguments, &[], &mut self.fuel)
                            .map_err(|e| e.to_string())?
                    };

                    for cap in &s.capabilities {
                        let cap = substitution
                            .instantiate_requirement_bounded(cap, &mut self.fuel)
                            .map_err(|e| e.to_string())?;
                        self.queue
                            .push_back(Task::Interface(cap.interface_instance(), cap.subject));
                    }
                    children.extend(fields);
                } else if let Some(e) = enum_hit {
                    if self.instances.is_some() {
                        self.world.with_admission_queries(|queries| {
                            nir::admit_declaration_inputs(
                                &e.type_parameters,
                                &e.parameter_types,
                                arguments,
                                nir::DeclarationInputScope::Caller(&[]),
                                0,
                                &mut self.fuel,
                                queries,
                            )
                            .map_err(|failure| failure.reason)
                        })?;
                    }
                    let substitution = nir::DeclarationSubstitution::bounded(
                        &e.type_parameters,
                        &e.parameter_types,
                        arguments,
                        &[],
                        &mut self.fuel,
                    )
                    .map_err(|e| e.to_string())?;
                    self.formation_requirements(&e.requirements, &substitution)?;
                    let fields = if self.instances.is_some() {
                        let mut definition = e
                            .instantiate_definition_bounded(arguments, &[], &mut self.fuel)
                            .map_err(|e| e.to_string())?;
                        for variant in &mut definition.variants {
                            for field in &mut variant.fields {
                                *field = self.normalized_type(field)?;
                            }
                        }
                        for capability in &mut definition.capabilities {
                            *capability = self.normalized_capability(capability)?;
                        }
                        for requirement in &mut definition.requirements {
                            *requirement = self.normalized_predicate(requirement, 0)?;
                        }
                        let fields = definition
                            .variants
                            .iter()
                            .flat_map(|variant| &variant.fields)
                            .map(|field| {
                                nir::copy_budget::clone_term(field, &mut self.fuel).map_err(|e| {
                                    format!(
                                        "nominal dependency copy budget: {}",
                                        fmt_copy_budget(e)
                                    )
                                })
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        self.nominals.push(iir::NominalInstance {
                            ty: ty.clone(),
                            definition: iir::NominalDefinition::Enum(definition),
                        });
                        fields
                    } else {
                        e.instantiate_stored_fields(arguments, &[], &mut self.fuel)
                            .map_err(|e| e.to_string())?
                    };

                    for cap in &e.capabilities {
                        let cap = substitution
                            .instantiate_requirement_bounded(cap, &mut self.fuel)
                            .map_err(|e| e.to_string())?;
                        self.queue
                            .push_back(Task::Interface(cap.interface_instance(), cap.subject));
                    }
                    children.extend(fields);
                } else if let Some(n) = newtype_hit {
                    // Dispatch preparation retains generic identities. Closed
                    // value admission belongs to concrete materialization, as
                    // for struct and enum; invocation checks scoped evidence.
                    if self.instances.is_some() {
                        self.world.with_admission_queries(|queries| {
                            n.admit_arguments_in_scope(arguments, &[], &mut self.fuel, queries)
                        })?;
                    }
                    let substitution = nir::DeclarationSubstitution::bounded(
                        &n.type_parameters,
                        &n.parameter_types,
                        arguments,
                        &[],
                        &mut self.fuel,
                    )
                    .map_err(|e| e.to_string())?;
                    self.formation_requirements(&n.requirements, &substitution)?;
                    let representation = if self.instances.is_some() {
                        let mut definition = n
                            .instantiate_definition_bounded(arguments, &[], &mut self.fuel)
                            .map_err(|e| e.to_string())?;
                        definition.representation =
                            self.normalized_type(&definition.representation)?;
                        for capability in &mut definition.capabilities {
                            *capability = self.normalized_capability(capability)?;
                        }
                        for requirement in &mut definition.requirements {
                            *requirement = self.normalized_predicate(requirement, 0)?;
                        }
                        let representation = nir::copy_budget::clone_term(
                            &definition.representation,
                            &mut self.fuel,
                        )
                        .map_err(|e| {
                            format!("nominal dependency copy budget: {}", fmt_copy_budget(e))
                        })?;
                        self.nominals.push(iir::NominalInstance {
                            ty: ty.clone(),
                            definition: iir::NominalDefinition::Newtype(definition),
                        });
                        representation
                    } else {
                        n.representation_budgeted(arguments, &[], &mut self.fuel)
                            .map_err(|e| e.to_string())?
                    };
                    for cap in &n.capabilities {
                        let cap = substitution
                            .instantiate_requirement_bounded(cap, &mut self.fuel)
                            .map_err(|e| e.to_string())?;
                        self.queue
                            .push_back(Task::Interface(cap.interface_instance(), cap.subject));
                    }
                    children.push(representation);
                } else if self.instances.is_some() {
                    return Err("IIR nominal type has no declaration".into());
                }
            }
            Term::NormalForm {
                head, arguments, ..
            } => {
                if self.instances.is_some() {
                    let descriptor = self
                        .package
                        .normal_forms
                        .iter()
                        .find(|h| h.declaration == *head)
                        .ok_or("IIR normal-form type has no head declaration")?;
                    self.world
                        .with_admission_queries(|queries| {
                            descriptor.check_arguments(arguments, &[], &mut self.fuel, queries)
                        })
                        .map_err(|e| format!("IIR normal-form inputs: {e}"))?;

                    self.fuel = self
                        .fuel
                        .checked_sub(descriptor.parameters.len())
                        .ok_or("normal-form parameter budget exhausted")?;
                    let parameters: Vec<_> = descriptor
                        .parameters
                        .iter()
                        .map(|p| p.declaration)
                        .collect();
                    let domains = descriptor
                        .parameters
                        .iter()
                        .map(|p| {
                            nir::copy_budget::clone_term(&p.ty, &mut self.fuel).map_err(|e| {
                                format!("normal-form domain copy budget: {}", fmt_copy_budget(e))
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    let substitution = nir::DeclarationSubstitution::bounded(
                        &parameters,
                        &domains,
                        arguments,
                        &[],
                        &mut self.fuel,
                    )
                    .map_err(|e| e.to_string())?;
                    self.formation_requirements(&descriptor.requirements, &substitution)?;
                }
                children.extend(arguments.iter().cloned());
            }
            Term::AssociatedType {
                origin,
                arguments,
                subject,
            } => {
                if self.instances.is_some() {
                    return Err("IIR requires associated type projection resolution".into());
                }
                let normalized = self.dispatch_type_view(&ty)?;
                let interface = n::InterfaceInstance {
                    declaration: origin.interface,
                    arguments: arguments.clone(),
                };
                let slot = self.interface(interface, (**subject).clone())?;
                self.retain_associated_supply(slot, origin.member, 0, true)?;
                if normalized != ty {
                    children.push(normalized);
                }
                children.extend(arguments.iter().cloned());
                children.push((**subject).clone());
            }
            Term::AssociatedTypeCall(call) => {
                if self.instances.is_some() {
                    return Err("IIR requires associated type call resolution".into());
                }
                let normalized = self.dispatch_type_view(&ty)?;
                let interface = n::InterfaceInstance {
                    declaration: call.origin.interface,
                    arguments: call.arguments.clone(),
                };
                let slot = self.interface(interface, call.subject.clone())?;
                self.retain_associated_supply(slot, call.origin.member, 0, true)?;
                if normalized != ty {
                    children.push(normalized);
                }
                children.extend(call.arguments.iter().cloned());
                children.extend(call.call_arguments.iter().cloned());
                children.push(call.subject.clone());
            }
            Term::ComptimeCall(call) => {
                if self.instances.is_some() {
                    return Err("IIR requires comptime call resolution".into());
                }
                if ty.sort() == nir::Sort::Type {
                    let normalized = self.dispatch_type_view(&ty)?;
                    if normalized != ty {
                        children.push(normalized);
                    }
                }
                children.extend(call.type_arguments.iter().cloned());
                children.extend(call.arguments.iter().cloned());
                children.push(call.ty.clone());
            }
            Term::DeferredErrorResult { errors, result } => {
                if self.instances.is_some() {
                    return Err("IIR requires deferred error result resolution".into());
                }
                let normalized = self.dispatch_type_view(&ty)?;
                if normalized != ty {
                    children.push(normalized);
                }
                children.push((**errors).clone());
                children.push((**result).clone());
            }
            Term::FieldType { subject, field } => {
                let normalized = self.dispatch_type_view(&ty)?;
                if normalized != ty {
                    children.push(normalized);
                }
                children.push((**subject).clone());
                children.push((**field).clone());
            }
            Term::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                let normalized = self.dispatch_type_view(&ty)?;
                if normalized != ty {
                    children.push(normalized);
                }
                children.push((**subject).clone());
                children.push((**variant).clone());
                children.push((**field).clone());
            }
            Term::TupleAppend { tuple, element } => {
                let normalized = self.dispatch_type_view(&ty)?;
                if normalized != ty {
                    children.push(normalized);
                }
                children.push((**tuple).clone());
                children.push((**element).clone());
            }
            Term::ErrorResult { errors, result } => {
                children.extend(errors.iter().cloned());
                children.push((**result).clone());
            }
            Term::Computation { effects, result } => {
                for operation in effects {
                    children.extend(operation.arguments.iter().cloned());
                    if self.instances.is_some()
                        && self
                            .effect_instances
                            .insert(OrderedOperation(operation.clone()))
                    {
                        self.fuel = self
                            .fuel
                            .checked_sub(self.package.effects.len())
                            .ok_or("materialized effect declaration lookup budget exhausted")?;
                        let declaration = self
                            .package
                            .effects
                            .iter()
                            .find(|d| d.declaration == operation.declaration)
                            .ok_or("materialized effect operation declaration missing")?;
                        crate::associated::charge_projection_copy(
                            &declaration.signature,
                            &mut self.fuel,
                        )
                        .map_err(|e| e.to_string())?;
                        let signature = declaration
                            .instantiate_signature(&operation.arguments, &mut self.fuel)
                            .map_err(|e| e.to_string())?;
                        let abi = declaration.abi;
                        let signature = self.normalized_type(&signature)?;
                        children.push(signature.clone());
                        self.effect_contracts.push(iir::effects::Contract {
                            operation: operation.clone(),
                            abi,
                            signature,
                        });
                    }
                }
                children.push((**result).clone());
            }
            _ => ty.visit_children(|child| {
                children.push(child.clone());
                Ok::<_, String>(())
            })?,
        }
        self.queue.extend(children.into_iter().map(Task::Type));
        Ok(())
    }

    fn pattern(&mut self, pattern: &P, depth: usize, comptime: bool) -> Result<(), String> {
        self.tick(depth)?;
        match pattern {
            P::ErrorResult { label, inner } => {
                if let Some(label) = label {
                    self.queue.push_back(Task::Type(label.clone()));
                }
                self.pattern(inner, depth + 1, comptime)?;
            }
            P::CodeEvidence { .. } => return Err("unresolved pattern-code evidence".into()),
            P::Then { first, value, next } => {
                self.pattern(first, depth + 1, comptime)?;
                self.expr(value, depth + 1, comptime)?;
                self.pattern(next, depth + 1, comptime)?;
            }
            P::Guard { pattern, condition } => {
                self.pattern(pattern, depth + 1, comptime)?;
                self.expr(condition, depth + 1, comptime)?;
            }
            P::OptionalPresent(pattern)
            | P::Observe { inner: pattern, .. }
            | P::Remap { pattern, .. }
            | P::Binding { inner: pattern, .. } => self.pattern(pattern, depth + 1, comptime)?,
            P::NominalType { fields, .. }
            | P::Record { fields, .. }
            | P::AnonymousRecord { fields, .. }
            | P::Variant { fields, .. }
            | P::NormalForm {
                arguments: fields, ..
            }
            | P::TypeTuple(fields)
            | P::Tuple(fields)
            | P::Or(fields) => {
                for p in fields {
                    self.pattern(p, depth + 1, comptime)?;
                }
            }
            P::OptionalAbsent | P::Wild | P::Unit | P::Literal(_) => {}
        }
        Ok(())
    }

    fn expr(&mut self, expr: &n::Expr, depth: usize, comptime: bool) -> Result<(), String> {
        // Ordinary operation children use a heap frontier. Preserve preorder,
        // type dependencies and semantic depth, without retaining the large
        // expr_node frame once per unary/binary operand. Lexical preparation
        // wrappers still do not consume recursive semantic depth.
        let mut pending = vec![(expr, depth)];
        while let Some((expr, depth)) = pending.pop() {
            match &expr.kind {
                K::Block { statements, result } | K::CallPreparation { statements, result } => {
                    if let Some(result) = result {
                        pending.push((result, depth));
                    }
                    pending.extend(statements.iter().rev().map(|expr| (expr, depth)));
                }
                K::AnonymousField { value, .. }
                | K::Field { value, .. }
                | K::Let { value, .. }
                | K::Assign { value, .. }
                | K::UnsafeScope(value)
                | K::AssertReachability { value, .. }
                | K::Discard(value)
                | K::RequirePredicate(value)
                | K::EnsurePredicate(value)
                | K::CheckPredicate(value)
                | K::BitSlice { value, .. }
                | K::AddressOf(value)
                | K::ConstAddress { value, .. }
                | K::ReadPointer(value)
                | K::PointerAnonymousField { pointer: value, .. }
                | K::PointerField { pointer: value, .. }
                | K::OptionalPresent(value)
                | K::OptionalType(value)
                | K::PointerType(value)
                | K::ListLength(value)
                | K::TupleLen(value)
                | K::TupleElem(value)
                | K::CompileError(value)
                | K::EmitDiagnostic(value)
                | K::BoundedStackBytes(value)
                | K::NewtypeRepresentation(value)
                | K::DefinitionAttributes(value)
                | K::StructFieldTypes(value)
                | K::RecordFieldTypes(value)
                | K::ReflectCallable(value)
                | K::TypeId(value)
                | K::TypeName(value)
                | K::BuildStruct(value)
                | K::BuildNewtype(value)
                | K::BuildEnum(value)
                | K::EnumStructure { subject: value, .. }
                | K::ObjectQuery { subject: value, .. }
                | K::ObjectEdit { subject: value, .. }
                | K::StructFieldNames(value)
                | K::RecordFieldNames(value)
                | K::ImplicitQuery { operand: value, .. }
                | K::BitVecType(value)
                | K::IntegerNegate(value)
                | K::FloatNegate(value)
                | K::BitConvert(value)
                | K::ErrorConvert { value, .. }
                | K::NewtypeConvert(value)
                | K::Snapshot(value)
                | K::TakeBits(value)
                | K::TextQuery { subject: value, .. }
                | K::IntegerRepresentation(value)
                | K::TryIntegerConvert(value)
                | K::PrimitiveConvert(value)
                | K::ComptimeIntegerConvert(value)
                | K::ComptimeFloatConvert(value)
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
                | K::ComptimeEnumVariantFieldValues(value)
                | K::Not(value)
                | K::Loop { body: value, .. } => pending.push((value, depth + 1)),
                K::PublishLocalDef { captures, .. } => {
                    for (_, value) in captures.iter().rev() {
                        pending.push((value, depth + 1));
                    }
                }
                K::WritePointer {
                    pointer: a,
                    value: b,
                }
                | K::FunctionResultType {
                    signature: a,
                    result: b,
                }
                | K::IntegerBinary {
                    left: a, right: b, ..
                }
                | K::FloatBinary {
                    left: a, right: b, ..
                }
                | K::ScalarLess(a, b)
                | K::ScalarGreater(a, b)
                | K::ScalarGreaterEqual(a, b)
                | K::ScalarLessEqual(a, b)
                | K::TemplateEqual(a, b)
                | K::ScalarEqual(a, b)
                | K::TypeEqual(a, b)
                | K::TypeHasField {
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
                }
                | K::ListConcat(a, b)
                | K::TypeListIndex(a, b)
                | K::BitEqual(a, b)
                | K::BitConcat(a, b)
                | K::BitIndex(a, b)
                | K::And(a, b)
                | K::Or(a, b) => {
                    pending.push((b, depth + 1));
                    pending.push((a, depth + 1));
                }
                _ => {
                    self.expr_node(expr, depth, comptime)?;
                    continue;
                }
            }
            self.tick(depth)?;
            if self.instances.is_some() {
                iir::completed_type(&expr.ty, &self.runtime_bindings, &mut self.fuel)?;
            }
            self.queue.push_back(Task::Type(expr.ty.clone()));
        }
        Ok(())
    }

    #[inline(never)]
    fn expr_node(&mut self, expr: &n::Expr, depth: usize, comptime: bool) -> Result<(), String> {
        self.tick(depth)?;
        if self.instances.is_some() {
            iir::completed_type(&expr.ty, &self.runtime_bindings, &mut self.fuel)?;
        }
        self.queue.push_back(Task::Type(expr.ty.clone()));
        if self.instances.is_some()
            && comptime
            && !expr.ty.is_comptime_callable()
            && let Some((declaration, arguments)) = expr.named_function()
        {
            for argument in arguments {
                nir::type_computations::charge_term(argument, &mut self.fuel)
                    .map_err(|e| e.to_string())?;
            }
            self.queue.push_back(Task::Type(Term::FunctionValue {
                declaration,
                arguments: arguments.to_vec(),
            }));
            return Ok(());
        }
        match &expr.kind {
            K::Intrinsic { tag, inputs, .. } => {
                nir::intrinsics::checked(expr).map_err(str::to_owned)?;
                self.queue.push_back(Task::Type(Term::Nominal {
                    declaration: tag.family,
                    arguments: vec![],
                }));
                for input in inputs {
                    self.expr(input, depth + 1, comptime)?;
                }
            }
            K::EffectHandle {
                computation,
                handlers,
                outer,
            } => {
                self.expr(computation, depth + 1, comptime)?;
                for operation in outer {
                    for argument in &operation.arguments {
                        self.queue.push_back(Task::Type(argument.clone()));
                    }
                }
                for handler in handlers {
                    self.queue.push_back(Task::Type(handler.signature.clone()));
                    for argument in &handler.operation.arguments {
                        self.queue.push_back(Task::Type(argument.clone()));
                    }
                    for arm in &handler.arms {
                        self.pattern(&arm.pattern, depth + 1, comptime)?;
                        if let Some(g) = &arm.guard {
                            self.expr(g, depth + 1, comptime)?;
                        }
                        self.expr(&arm.body, depth + 1, comptime)?;
                    }
                }
            }
            K::EffectResume(computation) | K::EffectRun { computation, .. } => {
                self.expr(computation, depth + 1, comptime)?;
            }
            K::EffectComputation { effects, body } => {
                for operation in effects {
                    for argument in &operation.arguments {
                        self.queue.push_back(Task::Type(argument.clone()));
                    }
                }
                self.expr(body, depth + 1, comptime)?;
            }
            K::EffectRequest {
                operation,
                signature,
                arguments,
                ..
            } => {
                self.queue.push_back(Task::Type((**signature).clone()));
                for argument in &operation.arguments {
                    self.queue.push_back(Task::Type(argument.clone()));
                }
                for argument in arguments {
                    self.expr(argument, depth + 1, comptime)?;
                }
            }
            K::AssociatedValue {
                interface,
                subject,
                member,
            } => {
                if self.instances.is_some() {
                    return Err("unresolved associated value in IIR".into());
                }
                let slot = self.interface(interface.clone(), subject.clone())?;
                self.retain_associated_supply(slot, *member, depth + 1, comptime)?;
            }
            K::Function(id) if expr.ty.is_normal_form_callable() => {
                if self.instances.is_some() {
                    return Err("normal-form callable cannot enter executable IIR".into());
                }
                let descriptor = self
                    .package
                    .normal_forms
                    .iter()
                    .find(|head| head.declaration == *id)
                    .ok_or("normal-form callable declaration is missing")?;
                if nir::phases::normal_form_callable_type_in(
                    descriptor,
                    self.package,
                    &mut self.fuel,
                )
                .map_err(|error| error.to_string())?
                    != expr.ty
                {
                    return Err("normal-form callable type disagrees with its declaration".into());
                }
            }
            // Stored runtime template identities have no executable body in
            // IIR. Calls must specialize independently; the final graph checks
            // that no runtime call retains staged inputs and validates every
            // stored identity against its source declaration.
            K::Function(_) | K::FunctionInstance { .. }
                if matches!(expr.ty.callable_signature(), Term::Function { parameters, .. }
                    if (self.instances.is_none() && parameters.iter().any(|p| p.sort == nir::Sort::Type))
                        || (!expr.ty.is_comptime_callable() && parameters.iter().any(|p| p.sort != nir::Sort::Runtime))) =>
                {}
            K::Function(id) => self.queue.push_back(Task::Function(*id, vec![])),
            K::FunctionInstance {
                declaration,
                arguments,
            } => self
                .queue
                .push_back(Task::Function(*declaration, arguments.clone())),
            K::ComptimeFunctionInstance {
                declaration,
                inputs,
            } => {
                for operand in inputs.expressions() {
                    self.expr(operand, depth + 1, comptime)?;
                }
                let Some((interface, member)) = self.package.traits.iter().find_map(|interface| {
                    interface
                        .methods
                        .iter()
                        .find(|member| member.declaration == *declaration)
                        .map(|member| (interface, member))
                }) else {
                    if self.instances.is_some() {
                        let arguments =
                            iir::observed_clause_arguments(*declaration, inputs, &mut self.fuel)?;
                        self.queue
                            .push_back(Task::Function(*declaration, arguments));
                    }
                    return Ok(());
                };
                if self.instances.is_some() {
                    return Err("dynamic trait clauses require comptime invocation before IIR instantiation".into());
                }
                let values = &inputs.arguments;
                let prefix_count = 1 + interface.type_parameters.len();
                if values.len() != prefix_count + member.type_parameters.len() {
                    return Err("dynamic trait clause packet arity mismatch".into());
                }
                let prefix = (0..prefix_count)
                    .map(|slot| {
                        let identity = inputs.observed_argument(slot).ok_or(
                            "dynamic trait dispatch requires known Self and interface inputs",
                        )?;
                        nir::copy_budget::clone_term(identity, &mut self.fuel).map_err(|reason| {
                            format!("method input copy budget: {}", fmt_copy_budget(reason))
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let interface_id = interface.declaration;
                let member_id = member.declaration;
                let member_phase = member.phase;
                let member_name = member.name.clone();
                let default = member.default;
                let method_arguments = self
                    .input_binders(&member.type_parameters)
                    .iter()
                    .map(|parameter| Term::Rigid {
                        declaration: parameter.declaration,
                        sort: parameter.sort,
                    })
                    .collect::<Vec<_>>();
                let slot = self.interface(
                    n::InterfaceInstance {
                        declaration: interface_id,
                        arguments: prefix[1..].to_vec(),
                    },
                    prefix[0].clone(),
                )?;
                let implementation = self
                    .package
                    .implementations
                    .iter()
                    .find(|item| item.declaration == self.output[slot].implementation)
                    .ok_or("missing dynamic method implementation")?;
                if !implementation.phases.contains(member_phase) {
                    return Err("selected implementation lacks required trait phase".into());
                }
                let body = implementation
                    .methods
                    .iter()
                    .find(|(name, _)| *name == member_name)
                    .ok_or("missing dynamic method body")?
                    .1;
                let mut arguments = if default == Some(body) {
                    prefix
                } else {
                    self.output[slot].arguments.clone()
                };
                arguments.extend(method_arguments.iter().cloned());
                if !self.output[slot].methods.iter().any(|method| {
                    method.member == member_id && method.method_arguments == method_arguments
                }) {
                    self.output[slot].methods.push(n::MethodInstance {
                        member: member_id,
                        body,
                        arguments: arguments.clone(),
                        method_arguments,
                    });
                    self.queue.push_back(Task::Function(body, arguments));
                }
            }
            K::TraitMethod {
                method_arguments,
                interface,
                interface_arguments,
                member,
                subject,
            } => {
                let instance = n::InterfaceInstance {
                    declaration: *interface,
                    arguments: interface_arguments.clone(),
                };
                let slot = self.interface(instance.clone(), subject.clone())?;
                let instance = self.output[slot].interface_instance();
                let subject = self.output[slot].subject.clone();
                let method =
                    self.specialize_method(slot, &instance, &subject, *member, method_arguments)?;
                if self.instances.is_some() && comptime && !expr.ty.is_comptime_callable() {
                    self.queue.push_back(Task::Type(Term::FunctionValue {
                        declaration: method.body,
                        arguments: method.arguments,
                    }));
                    return Ok(());
                }
                if !expr.ty.is_comptime_callable()
                    && matches!(expr.ty.callable_signature(), Term::Function { parameters, .. }
                        if parameters.iter().any(|p| p.sort != nir::Sort::Runtime))
                {
                    return Ok(());
                }
                if self.instances.is_some()
                    || !self
                        .package
                        .quote_templates
                        .iter()
                        .any(|template| template.declaration == method.body)
                {
                    self.queue
                        .push_back(Task::Function(method.body, method.arguments));
                }
            }
            K::Closure { captures, body, .. } => {
                for c in captures {
                    self.queue.push_back(Task::Type(c.ty.clone()));
                    if let Some(value) = &c.value {
                        self.expr(value, depth + 1, comptime)?;
                    }
                }
                self.expr(body, depth + 1, comptime)?;
            }
            K::PlannedFunctionInstance {
                arguments, plan, ..
            }
            | K::NormalFormType {
                arguments, plan, ..
            }
            | K::ApplyNormalForm {
                arguments, plan, ..
            } => {
                if matches!(expr.kind, K::PlannedFunctionInstance { .. })
                    && self.instances.is_some()
                {
                    return Err("contextual callable inputs require comptime execution before IIR instantiation".into());
                }
                if let K::ApplyNormalForm { callee, .. } = &expr.kind {
                    self.expr(callee, depth + 1, comptime)?;
                }
                for p in plan.iter().flat_map(|p| &p.preparations) {
                    self.expr(&p.expression, depth + 1, comptime)?;
                }
                for pattern in arguments.iter().flat_map(|a| a.patterns()) {
                    self.pattern(pattern, depth + 1, comptime)?;
                }
                for e in arguments.iter().flat_map(|a| a.expressions()) {
                    self.expr(e, depth + 1, comptime)?;
                }
            }
            K::NominalType {
                arguments,
                preparations,
                ..
            } => {
                for preparation in preparations {
                    self.expr(&preparation.expression, depth + 1, comptime)?;
                }
                for pattern in arguments.iter().flat_map(|a| a.patterns()) {
                    self.pattern(pattern, depth + 1, comptime)?;
                }
                for value in arguments.iter().flat_map(|a| a.expressions()) {
                    self.expr(value, depth + 1, comptime)?;
                }
            }
            K::ClosureType {
                environment,
                signature,
            } => {
                for field in environment {
                    self.expr(field, depth + 1, comptime)?;
                }
                self.expr(signature, depth + 1, comptime)?;
            }
            K::TraitObjectType { arguments, .. } => {
                for arg in arguments {
                    self.expr(arg, depth + 1, comptime)?;
                }
            }
            K::DynCast(cast) => {
                if self.instances.is_some()
                    && !cast.env_arguments.is_empty()
                    && matches!(expr.ty, Term::TraitObject { .. })
                {
                    return Err(
                        "materialized dyn cast cannot silently drop non-empty runtime environment"
                            .into(),
                    );
                }
                self.expr(&cast.value, depth + 1, comptime)?;
                for arg in &cast.env_arguments {
                    self.expr(arg, depth + 1, comptime)?;
                }
                self.queue.push_back(Task::Type(cast.subject.clone()));
                let slot = self.interface(cast.interface.clone(), cast.subject.clone())?;
                let instance = self.output[slot].interface_instance();
                let subject = self.output[slot].subject.clone();
                if let Some(dyn_iface) = self.record_dyn_interface(&instance)? {
                    let mut vtable_methods = Vec::new();
                    for method in dyn_iface.methods {
                        let selected =
                            self.specialize_method(slot, &instance, &subject, method.member, &[])?;
                        self.queue
                            .push_back(Task::Function(selected.body, selected.arguments.clone()));
                        vtable_methods.push(iir::DynVtableMethod {
                            member: method.member,
                            returns_self: method.returns_self,
                            by_reference_receiver: method.by_reference_receiver,
                            body: selected.body,
                            arguments: selected.arguments,
                        });
                    }
                    if !self.dyn_vtables.iter().any(|existing| {
                        existing.interface == instance
                            && existing.subject == subject
                            && existing.by_pointer == cast.by_pointer
                            && existing.env_identities == cast.env_identities
                    }) {
                        self.dyn_vtables.push(iir::DynVtable {
                            interface: instance.clone(),
                            subject: subject.clone(),
                            by_pointer: cast.by_pointer,
                            env_identities: cast.env_identities.clone(),
                            methods: vtable_methods.clone(),
                        });
                    }
                    if cast.by_pointer
                        && vtable_methods.iter().any(|m| m.returns_self)
                        && !self.dyn_vtables.iter().any(|existing| {
                            existing.interface == instance
                                && existing.subject == subject
                                && !existing.by_pointer
                                && existing.env_identities == cast.env_identities
                        })
                    {
                        self.dyn_vtables.push(iir::DynVtable {
                            interface: instance,
                            subject,
                            by_pointer: false,
                            env_identities: cast.env_identities.clone(),
                            methods: vtable_methods,
                        });
                    }
                }
            }
            K::DynCall(call) => {
                let mut instance = call.interface.clone();
                for arg in &mut instance.arguments {
                    *arg = self.normalized_interface_input(arg)?;
                }
                let _ = self.record_dyn_interface(&instance)?;
                self.expr(&call.receiver, depth + 1, comptime)?;
                for arg in &call.arguments {
                    self.expr(&arg.value, depth + 1, comptime)?;
                }
            }
            K::WithTypeInputs {
                arguments,
                body,
                preparations,
                ..
            } => {
                for preparation in preparations {
                    self.expr(&preparation.expression, depth + 1, comptime)?;
                }
                for argument in arguments {
                    for pattern in argument.patterns() {
                        self.pattern(pattern, depth + 1, comptime)?;
                    }
                    for expression in argument.expressions() {
                        self.expr(expression, depth + 1, comptime)?;
                    }
                }
                self.expr(body, depth + 1, comptime)?;
            }
            K::CheckTypeAlias {
                arguments,
                body,
                preparations,
                ..
            } => {
                for preparation in preparations {
                    self.expr(&preparation.expression, depth + 1, comptime)?;
                }
                for argument in arguments {
                    for pattern in argument.patterns() {
                        self.pattern(pattern, depth + 1, comptime)?;
                    }
                    for expression in argument.expressions() {
                        self.expr(expression, depth + 1, comptime)?;
                    }
                }
                if let Some(body) = body {
                    self.expr(body, depth + 1, comptime)?;
                }
            }
            K::Variant { fields, .. }
            | K::Object { fields, .. }
            | K::AnonymousRecord { fields }
            | K::Record { fields, .. }
            | K::FunctionType {
                parameters: fields, ..
            }
            | K::TypeList(fields)
            | K::Array(fields)
            | K::Tuple(fields) => {
                for e in fields {
                    self.expr(e, depth + 1, comptime)?;
                }
            }
            K::BitWritePointer {
                pointer,
                selections,
                value,
            } => {
                self.expr(pointer, depth + 1, comptime)?;
                for input in selections
                    .iter()
                    .flat_map(nir::program::BitSelection::expressions)
                {
                    self.expr(input, depth + 1, comptime)?;
                }
                self.expr(value, depth + 1, comptime)?;
            }
            K::BitUpdate {
                storage_type,
                selections,
                value,
                ..
            } => {
                self.queue.push_back(Task::Type(storage_type.clone()));
                for input in selections
                    .iter()
                    .flat_map(nir::program::BitSelection::expressions)
                {
                    self.expr(input, depth + 1, comptime)?;
                }
                self.expr(value, depth + 1, comptime)?;
            }
            K::BitAssign {
                storage_type,
                value,
                ..
            } => {
                self.queue.push_back(Task::Type(storage_type.clone()));
                self.expr(value, depth + 1, comptime)?;
            }
            K::AnonymousField { value, .. }
            | K::Field { value, .. }
            | K::Let { value, .. }
            | K::Assign { value, .. }
            | K::UnsafeScope(value)
            | K::AssertReachability { value, .. }
            | K::Discard(value)
            | K::RequirePredicate(value)
            | K::EnsurePredicate(value)
            | K::CheckPredicate(value)
            | K::BitSlice { value, .. }
            | K::AddressOf(value)
            | K::ConstAddress { value, .. }
            | K::ReadPointer(value)
            | K::PointerAnonymousField { pointer: value, .. }
            | K::PointerField { pointer: value, .. }
            | K::OptionalPresent(value)
            | K::OptionalType(value)
            | K::PointerType(value)
            | K::ListLength(value)
            | K::TupleLen(value)
            | K::TupleElem(value)
            | K::CompileError(value)
            | K::EmitDiagnostic(value)
            | K::BoundedStackBytes(value)
            | K::NewtypeRepresentation(value)
            | K::DefinitionAttributes(value)
            | K::StructFieldTypes(value)
            | K::RecordFieldTypes(value)
            | K::ReflectCallable(value)
            | K::TypeId(value)
            | K::TypeName(value)
            | K::BuildStruct(value)
            | K::BuildNewtype(value)
            | K::BuildEnum(value)
            | K::EnumStructure { subject: value, .. }
            | K::ObjectQuery { subject: value, .. }
            | K::ObjectEdit { subject: value, .. }
            | K::StructFieldNames(value)
            | K::RecordFieldNames(value)
            | K::ImplicitQuery { operand: value, .. }
            | K::BitVecType(value)
            | K::IntegerNegate(value)
            | K::FloatNegate(value)
            | K::BitConvert(value)
            | K::ErrorConvert { value, .. }
            | K::NewtypeConvert(value)
            | K::Snapshot(value)
            | K::TakeBits(value)
            | K::TextQuery { subject: value, .. }
            | K::IntegerRepresentation(value)
            | K::TryIntegerConvert(value)
            | K::PrimitiveConvert(value)
            | K::ComptimeIntegerConvert(value)
            | K::ComptimeFloatConvert(value)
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
            | K::ComptimeEnumVariantFieldValues(value)
            | K::Not(value)
            | K::Loop { body: value, .. } => self.expr(value, depth + 1, comptime)?,
            K::PublishLocalDef { captures, .. } => {
                for (_, value) in captures {
                    self.expr(value, depth + 1, comptime)?;
                }
            }
            K::BitWindow { value, start, end }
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
                self.expr(value, depth + 1, comptime)?;
                self.expr(start, depth + 1, comptime)?;
                self.expr(end, depth + 1, comptime)?;
            }
            K::Match { value, arms } => {
                self.expr(value, depth + 1, comptime)?;
                for arm in arms {
                    self.pattern(&arm.pattern, depth + 1, comptime)?;
                    if let Some(g) = &arm.guard {
                        self.expr(g, depth + 1, comptime)?;
                    }
                    self.expr(&arm.body, depth + 1, comptime)?;
                }
            }
            K::Block { statements, result } | K::CallPreparation { statements, result } => {
                for e in statements {
                    self.expr(e, depth + 1, comptime)?;
                }
                if let Some(e) = result {
                    self.expr(e, depth + 1, comptime)?;
                }
            }
            K::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                self.pattern(pattern, depth + 1, comptime)?;
                self.expr(value, depth + 1, comptime)?;
                if let Some(e) = guard {
                    self.expr(e, depth + 1, comptime)?;
                }
                if let Some(e) = otherwise {
                    self.expr(e, depth + 1, comptime)?;
                }
            }
            K::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.expr(condition, depth + 1, comptime)?;
                self.expr(then_branch, depth + 1, comptime)?;
                if let Some(e) = else_branch {
                    self.expr(e, depth + 1, comptime)?;
                }
            }
            K::Return(value) => {
                if let Some(e) = value {
                    self.expr(e, depth + 1, comptime)?;
                }
            }
            K::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                if self.instances.is_none()
                    && matches!(callee.ty.callable_signature(), Term::Function { parameters, .. }
                        if parameters.iter().any(|p| p.sort == nir::Sort::Type))
                {
                    match &callee.kind {
                        K::Function(id) => self.queue.push_back(Task::Function(*id, vec![])),
                        K::FunctionInstance {
                            declaration,
                            arguments,
                        } => self
                            .queue
                            .push_back(Task::Function(*declaration, arguments.clone())),
                        _ => {}
                    }
                }
                self.expr(callee, depth + 1, comptime)?;
                for a in arguments {
                    self.expr(&a.value, depth + 1, comptime)?;
                }
                for arg in env_arguments {
                    self.expr(arg, depth + 1, comptime)?;
                }
            }
            K::WritePointer {
                pointer: a,
                value: b,
            }
            | K::FunctionResultType {
                signature: a,
                result: b,
            }
            | K::IntegerBinary {
                left: a, right: b, ..
            }
            | K::FloatBinary {
                left: a, right: b, ..
            }
            | K::ScalarLess(a, b)
            | K::ScalarGreater(a, b)
            | K::ScalarGreaterEqual(a, b)
            | K::ScalarLessEqual(a, b)
            | K::TemplateEqual(a, b)
            | K::ScalarEqual(a, b)
            | K::TypeEqual(a, b)
            | K::TypeHasField {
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
            }
            | K::ListConcat(a, b)
            | K::TypeListIndex(a, b)
            | K::BitEqual(a, b)
            | K::BitConcat(a, b)
            | K::BitIndex(a, b)
            | K::And(a, b)
            | K::Or(a, b) => {
                self.expr(a, depth + 1, comptime)?;
                self.expr(b, depth + 1, comptime)?;
            }
            K::BuildMetadata {
                selector, entries, ..
            } => {
                self.expr(selector, depth + 1, comptime)?;
                for (_, _, value) in entries {
                    if let Some(value) = value {
                        // Retain completed immutable snapshots for comptime
                        // invocation. Runtime residual queries are rejected by
                        // the concrete artifact's phase validation.
                        if self.instances.is_some() {
                            iir::completed_type(value, &self.runtime_bindings, &mut self.fuel)?;
                        }
                        self.queue.push_back(Task::Type(value.clone()));
                    }
                }
            }
            K::StagedValue(_) => {
                return Err("dispatch retains an unbound staged value".into());
            }
            K::ComptimeValue(ty) | K::TypeValue(ty) => {
                if self.instances.is_some() {
                    iir::completed_type(ty, &self.runtime_bindings, &mut self.fuel)?;
                }
                self.queue.push_back(Task::Type(ty.clone()));
            }
            K::Literal(_)
            | K::Local(_)
            | K::OptionalAbsent
            | K::Unit
            | K::Break(_)
            | K::Continue(_)
            | K::MemoryCellView(_)
            | K::MemoryRefCellView { .. }
            | K::MemoryViewRoot(_)
            | K::MemoryViewUnion(_)
            | K::MemoryViewEmpty
            | K::MemoryStrView(_)
            | K::MemoryAddrPtr(_)
            | K::MemoryEffectAtomic { .. }
            | K::MemoryEffectJoin(_, _)
            | K::MemorySeparated(_, _) => {}
            K::StaticAddress(declaration) => {
                if self.instances.is_some()
                    || self
                        .package
                        .statics
                        .iter()
                        .any(|entry| entry.declaration == *declaration)
                {
                    self.queue.push_back(Task::Static(*declaration));
                }
            }
        }
        Ok(())
    }
}

struct MaterializationLayoutWorld<'a> {
    package: &'a n::Package,
    nominals: &'a [iir::NominalInstance],
}

impl nir::LayoutWorld for MaterializationLayoutWorld<'_> {
    fn target(&self) -> Option<nir::target::TargetData> {
        self.package.target
    }

    fn is_tuple_head(&self, head: Id) -> bool {
        self.package
            .normal_forms
            .iter()
            .any(|h| h.declaration == head && h.role == nir::normal_forms::Role::Tuple)
    }

    fn is_list_head(&self, head: Id) -> bool {
        self.package
            .normal_forms
            .iter()
            .any(|h| h.declaration == head && h.role == nir::normal_forms::Role::TypeList)
    }

    fn nominal_kind(&self, ty: &Term) -> Option<nir::NominalKind> {
        let Term::Nominal { declaration, .. } = ty else {
            return None;
        };
        if self
            .package
            .structs
            .iter()
            .any(|s| s.declaration == *declaration)
        {
            Some(nir::NominalKind::Struct)
        } else if self
            .package
            .enums
            .iter()
            .any(|e| e.declaration == *declaration)
        {
            Some(nir::NominalKind::Enum)
        } else if self
            .package
            .newtypes
            .iter()
            .any(|n| n.declaration == *declaration)
        {
            Some(nir::NominalKind::Newtype)
        } else {
            None
        }
    }

    fn nominal_implements_drop(
        &self,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<Option<bool>, nir::LayoutError> {
        nir::PackageLayoutWorld(self.package).nominal_implements_drop(ty, fuel)
    }

    fn nominal_layout(
        &self,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<Option<nir::NominalLayout>, nir::LayoutError> {
        let Term::Nominal {
            declaration,
            arguments,
        } = ty
        else {
            return Ok(None);
        };
        let admission_err = |err: nir::NominalAdmissionError| match err {
            nir::NominalAdmissionError::Budget => nir::LayoutError::BudgetExhausted,
            nir::NominalAdmissionError::Unresolved(_) => nir::LayoutError::Unresolved(ty.clone()),
            nir::NominalAdmissionError::Invalid(_) => nir::LayoutError::Unsupported(ty.clone()),
        };
        if let Some(instance) = self.nominals.iter().find(|item| item.ty == *ty) {
            return Ok(Some(match &instance.definition {
                iir::NominalDefinition::Struct(def) => {
                    let fields = def.fields.iter().map(|(_, t)| t.clone()).collect();
                    match def.packed {
                        n::PackedMode::None => nir::NominalLayout::Struct(fields),
                        n::PackedMode::Byte => nir::NominalLayout::PackedStruct(fields),
                        n::PackedMode::Bit => nir::NominalLayout::BitPackedStruct(fields),
                    }
                }
                iir::NominalDefinition::Newtype(def) => {
                    nir::NominalLayout::Newtype(def.representation.clone())
                }
                iir::NominalDefinition::Enum(def) => {
                    if def.symbol_encoding.is_some() {
                        nir::NominalLayout::EnumSymbol
                    } else if let Some(encoding) = &def.encoding {
                        let bits = u32::try_from(encoding.width())
                            .map_err(|_| nir::LayoutError::Unsupported(ty.clone()))?;
                        nir::NominalLayout::EnumFixedBits {
                            width: bits,
                            niche: encoding.layout.contiguous_niche(),
                            exhaustive: encoding.layout.is_exhaustive(),
                        }
                    } else if def.variants.iter().all(|v| v.fields.is_empty()) {
                        nir::NominalLayout::EnumUnit(def.variants.len())
                    } else {
                        nir::NominalLayout::EnumAggregate(
                            def.variants.iter().map(|v| v.fields.clone()).collect(),
                        )
                    }
                }
            }));
        }
        if let Some(def) = self
            .package
            .structs
            .iter()
            .find(|s| s.declaration == *declaration)
        {
            let fields = def
                .instantiate_stored_fields(arguments, &[], fuel)
                .map_err(|err| admission_err(err.into()))?;
            return Ok(Some(match def.packed {
                n::PackedMode::None => nir::NominalLayout::Struct(fields),
                n::PackedMode::Byte => nir::NominalLayout::PackedStruct(fields),
                n::PackedMode::Bit => nir::NominalLayout::BitPackedStruct(fields),
            }));
        }
        if let Some(def) = self
            .package
            .newtypes
            .iter()
            .find(|n| n.declaration == *declaration)
        {
            let repr =
                def.representation_budgeted(arguments, &[], fuel)
                    .map_err(|err| match err {
                        nir::newtypes::ConversionError::Budget => nir::LayoutError::BudgetExhausted,
                        _ => nir::LayoutError::Unsupported(ty.clone()),
                    })?;
            return Ok(Some(nir::NominalLayout::Newtype(repr)));
        }
        if let Some(def) = self
            .package
            .enums
            .iter()
            .find(|e| e.declaration == *declaration)
        {
            if def.symbol_encoding.is_some() {
                return Ok(Some(nir::NominalLayout::EnumSymbol));
            }
            if let Some(encoding) = &def.encoding {
                let bits = u32::try_from(encoding.width())
                    .map_err(|_| nir::LayoutError::Unsupported(ty.clone()))?;
                return Ok(Some(nir::NominalLayout::EnumFixedBits {
                    width: bits,
                    niche: encoding.layout.contiguous_niche(),
                    exhaustive: encoding.layout.is_exhaustive(),
                }));
            }
            if def.variants.iter().all(|v| v.fields.is_empty()) {
                return Ok(Some(nir::NominalLayout::EnumUnit(def.variants.len())));
            }
            let variants = def
                .instantiate_variant_fields(arguments, &[], fuel)
                .map_err(|err| admission_err(err.into()))?;
            return Ok(Some(nir::NominalLayout::EnumAggregate(variants)));
        }
        Ok(None)
    }

    fn nominal_field_index(
        &self,
        ty: &Term,
        field: &str,
        _fuel: &mut usize,
    ) -> Result<nir::FieldLookup, nir::LayoutError> {
        let Term::Nominal { declaration, .. } = ty else {
            return Ok(nir::FieldLookup::NotFound);
        };
        if let Some(instance) = self.nominals.iter().find(|item| item.ty == *ty) {
            return Ok(match &instance.definition {
                iir::NominalDefinition::Struct(def) => def
                    .fields
                    .iter()
                    .position(|(name, _)| name == field)
                    .map_or(nir::FieldLookup::NotFound, nir::FieldLookup::Index),
                _ => nir::FieldLookup::NotFound,
            });
        }
        if let Some(def) = self
            .package
            .structs
            .iter()
            .find(|s| s.declaration == *declaration)
        {
            return Ok(def
                .fields
                .iter()
                .position(|(name, _)| name == field)
                .map_or(nir::FieldLookup::NotFound, nir::FieldLookup::Index));
        }
        Ok(nir::FieldLookup::NotFound)
    }
}

fn validate_materialized_bit_packed_struct(
    definition: &n::Struct,
    fields: &[Term],
    package: &n::Package,
    nominals: &[iir::NominalInstance],
    fuel: &mut usize,
) -> Result<(), String> {
    let world = MaterializationLayoutWorld { package, nominals };
    match nir::bit_packed_struct_layout(&world, fields, fuel) {
        Ok(_) | Err(nir::BitPackedError::Layout(nir::LayoutError::Unresolved(_))) => Ok(()),
        Err(nir::BitPackedError::Layout(nir::LayoutError::TargetRequired)) => {
            for (field_index, field_ty) in fields.iter().enumerate() {
                match nir::bit_packed_field_info(&world, field_ty, fuel) {
                    Ok(_)
                    | Err(nir::BitPackedError::Layout(
                        nir::LayoutError::TargetRequired | nir::LayoutError::Unresolved(_),
                    )) => {}
                    Err(nir::BitPackedError::UnsupportedField { ty, reason, .. }) => {
                        let name = definition
                            .fields
                            .get(field_index)
                            .map(|(n, _)| n.as_str())
                            .unwrap_or("<field>");
                        let names = PackageSurfaceNames(package);
                        return Err(format!(
                            "attrs.packed.bit struct `{}` field `{name}` of type `{}` is not allowed: {reason}",
                            definition.name,
                            nir::surface_fmt::fmt_term(&ty, &names),
                        ));
                    }
                    Err(err) => {
                        return Err(format!(
                            "attrs.packed.bit struct `{}`: {err}",
                            definition.name
                        ));
                    }
                }
            }
            Ok(())
        }
        Err(nir::BitPackedError::UnsupportedField {
            field_index,
            ty,
            reason,
        }) => {
            let name = definition
                .fields
                .get(field_index)
                .map(|(n, _)| n.as_str())
                .unwrap_or("<field>");
            let names = PackageSurfaceNames(package);
            Err(format!(
                "attrs.packed.bit struct `{}` field `{name}` of type `{}` is not allowed: {reason}",
                definition.name,
                nir::surface_fmt::fmt_term(&ty, &names),
            ))
        }
        Err(err) => Err(format!(
            "attrs.packed.bit struct `{}`: {err}",
            definition.name
        )),
    }
}

fn resolve_needs_drop_queries(
    output: &mut iir::Package,
    package: &n::Package,
    fuel: &mut usize,
) -> Result<(), String> {
    resolve_needs_drop_queries_slice(
        &mut output.functions,
        &mut output.statics,
        &output.nominals,
        package,
        fuel,
    )
}

fn resolve_needs_drop_queries_slice(
    functions: &mut [iir::FunctionInstance],
    statics: &mut [n::Static],
    nominals: &[iir::NominalInstance],
    package: &n::Package,
    fuel: &mut usize,
) -> Result<(), String> {
    let world = MaterializationLayoutWorld { package, nominals };
    let mut fold = |expr: &mut n::Expr, fuel: &mut usize| -> Result<(), String> {
        let K::TypeLayout {
            query: nir::TypeLayoutQuery::NeedsDrop,
            operand,
        } = &expr.kind
        else {
            return Ok(());
        };
        let K::TypeValue(ty) = &operand.kind else {
            return Ok(());
        };
        match nir::layout::compute_needs_drop(&world, ty, fuel) {
            Ok(needs) => {
                expr.kind = K::Literal(n::Literal::Bool(needs));
                Ok(())
            }
            Err(nir::LayoutError::TargetRequired | nir::LayoutError::Unresolved(_)) => Ok(()),
            Err(err) => Err(err.to_string()),
        }
    };
    for instance in functions {
        iir::visit::expression_mut(&mut instance.function.body, fuel, &mut fold)?;
    }
    for static_def in statics {
        if let Some(init) = &mut static_def.initializer {
            iir::visit::expression_mut(init, fuel, &mut fold)?;
        }
    }
    Ok(())
}

fn validate_materialized_bit_convert_safety(
    output: &iir::Package,
    package: &n::Package,
    fuel: &mut usize,
) -> Result<(), String> {
    let world = MaterializationLayoutWorld {
        package,
        nominals: &output.nominals,
    };
    let mut pending: Vec<(&n::Expr, bool)> = Vec::new();
    for instance in &output.functions {
        let is_unsafe = instance.function.interface.is_unsafe;
        pending.push((&instance.function.body, is_unsafe));
        for pre in &instance.function.interface.preconditions {
            pending.push((pre, is_unsafe));
        }
        for post in &instance.function.interface.postconditions {
            pending.push((post, is_unsafe));
        }
        for (_, default) in &instance.function.interface.defaults {
            pending.push((default, is_unsafe));
        }
        for expr in instance.function.runtime_deliveries.values() {
            pending.push((expr, is_unsafe));
        }
    }
    for expr in output.global_runtime_deliveries.values() {
        pending.push((expr, false));
    }
    for interface in &output.interfaces {
        for method in &interface.methods {
            let is_unsafe = method.is_unsafe;
            for pre in &method.program.preconditions {
                pending.push((pre, is_unsafe));
            }
            for post in &method.program.postconditions {
                pending.push((post, is_unsafe));
            }
        }
    }
    while let Some((root, unsafe_permitted)) = pending.pop() {
        nir::visit::expression_pruned_checked(root, fuel, |expr, fuel| -> Result<bool, String> {
            match &expr.kind {
                n::ExprKind::UnsafeScope(body) => {
                    pending.push((body, true));
                    Ok(false)
                }
                n::ExprKind::Closure { body, .. } => {
                    pending.push((body, false));
                    Ok(false)
                }
                n::ExprKind::BitConvert(inner) if matches!(expr.ty, Term::Nominal { .. }) => {
                    if let Some(instance) = output.nominals.iter().find(|n| n.ty == expr.ty)
                        && let iir::NominalDefinition::Struct(def) = &instance.definition
                        && def.packed == n::PackedMode::Bit
                    {
                        let (total_bits, restricted) =
                            nir::bit_packed_field_info(&world, &expr.ty, fuel).map_err(|err| {
                                format!("attrs.packed.bit BitConvert check failed: {err}")
                            })?;
                        if inner.ty != Term::Primitive(nir::Primitive::BitVec(total_bits as usize))
                        {
                            let names = PackageSurfaceNames(package);
                            return Err(format!(
                                "BitVec conversion to attrs.packed.bit struct `{}` expects BitVec<{total_bits}>, found {}",
                                def.name,
                                nir::surface_fmt::fmt_term(&inner.ty, &names),
                            ));
                        }
                        if restricted && !unsafe_permitted {
                            return Err(
                                "BitVec conversion to attrs.packed.bit struct with restricted field representations requires an unsafe boundary".into(),
                            );
                        }
                    }
                    Ok(true)
                }
                _ => Ok(true),
            }
        })?;
    }
    Ok(())
}

/// Extract certified pairwise `separated(param_a, param_b)` parameter slot pairs
/// from runtime function preconditions before specification erasure so downstream
/// LLVM behavior certification can attach sound `noalias` attributes.
///
/// Only full-pointee `*T` views (`param'refcell` with `range: None` or the
/// pointer `AsCell.as_cell` wrapper whose body is `self'refcell`) may be mapped
/// to a pointer parameter slot. Sub-views (such as field views `a.first_view()`)
/// must NOT be collapsed to the enclosing parameter pointer, as two parameters
/// may legally alias the same struct while their sub-views are separated.
fn extract_separated_param_pairs(
    package: &n::Package,
    function: &n::Function,
) -> Vec<(usize, usize)> {
    use nir::program::ExprKind as K;

    fn callee_declaration(callee: &n::Expr) -> Option<Id> {
        match &callee.kind {
            K::Function(id)
            | K::FunctionInstance {
                declaration: id, ..
            }
            | K::PlannedFunctionInstance {
                declaration: id, ..
            } => Some(*id),
            _ => None,
        }
    }

    fn unwrap_transparent<'a>(
        mut expr: &'a n::Expr,
        aliases: &mut BTreeMap<n::LocalId, &'a n::Expr>,
        mut depth: usize,
    ) -> &'a n::Expr {
        while depth < 16 {
            match &expr.kind {
                K::CallPreparation {
                    statements,
                    result: Some(tail),
                }
                | K::Block {
                    statements,
                    result: Some(tail),
                } => {
                    for stmt in statements {
                        if let K::Let { binding, value } = &stmt.kind {
                            aliases.insert(*binding, value);
                        }
                    }
                    expr = tail;
                    depth += 1;
                }
                K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                    expr = inner;
                    depth += 1;
                }
                _ => break,
            }
        }
        expr
    }

    fn resolve_direct_param<'a>(
        expr: &'a n::Expr,
        params: &[n::LocalId],
        aliases: &BTreeMap<n::LocalId, &'a n::Expr>,
        depth: usize,
    ) -> Option<usize> {
        if depth >= 16 {
            return None;
        }
        match &expr.kind {
            K::Local(id) => params.iter().position(|p| p == id).or_else(|| {
                aliases
                    .get(id)
                    .and_then(|bound| resolve_direct_param(bound, params, aliases, depth + 1))
            }),
            K::CallPreparation {
                statements,
                result: Some(tail),
            }
            | K::Block {
                statements,
                result: Some(tail),
            } => {
                let mut local_aliases = aliases.clone();
                for stmt in statements {
                    if let K::Let { binding, value } = &stmt.kind {
                        local_aliases.insert(*binding, value);
                    }
                }
                resolve_direct_param(tail, params, &local_aliases, depth + 1)
            }
            K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                resolve_direct_param(inner, params, aliases, depth + 1)
            }
            _ => None,
        }
    }

    fn is_separated_callee(package: &n::Package, callee: &n::Expr) -> bool {
        let Some(decl) = callee_declaration(callee) else {
            return false;
        };
        package.functions.iter().any(|f| {
            if f.declaration != decl
                || !package.safety_contracts.is_spec(decl)
                || f.interface.parameters.len() != 2
            {
                return false;
            }
            let mut aliases = BTreeMap::new();
            let body = unwrap_transparent(&f.body, &mut aliases, 0);
            let K::MemorySeparated(a, b) = &body.kind else {
                return false;
            };
            let lhs = resolve_direct_param(a, &f.interface.parameters, &aliases, 0);
            let rhs = resolve_direct_param(b, &f.interface.parameters, &aliases, 0);
            matches!((lhs, rhs), (Some(0), Some(1)) | (Some(1), Some(0)))
        })
    }

    fn resolve_trait_method_impl(
        package: &n::Package,
        interface: Id,
        member: Id,
        subject: &Term,
        match_impl: impl Fn(&n::Implementation) -> bool,
    ) -> Option<Id> {
        let method_name = package
            .traits
            .iter()
            .find(|t| t.declaration == interface)
            .and_then(|t| t.methods.iter().find(|m| m.declaration == member))
            .filter(|m| m.is_spec)
            .map(|m| m.name.as_str())?;
        let mut matched: Option<Id> = None;
        for imp in &package.implementations {
            if imp.interface != Some(interface) {
                continue;
            }
            // Reject if any competing concrete implementation matches `subject`
            // directly, unless it is the exact same matching impl we accept.
            let is_exact_concrete = imp.type_parameters.is_empty() && &imp.subject == subject;
            if is_exact_concrete || match_impl(imp) {
                let decl = imp
                    .methods
                    .iter()
                    .find(|(name, _)| name == method_name)
                    .map(|(_, id)| *id)?;
                if matched.is_some() && matched != Some(decl) {
                    return None;
                }
                matched = Some(decl);
            }
        }
        matched
    }

    fn is_ptr_as_cell_callee(package: &n::Package, callee: &n::Expr, arg: &n::Expr) -> bool {
        if !matches!(arg.ty, Term::Pointer(_)) {
            return false;
        }
        let decl = match &callee.kind {
            K::TraitMethod {
                interface,
                member,
                subject,
                ..
            } => {
                if !matches!(subject, Term::Pointer(_)) {
                    return false;
                }
                let Some(decl) = resolve_trait_method_impl(
                    package,
                    *interface,
                    *member,
                    subject,
                    |imp| {
                        imp.type_parameters.len() == 1
                            && matches!(
                                &imp.subject,
                                Term::Pointer(inner)
                                    if matches!(
                                        inner.as_ref(),
                                        Term::Rigid { declaration, .. }
                                            if *declaration == imp.type_parameters[0]
                                    )
                            )
                    },
                ) else {
                    return false;
                };
                decl
            }
            _ => match callee_declaration(callee) {
                Some(decl) => decl,
                None => return false,
            },
        };
        package.functions.iter().any(|f| {
            if f.declaration != decl
                || !package.safety_contracts.is_spec(decl)
                || f.interface.parameters.len() != 1
            {
                return false;
            }
            let mut aliases = BTreeMap::new();
            let body = unwrap_transparent(&f.body, &mut aliases, 0);
            let K::MemoryRefCellView {
                target,
                range: None,
            } = &body.kind
            else {
                return false;
            };
            resolve_direct_param(target, &f.interface.parameters, &aliases, 0) == Some(0)
        })
    }

    fn is_memory_view_identity_callee(
        package: &n::Package,
        callee: &n::Expr,
        arg: &n::Expr,
    ) -> bool {
        if arg.ty != Term::Primitive(nir::Primitive::MemoryView) {
            return false;
        }
        let decl = match &callee.kind {
            K::TraitMethod {
                interface,
                member,
                subject,
                ..
            } => {
                if *subject != Term::Primitive(nir::Primitive::MemoryView) {
                    return false;
                }
                let Some(decl) = resolve_trait_method_impl(
                    package,
                    *interface,
                    *member,
                    subject,
                    |imp| {
                        imp.type_parameters.is_empty()
                            && imp.subject == Term::Primitive(nir::Primitive::MemoryView)
                    },
                ) else {
                    return false;
                };
                decl
            }
            _ => match callee_declaration(callee) {
                Some(decl) => decl,
                None => return false,
            },
        };
        package.functions.iter().any(|f| {
            if f.declaration != decl
                || !package.safety_contracts.is_spec(decl)
                || f.interface.parameters.len() != 1
            {
                return false;
            }
            let mut aliases = BTreeMap::new();
            let body = unwrap_transparent(&f.body, &mut aliases, 0);
            resolve_direct_param(body, &f.interface.parameters, &aliases, 0) == Some(0)
        })
    }

    fn ptr_param_slot<'a>(
        expr: &'a n::Expr,
        params: &[n::LocalId],
        aliases: &BTreeMap<n::LocalId, &'a n::Expr>,
        depth: usize,
    ) -> Option<usize> {
        if depth >= 16 {
            return None;
        }
        match &expr.kind {
            K::Local(id) => {
                if let Some(slot) = params.iter().position(|p| p == id) {
                    if matches!(expr.ty, Term::Pointer(_)) {
                        Some(slot)
                    } else {
                        None
                    }
                } else {
                    aliases
                        .get(id)
                        .and_then(|bound| ptr_param_slot(bound, params, aliases, depth + 1))
                }
            }
            K::CallPreparation {
                statements,
                result: Some(tail),
            }
            | K::Block {
                statements,
                result: Some(tail),
            } => {
                let mut local_aliases = aliases.clone();
                for stmt in statements {
                    if let K::Let { binding, value } = &stmt.kind {
                        local_aliases.insert(*binding, value);
                    }
                }
                ptr_param_slot(tail, params, &local_aliases, depth + 1)
            }
            K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                ptr_param_slot(inner, params, aliases, depth + 1)
            }
            _ => None,
        }
    }

    fn view_param_slot<'a>(
        package: &n::Package,
        expr: &'a n::Expr,
        params: &[n::LocalId],
        aliases: &BTreeMap<n::LocalId, &'a n::Expr>,
        depth: usize,
    ) -> Option<usize> {
        if depth >= 16 {
            return None;
        }
        match &expr.kind {
            K::Local(id) => aliases
                .get(id)
                .and_then(|bound| view_param_slot(package, bound, params, aliases, depth + 1)),
            K::MemoryRefCellView {
                target,
                range: None,
            } => ptr_param_slot(target, params, aliases, depth + 1),
            K::Call {
                callee, arguments, ..
            } if arguments.len() == 1 => {
                if is_ptr_as_cell_callee(package, callee, &arguments[0].value) {
                    ptr_param_slot(&arguments[0].value, params, aliases, depth + 1)
                } else if is_memory_view_identity_callee(package, callee, &arguments[0].value) {
                    view_param_slot(package, &arguments[0].value, params, aliases, depth + 1)
                } else {
                    None
                }
            }
            K::CallPreparation {
                statements,
                result: Some(tail),
            }
            | K::Block {
                statements,
                result: Some(tail),
            } => {
                let mut local_aliases = aliases.clone();
                for stmt in statements {
                    if let K::Let { binding, value } = &stmt.kind {
                        local_aliases.insert(*binding, value);
                    }
                }
                view_param_slot(package, tail, params, &local_aliases, depth + 1)
            }
            K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                view_param_slot(package, inner, params, aliases, depth + 1)
            }
            _ => None,
        }
    }

    fn collect<'a>(
        package: &n::Package,
        expr: &'a n::Expr,
        params: &[n::LocalId],
        aliases: &BTreeMap<n::LocalId, &'a n::Expr>,
        out: &mut Vec<(usize, usize)>,
        depth: usize,
    ) {
        if depth >= 32 {
            return;
        }
        match &expr.kind {
            K::And(a, b) => {
                collect(package, a, params, aliases, out, depth + 1);
                collect(package, b, params, aliases, out, depth + 1);
            }
            K::CallPreparation {
                statements,
                result: Some(tail),
            }
            | K::Block {
                statements,
                result: Some(tail),
            } => {
                let mut local_aliases = aliases.clone();
                for stmt in statements {
                    if let K::Let { binding, value } = &stmt.kind {
                        local_aliases.insert(*binding, value);
                    }
                }
                collect(package, tail, params, &local_aliases, out, depth + 1);
            }
            K::MemorySeparated(a, b) => {
                if let (Some(i), Some(j)) = (
                    view_param_slot(package, a, params, aliases, 0),
                    view_param_slot(package, b, params, aliases, 0),
                ) && i != j
                {
                    let pair = if i < j { (i, j) } else { (j, i) };
                    if !out.contains(&pair) {
                        out.push(pair);
                    }
                }
            }
            K::Call {
                callee, arguments, ..
            } if arguments.len() == 2 && is_separated_callee(package, callee) => {
                // Builtin `separated(a, b)` call wrapping `MemorySeparated`.
                if let (Some(i), Some(j)) = (
                    view_param_slot(package, &arguments[0].value, params, aliases, 0),
                    view_param_slot(package, &arguments[1].value, params, aliases, 0),
                ) && i != j
                {
                    let pair = if i < j { (i, j) } else { (j, i) };
                    if !out.contains(&pair) {
                        out.push(pair);
                    }
                }
            }
            K::UnsafeScope(inner) | K::AssertReachability { value: inner, .. } => {
                collect(package, inner, params, aliases, out, depth + 1);
            }
            _ => {}
        }
    }
    let mut pairs = Vec::new();
    let empty_aliases = BTreeMap::new();
    for pre in &function.interface.preconditions {
        collect(
            package,
            pre,
            &function.interface.parameters,
            &empty_aliases,
            &mut pairs,
            0,
        );
    }
    pairs
}

/// Zero-cost erasure of specification-only nodes (`AssertReachability` and
/// spec-only `CheckPredicate`/`RequirePredicate`/`EnsurePredicate`) in concrete
/// runtime IIR expressions.
fn erase_spec_artifacts_in_expr(
    root: &mut n::Expr,
    package: &n::Package,
    fuel: &mut usize,
) -> Result<(), String> {
    use nir::program::ExprKind as K;
    nir::visit::expression_mut(root, fuel, |expr, fuel| {
        loop {
            match &mut expr.kind {
                K::AssertReachability { value, .. } => {
                    let placeholder = n::Expr {
                        ty: Term::Primitive(nir::Primitive::Void),
                        source: expr.source,
                        kind: K::Unit,
                    };
                    let inner = std::mem::replace(value.as_mut(), placeholder);
                    *expr = inner;
                }
                K::CheckPredicate(inner)
                | K::RequirePredicate(inner)
                | K::EnsurePredicate(inner) => {
                    let mut check_fuel = (*fuel).min(100_000);
                    let spec_only = nir::program::is_spec_only_predicate_in_package(
                        inner,
                        package,
                        &mut check_fuel,
                    )
                    .unwrap_or(false);
                    if spec_only {
                        expr.ty = Term::Primitive(nir::Primitive::Void);
                        expr.kind = K::Unit;
                    }
                    break;
                }
                _ => break,
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod higher_order_nf_tests {
    use super::*;
    use nir::normal_forms::{Head, Kind, Parameter as NfParameter, Role};
    use nir::{Parameter, Primitive, Sort};

    struct NoExpansion;

    impl Expansion for NoExpansion {
        fn quotes(
            &self,
            _package: &n::Package,
            _expression: &mut n::Expr,
            _caller_env_parameters: &[n::RuntimeEnvParameter],
            _caller_runtime_deliveries: &BTreeMap<nir::RuntimeId, n::Expr>,
            _next: &mut u32,
            _sources: &mut Vec<n::ExpansionSource>,
            _enums: &mut Vec<n::Enum>,
            _fuel: &mut usize,
        ) -> Result<(), String> {
            Ok(())
        }

        fn effects(
            &self,
            _package: &n::Package,
            _inline_effects: &BTreeSet<Id>,
            _expression: &mut n::Expr,
            _next: &mut u32,
            _sources: &mut Vec<n::ExpansionSource>,
            _enums: &mut Vec<n::Enum>,
            _fuel: &mut usize,
        ) -> Result<(usize, usize), String> {
            Ok((0, 0))
        }

        fn quote(
            &self,
            _package: &n::Package,
            _template: &n::Function,
            _expression: &mut n::Expr,
            _caller_env_parameters: &[n::RuntimeEnvParameter],
            _caller_runtime_deliveries: &BTreeMap<nir::RuntimeId, n::Expr>,
            _in_closure: bool,
            _next: &mut u32,
            _sources: &mut Vec<n::ExpansionSource>,
            _enums: &mut Vec<n::Enum>,
            _fuel: &mut usize,
        ) -> Result<(), String> {
            Ok(())
        }

        fn inline(
            &self,
            _package: &n::Package,
            _template: &n::Function,
            _expression: &mut n::Expr,
            _caller_env_parameters: &[n::RuntimeEnvParameter],
            _caller_runtime_deliveries: &BTreeMap<nir::RuntimeId, n::Expr>,
            _in_closure: bool,
            _next: &mut u32,
            _sources: &mut Vec<n::ExpansionSource>,
            _enums: &mut Vec<n::Enum>,
            _fuel: &mut usize,
        ) -> Result<bool, String> {
            Ok(false)
        }
    }

    #[test]
    fn instantiate_accepts_higher_order_non_type_normal_form_function() {
        let helper_decl = Id {
            package: 1,
            local: 19,
        };
        let nf_decl = Id {
            package: 1,
            local: 20,
        };
        let input_decl = Id {
            package: 1,
            local: 21,
        };
        let root_decl = Id {
            package: 1,
            local: 22,
        };
        let helper_binding = n::LocalId {
            owner: 19,
            index: 0,
        };
        let input_binding = n::LocalId {
            owner: 20,
            index: 0,
        };
        let inner_callable = Term::ComptimeFunction(Box::new(Term::Function {
            parameters: vec![Parameter {
                sort: Sort::Type,
                ty: Term::Primitive(Primitive::Type),
            }],
            result: Box::new(Term::Primitive(Primitive::Type)),
        }));
        let helper_fn = n::Function {
            interface: n::FunctionDeclaration {
                source: n::SourceRange { start: 1, end: 5 },
                declaration: helper_decl,
                name: "id_type".to_string(),
                phase: n::FunctionPhase::Comptime,
                inline: false,
                pure: true,
                is_unsafe: false,
                signature: inner_callable.clone(),
                parameters: vec![helper_binding],
                env_parameters: vec![],
                type_parameters: vec![],
                defaults: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                requirements: vec![],
                capabilities: vec![],
            },
            body: n::Expr {
                source: n::SourceRange { start: 2, end: 4 },
                ty: Term::Primitive(Primitive::Type),
                kind: K::Local(helper_binding),
            },
            runtime_deliveries: Default::default(),
        };
        let outer_sig = Term::Function {
            parameters: vec![Parameter {
                sort: Sort::Type,
                ty: Term::Primitive(Primitive::Type),
            }],
            result: Box::new(inner_callable.clone()),
        };
        let body_sig = Term::Function {
            parameters: vec![],
            result: Box::new(inner_callable.clone()),
        };
        let expected_callable = Term::NormalFormFunction(Box::new(outer_sig), None);
        let nf_head = Head {
            collector: None,
            role: Role::Opaque,
            declaration: nf_decl,
            parameters: vec![NfParameter {
                declaration: input_decl,
                binding: input_binding,
                kind: Kind::Type,
                ty: Term::Primitive(Primitive::Type),
            }],
            requirements: vec![],
        };
        let nf_fn = n::Function {
            interface: n::FunctionDeclaration {
                source: n::SourceRange { start: 6, end: 15 },
                declaration: nf_decl,
                name: "ho_nf".to_string(),
                phase: n::FunctionPhase::NormalForm,
                inline: false,
                pure: true,
                is_unsafe: false,
                signature: body_sig,
                parameters: vec![],
                env_parameters: vec![],
                type_parameters: vec![input_decl],
                defaults: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                requirements: vec![],
                capabilities: vec![],
            },
            body: n::Expr {
                source: n::SourceRange { start: 7, end: 14 },
                ty: inner_callable,
                kind: K::Function(helper_decl),
            },
            runtime_deliveries: Default::default(),
        };
        let root_fn = n::Function {
            interface: n::FunctionDeclaration {
                source: n::SourceRange { start: 20, end: 40 },
                declaration: root_decl,
                name: "root".to_string(),
                phase: n::FunctionPhase::Comptime,
                inline: false,
                pure: false,
                is_unsafe: false,
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(expected_callable.clone()),
                },
                parameters: vec![],
                env_parameters: vec![],
                type_parameters: vec![],
                defaults: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                requirements: vec![],
                capabilities: vec![],
            },
            body: n::Expr {
                source: n::SourceRange { start: 25, end: 39 },
                ty: expected_callable,
                kind: K::Function(nf_decl),
            },
            runtime_deliveries: Default::default(),
        };
        let package = n::Package {
            functions: vec![helper_fn, nf_fn, root_fn].into(),
            normal_forms: vec![nf_head].into(),
            ..Default::default()
        };
        let roots = [iir::InstanceKey {
            declaration: root_decl,
            arguments: vec![].into(),
        }];
        let dispatched = dispatch_instances_for_invocation(&package, &roots, Budget::default())
            .expect("dispatch_instances_for_invocation should admit higher-order NF callable");
        assert!(dispatched.is_empty());
        let iir_err = instantiate(
            &package,
            &roots,
            BTreeSet::new(),
            Budget::default(),
            &NoExpansion,
        )
        .expect_err("executable IIR should reject unapplied normal-form callable values");
        assert!(
            iir_err.contains("normal-form callable cannot enter executable IIR"),
            "unexpected error: {iir_err}"
        );
    }

    #[test]
    fn statics_materialize_dependencies_and_charge_fuel_in_instantiate_and_extend() {
        let source = n::SourceRange { start: 1, end: 5 };
        let struct_decl = Id {
            package: 1,
            local: 10,
        };
        let helper_decl = Id {
            package: 1,
            local: 11,
        };
        let static_decl = Id {
            package: 1,
            local: 12,
        };
        let root_decl = Id {
            package: 1,
            local: 13,
        };
        let struct_ty = Term::Nominal {
            declaration: struct_decl,
            arguments: vec![],
        };
        let struct_def = n::Struct {
            parameter_types: vec![],
            capabilities: vec![],
            requirements: vec![],
            type_parameters: vec![],
            declaration: struct_decl,
            name: "UnreferencedAtRoot".into(),
            fields: vec![("flag".into(), Term::Primitive(nir::Primitive::Bool))],
            packed: n::PackedMode::None,
        };
        let helper_fn = n::Function {
            interface: n::FunctionDeclaration {
                source,
                declaration: helper_decl,
                name: "make_flag".into(),
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: true,
                is_unsafe: false,
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(Term::Primitive(nir::Primitive::Bool)),
                },
                parameters: vec![],
                env_parameters: vec![],
                type_parameters: vec![],
                defaults: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                requirements: vec![],
                capabilities: vec![],
            },
            body: n::Expr {
                source,
                ty: Term::Primitive(nir::Primitive::Bool),
                kind: K::Literal(n::Literal::Bool(true)),
            },
            runtime_deliveries: Default::default(),
        };
        let root_fn = n::Function {
            interface: n::FunctionDeclaration {
                source,
                declaration: root_decl,
                name: "entry".into(),
                phase: n::FunctionPhase::Runtime,
                inline: false,
                pure: false,
                is_unsafe: false,
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(Term::Primitive(nir::Primitive::Void)),
                },
                parameters: vec![],
                env_parameters: vec![],
                type_parameters: vec![],
                defaults: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                requirements: vec![],
                capabilities: vec![],
            },
            body: n::Expr {
                source,
                ty: Term::Primitive(nir::Primitive::Void),
                kind: K::Unit,
            },
            runtime_deliveries: Default::default(),
        };
        let static_def = n::Static {
            declaration: static_decl,
            name: "hidden_cfg".into(),
            ty: struct_ty.clone(),
            initializer: Some(n::Expr {
                source,
                ty: struct_ty.clone(),
                kind: K::Record {
                    declaration: struct_decl,
                    fields: vec![n::Expr {
                        source,
                        ty: Term::Primitive(nir::Primitive::Bool),
                        kind: K::Call {
                            callee: Box::new(n::Expr {
                                source,
                                ty: helper_fn.interface.signature.clone(),
                                kind: K::Function(helper_decl),
                            }),
                            arguments: vec![],
                            parameter_bindings: vec![],
                            env_arguments: vec![],
                        },
                    }],
                },
            }),
        };
        let package = n::Package {
            structs: vec![struct_def].into(),
            functions: vec![helper_fn, root_fn].into(),
            statics: vec![static_def].into(),
            ..Default::default()
        };
        let roots = [iir::InstanceKey {
            declaration: root_decl,
            arguments: vec![].into(),
        }];

        // Both `instantiate` and `extend` materialize the nominal and helper function
        // referenced only through `static.ty` and `static.initializer`.
        let instantiated = instantiate(
            &package,
            &roots,
            BTreeSet::new(),
            Budget::default(),
            &NoExpansion,
        )
        .unwrap();
        assert_eq!(instantiated.statics.len(), 1);
        assert!(instantiated.nominals.iter().any(|n| n.ty == struct_ty));
        assert!(
            instantiated
                .functions
                .iter()
                .any(|f| f.key.declaration == helper_decl)
        );
        assert!(instantiated.to_string().contains("(statics\n (static"));

        let mut session = InstantiationSession::new(DeclarationSource::Borrowed(&package));
        let mut extend_budget = Budget::default();
        let extended = session
            .extend(
                &roots,
                &[],
                BTreeSet::new(),
                &mut extend_budget,
                &NoExpansion,
            )
            .unwrap();
        assert_eq!(extended.to_string(), instantiated.to_string());
        assert!(extend_budget.steps < Budget::default().steps);

        // Repeated warm extension retains materialized statics identically.
        let mut warm_budget = Budget::default();
        let warm = session
            .extend(
                &[
                    roots[0].clone(),
                    iir::InstanceKey {
                        declaration: helper_decl,
                        arguments: vec![].into(),
                    },
                ],
                &[],
                BTreeSet::new(),
                &mut warm_budget,
                &NoExpansion,
            )
            .unwrap();
        assert_eq!(warm.statics.len(), 1);

        // Tight fuel on static copy/materialization must fail cleanly without leaking partials.
        let mut exhausted = Budget {
            steps: 1,
            ..Budget::default()
        };
        assert!(
            InstantiationSession::new(DeclarationSource::Borrowed(&package))
                .extend(&roots, &[], BTreeSet::new(), &mut exhausted, &NoExpansion)
                .is_err()
        );
    }

    #[test]
    fn failed_speculative_method_resolution_preserves_unspent_fuel() {
        let package = n::Package::default();
        let non_method = n::Expr {
            source: n::SourceRange { start: 0, end: 1 },
            ty: Term::Primitive(Primitive::Bool),
            kind: K::Literal(n::Literal::Bool(true)),
        };
        let initial_fuel = 100_000usize;
        let mut fuel = initial_fuel;
        let err = resolve_method_instance_in_source(
            DeclarationSource::Borrowed(&package),
            &non_method,
            &mut fuel,
        )
        .unwrap_err();
        assert!(
            err.contains("method selection requires a trait method"),
            "{err}"
        );
        assert!(
            fuel > 0 && fuel <= initial_fuel,
            "failed speculative method selection should retain unspent fuel, got {fuel}/{initial_fuel}"
        );

        let missing_method = n::Expr {
            source: n::SourceRange { start: 0, end: 1 },
            ty: Term::Primitive(Primitive::Bool),
            kind: K::TraitMethod {
                interface: Id {
                    package: 1,
                    local: 1,
                },
                interface_arguments: vec![],
                member: Id {
                    package: 1,
                    local: 2,
                },
                subject: Term::Primitive(Primitive::I32),
                method_arguments: vec![],
            },
        };
        let mut fuel = initial_fuel;
        assert!(
            resolve_method_instance_in_source(
                DeclarationSource::Borrowed(&package),
                &missing_method,
                &mut fuel,
            )
            .is_err()
        );
        assert!(
            fuel > 0 && fuel < initial_fuel,
            "failed trait method selection should deduct spent steps without zeroing unspent fuel, got {fuel}/{initial_fuel}"
        );
    }
}
