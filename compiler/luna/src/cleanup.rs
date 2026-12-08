//! Publish concrete cleanup operations from checked acquired responsibilities.
//! Includes source control-flow, default, closure and concrete callback contexts.
mod method;

pub use method::{MethodCallCleanup, lower_method_call_cleanup};

use elaboration::{
    capabilities::World,
    materialization::DeclarationSource,
    ptc::Budget,
    verification::{
        drop::{self, AcquiredCleanup, CleanupStep},
        moves::{self, VariantSelection},
        ownership::{Place, State},
    },
};
use nir::program::Package;
use std::fmt;

pub struct Prepared {
    pub program: iir::cleanup::Program,
    pub graph: iir::Package,
}

impl fmt::Display for Prepared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(prepared-cleanup {} {})", self.program, self.graph)
    }
}

pub fn prepare(
    package: &Package,
    world: &World<'_>,
    acquired: &AcquiredCleanup,
    state: &State,
    receiver: &Place,
    variants: &[VariantSelection],
    fuel: &mut usize,
    budget: Budget,
) -> Result<Prepared, String> {
    let plan = drop::plan_cleanup_with_variants(
        package, world, acquired, state, receiver, variants, fuel,
    )?;
    let mut roots = vec![];
    let steps = lower(&plan.steps, receiver, &mut roots, &mut vec![], fuel, 0)?;
    let graph = elaboration::materialization::instantiate_with_types(
        package,
        &roots,
        std::slice::from_ref(acquired.ty()),
        Default::default(),
        budget,
    )?;
    graph.validate_cleanup_control(fuel)?;
    Ok(Prepared {
        program: iir::cleanup::Program {
            ty: acquired.ty().clone(),
            guards: variants
                .iter()
                .map(|v| (v.fields.clone(), v.index))
                .collect(),
            steps,
        },
        graph,
    })
}

fn lower(
    steps: &[CleanupStep],
    receiver: &Place,
    roots: &mut Vec<iir::InstanceKey>,
    receivers: &mut Vec<(iir::InstanceKey, nir::Term)>,
    fuel: &mut usize,
    depth: usize,
) -> Result<Vec<iir::cleanup::Step>, String> {
    if depth > 128 {
        return Err("cleanup lowering depth exhausted".into());
    }
    let mut output = vec![];
    for step in steps {
        *fuel = fuel
            .checked_sub(1)
            .ok_or("cleanup lowering budget exhausted")?;
        let relative = |place: &Place| -> Result<Vec<usize>, String> {
            if place.root != receiver.root {
                return Err("cleanup step belongs to another owner".into());
            }
            place
                .fields
                .strip_prefix(receiver.fields.as_slice())
                .map(|p| p.to_vec())
                .ok_or("cleanup step is outside its receiver".into())
        };
        output.push(match step {
            CleanupStep::SelectVariantPlan { plans } => {
                let mut cases = vec![];
                for plan in plans {
                    if &plan.receiver != receiver {
                        return Err("residual selection changes cleanup receiver".into());
                    }
                    // The enclosing program already checks the subject type.
                    // Each case retains exact tag premises and verified steps.
                    cases.push(iir::cleanup::VariantCase {
                        guards: plan
                            .variants
                            .iter()
                            .map(|v| (v.fields.clone(), v.index))
                            .collect(),
                        steps: lower(&plan.steps, receiver, roots, receivers, fuel, depth + 1)?,
                    });
                }
                iir::cleanup::Step::Select { cases }
            }
            CleanupStep::IfConstructed { place, steps } => iir::cleanup::Step::IfConstructed {
                path: relative(place)?,
                steps: lower(steps, receiver, roots, receivers, fuel, depth + 1)?,
            },
            CleanupStep::Invoke {
                selected,
                access,
                env_arguments,
            } => {
                let method = iir::InstanceKey {
                    declaration: selected.method.body,
                    arguments: selected.method.arguments.clone().into(),
                };
                if !roots.contains(&method) {
                    roots.push(method.clone());
                }
                if let Some((_, subject)) = receivers.iter().find(|(key, _)| *key == method) {
                    if subject != &selected.subject {
                        return Err("cleanup method has inconsistent receiver types".into());
                    }
                } else {
                    receivers.push((method.clone(), selected.subject.clone()));
                }
                iir::cleanup::Step::Invoke {
                    path: relative(&access.receiver)?,
                    subject: selected.subject.clone(),
                    method,
                    env_arguments: env_arguments.clone(),
                }
            }
            CleanupStep::Release { place, ty } => iir::cleanup::Step::Release {
                path: relative(place)?,
                ty: ty.clone(),
            },
            CleanupStep::DropTraitObject {
                place,
                interface,
                interface_arguments,
                env_count,
            } => iir::cleanup::Step::DropTraitObject {
                path: relative(place)?,
                interface: *interface,
                interface_arguments: interface_arguments.clone(),
                env_count: *env_count,
            },
            CleanupStep::SwitchVariant { place, branches } => {
                if branches
                    .windows(2)
                    .any(|pair| pair[0].index >= pair[1].index)
                {
                    return Err("noncanonical cleanup variant order".into());
                }
                if branches
                    .iter()
                    .enumerate()
                    .any(|(index, branch)| branch.index != index)
                {
                    let mut cases = vec![];
                    for branch in branches {
                        cases.push(iir::cleanup::VariantCase {
                            guards: vec![(relative(place)?, branch.index)],
                            steps: lower(
                                &branch.steps,
                                receiver,
                                roots,
                                receivers,
                                fuel,
                                depth + 1,
                            )?,
                        });
                    }
                    output.push(iir::cleanup::Step::Select { cases });
                    continue;
                }
                let mut output = vec![];
                for branch in branches {
                    output.push(lower(
                        &branch.steps,
                        receiver,
                        roots,
                        receivers,
                        fuel,
                        depth + 1,
                    )?);
                }
                iir::cleanup::Step::Switch {
                    path: relative(place)?,
                    branches: output,
                }
            }
        });
    }
    Ok(output)
}

#[derive(Clone, Debug)]
pub struct DynCleanup {
    pub subject: nir::Term,
    pub program: iir::cleanup::Program,
}

#[derive(Debug)]
pub struct Executable {
    pub entry: iir::InstanceKey,
    pub graph: iir::Package,
    pub schedule: iir::cleanup::Schedule,
    pub dyn_cleanups: Vec<DynCleanup>,
}

impl fmt::Display for Executable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(resource-executable (entry {}) {} {})",
            self.entry, self.schedule, self.graph
        )
    }
}

use std::sync::atomic::{AtomicUsize, Ordering};

static OUTER_PARALLEL_WORKERS: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct OuterParallelScope {
    _verification_guard: elaboration::verification::OuterParallelGuard,
}

impl Drop for OuterParallelScope {
    fn drop(&mut self) {
        OUTER_PARALLEL_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Mark that an outer parallel pool (`luna test` or `luna check`) is already
/// saturating CPU cores so inner per-entry cleanup runs sequentially instead of
/// oversubscribing threads.
pub(crate) fn enter_outer_parallel_scope() -> OuterParallelScope {
    OUTER_PARALLEL_WORKERS.fetch_add(1, Ordering::AcqRel);
    OuterParallelScope {
        _verification_guard: elaboration::verification::enter_outer_parallel_scope(),
    }
}

fn default_cleanup_parallel_jobs() -> usize {
    if OUTER_PARALLEL_WORKERS.load(Ordering::Acquire) > 0 {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(16)
}

fn cleanup_timings_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LUNA_CLEANUP_TIMINGS")
            .ok()
            .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    })
}

/// Zero-clone base + worker-delta `Copy` classification cache for parallel
/// cleanup verification levels.
#[derive(Clone, Default)]
struct CopyCache {
    base: Option<std::sync::Arc<std::collections::HashMap<nir::Term, moves::Delivery>>>,
    local: std::collections::HashMap<nir::Term, moves::Delivery>,
}

impl CopyCache {
    fn clear(&mut self) {
        self.base = None;
        self.local.clear();
    }

    fn freeze_base(&mut self) {
        if self.local.is_empty() {
            return;
        }
        let base = self
            .base
            .get_or_insert_with(|| std::sync::Arc::new(std::collections::HashMap::new()));
        let map = std::sync::Arc::make_mut(base);
        map.reserve(self.local.len());
        for (k, v) in self.local.drain() {
            map.insert(k, v);
        }
    }

    fn fork_for_worker(&self) -> Self {
        Self {
            base: self.base.clone(),
            local: std::collections::HashMap::new(),
        }
    }

    fn merge_delta(&mut self, other: Self) {
        let Self { base, local } = other;
        drop(base);
        for (k, v) in local {
            self.local.entry(k).or_insert(v);
        }
    }

    fn get_or_classify(
        &mut self,
        package: &Package,
        world: &World<'_>,
        items: &intrinsic::LangItems,
        ty: &nir::Term,
        budget: Budget,
    ) -> Result<moves::Delivery, String> {
        if let Some(delivery) = self
            .local
            .get(ty)
            .or_else(|| self.base.as_ref().and_then(|b| b.get(ty)))
        {
            return Ok(delivery.clone());
        }
        let delivery = crate::protocols::copy_delivery(package, world, items, ty, budget)?;
        self.local.insert(ty.clone(), delivery.clone());
        Ok(delivery)
    }
}

#[allow(clippy::too_many_arguments)]
fn analyze_cleanup_with_copy_cache<'a>(
    session: &mut elaboration::verification::PackageSession<'a>,
    cleanup: Option<&mut drop::CleanupSession<'a, '_>>,
    copy_cache: &mut CopyCache,
    world: &World<'_>,
    items: &intrinsic::LangItems,
    function: &nir::program::Function,
    fuel: usize,
    query_budget: Budget,
    borrows: &[(usize, nir::Term)],
    callables: &[moves::CallableParameter],
    enums: &[moves::EnumParameter],
    effects: Vec<moves::EffectResultInput>,
    fields: &[moves::BorrowedField],
    borrowed: &[moves::BorrowedCode],
    text_provenance: elaboration::verification::memory::TextProvenance,
) -> (
    Result<moves::Report, moves::Error>,
    Vec<drop::RequiredDropInstance>,
) {
    let Some(cleanup) = cleanup else {
        return (
            Err(moves::Error {
                source: function.body.source,
                reason: "Drop language item is not bound to a source trait".into(),
            }),
            vec![],
        );
    };
    let package = session.package();
    let result = moves::analyze_in_package_with_session(
        session,
        function,
        |ty| copy_cache.get_or_classify(package, world, items, ty, query_budget),
        fuel,
        Some(&mut *cleanup),
        borrows,
        callables,
        enums,
        effects,
        fields,
        borrowed,
        text_provenance,
    );
    (result, cleanup.take_missing_runtime_instances())
}

fn term_contains_str(ty: &nir::Term, fuel: &mut usize) -> Result<bool, String> {
    elaboration::verification::memory::term_contains_str(None, ty, fuel)
}

fn type_already_in_graph(graph: &iir::Package, ty: &nir::Term, depth: usize) -> bool {
    type_already_in_graph_with_lookup(ty, depth, &|candidate| {
        graph.nominals.iter().any(|n| &n.ty == candidate)
    })
}

fn type_already_in_graph_in_set(
    nominals: &std::collections::HashSet<nir::Term>,
    ty: &nir::Term,
    depth: usize,
) -> bool {
    type_already_in_graph_with_lookup(ty, depth, &|candidate| nominals.contains(candidate))
}

fn type_already_in_graph_with_lookup(
    ty: &nir::Term,
    depth: usize,
    has_nominal: &impl Fn(&nir::Term) -> bool,
) -> bool {
    if depth >= 32 {
        return false;
    }
    match ty {
        nir::Term::Primitive(_) => true,
        nir::Term::Nominal { .. } => has_nominal(ty),
        nir::Term::Optional(inner) | nir::Term::Pointer(inner) => {
            type_already_in_graph_with_lookup(inner, depth + 1, has_nominal)
        }
        nir::Term::ErrorResult { errors, result } => {
            type_already_in_graph_with_lookup(result, depth + 1, has_nominal)
                && errors
                    .iter()
                    .all(|e| type_already_in_graph_with_lookup(e, depth + 1, has_nominal))
        }
        nir::Term::Tuple(items) => items
            .iter()
            .all(|item| type_already_in_graph_with_lookup(item, depth + 1, has_nominal)),
        nir::Term::Record(fields) => fields
            .iter()
            .all(|(_, field)| type_already_in_graph_with_lookup(field, depth + 1, has_nominal)),
        nir::Term::TraitObject { .. } => true,
        nir::Term::Closure {
            environment,
            signature,
        } => {
            environment
                .iter()
                .all(|item| type_already_in_graph_with_lookup(item, depth + 1, has_nominal))
                && type_already_in_graph_with_lookup(signature, depth + 1, has_nominal)
        }
        _ => false,
    }
}

fn trait_has_self_return(
    package: &Package,
    interface: nir::DeclarationId,
    fuel: &mut usize,
) -> Result<bool, String> {
    let Some(contract) = package.traits.iter().find(|t| t.declaration == interface) else {
        return Ok(false);
    };
    for method in &contract.methods {
        if let nir::code_interfaces::MethodSignature::Callable(sig) = &method.signature
            && let nir::Term::Function { result, .. } = sig.callable_signature()
        {
            let mut ids = std::collections::BTreeSet::new();
            nir::type_computations::rigid_declarations_bounded(result, fuel, &mut ids)
                .map_err(|e| format!("dyn trait self-return inspection failed: {e}"))?;
            if ids.contains(&contract.self_parameter) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn collect_dyn_cleanups(
    package: &Package,
    graph: &iir::Package,
    cleanup_session: &mut Option<elaboration::verification::drop::CleanupSession<'_, '_>>,
    initial_roots_len: usize,
    roots: &mut Vec<iir::InstanceKey>,
    receivers: &mut Vec<(iir::InstanceKey, nir::Term)>,
    types: &mut Vec<nir::Term>,
    fuel: &mut usize,
) -> Result<Vec<DynCleanup>, String> {
    let mut subjects = Vec::new();
    for instance in &graph.functions {
        nir::visit::expressions(&instance.function, fuel, |expr, fuel| {
            if let nir::program::ExprKind::DynCast(cast) = &expr.kind {
                let needs_box = !cast.by_pointer
                    || trait_has_self_return(package, cast.interface.declaration, fuel)?;
                if needs_box && !subjects.contains(&cast.subject) {
                    subjects.push(cast.subject.clone());
                }
            }
            Ok(())
        })?;
    }
    let mut result = Vec::new();
    let mut any_missing = false;
    for subject in subjects {
        if !type_already_in_graph(graph, &subject, 0) && !types.contains(&subject) {
            types.push(subject.clone());
        }
        if let Some(session) = cleanup_session.as_mut() {
            let plan = session.plan_subject(&subject, fuel)?;
            let missing = session.take_missing_runtime_instances();
            if register_missing_roots(missing, initial_roots_len, roots, receivers)? {
                any_missing = true;
                continue;
            }
            let mut methods = vec![];
            let steps = lower(
                &plan.steps,
                &plan.receiver,
                &mut methods,
                receivers,
                fuel,
                0,
            )?;
            for method in methods {
                if !roots.contains(&method) {
                    roots.push(method);
                }
            }
            result.push(DynCleanup {
                subject: subject.clone(),
                program: iir::cleanup::Program {
                    ty: subject,
                    guards: plan
                        .variants
                        .iter()
                        .map(|v| (v.fields.clone(), v.index))
                        .collect(),
                    steps,
                },
            });
        } else {
            result.push(DynCleanup {
                subject: subject.clone(),
                program: iir::cleanup::Program {
                    ty: subject,
                    guards: vec![],
                    steps: vec![],
                },
            });
        }
    }
    if any_missing {
        return Ok(Vec::new());
    }
    Ok(result)
}

#[derive(Default)]
struct InstanceDeps {
    callees: std::collections::BTreeSet<elaboration::verification::memory::OrderedInstanceKey>,
    dynamic_or_unknown: bool,
}

fn retain_caches_for_changed(
    caches: &mut elaboration::verification::SessionCaches,
    changed: &std::collections::BTreeSet<elaboration::verification::memory::OrderedInstanceKey>,
) {
    if changed.is_empty() {
        return;
    }
    let set: std::collections::HashSet<iir::InstanceKey> =
        changed.iter().map(|key| key.0.clone()).collect();
    caches.retain_unaffected(&set);
}

#[cfg(test)]
fn affected_cleanup_instances(
    changed: &std::collections::BTreeSet<elaboration::verification::memory::OrderedInstanceKey>,
    instance_deps: &std::collections::BTreeMap<
        elaboration::verification::memory::OrderedInstanceKey,
        InstanceDeps,
    >,
    schedule_deps: &std::collections::BTreeMap<
        elaboration::verification::memory::OrderedInstanceKey,
        std::collections::BTreeSet<elaboration::verification::memory::OrderedInstanceKey>,
    >,
    borrowed_callables: &[iir::InstanceKey],
) -> std::collections::BTreeSet<elaboration::verification::memory::OrderedInstanceKey> {
    let mut affected = std::collections::BTreeSet::new();
    if changed.is_empty() {
        return affected;
    }
    let mut worklist = std::collections::VecDeque::new();
    let mut enqueue = |key: elaboration::verification::memory::OrderedInstanceKey| {
        if affected.insert(key.clone()) {
            worklist.push_back(key);
        }
    };
    for key in changed {
        enqueue(key.clone());
    }
    for key in borrowed_callables {
        enqueue(elaboration::verification::memory::OrderedInstanceKey(
            key.clone(),
        ));
    }
    for (caller, deps) in instance_deps {
        if deps.dynamic_or_unknown {
            enqueue(caller.clone());
        }
    }

    let mut callers_of: std::collections::BTreeMap<
        &elaboration::verification::memory::OrderedInstanceKey,
        Vec<&elaboration::verification::memory::OrderedInstanceKey>,
    > = std::collections::BTreeMap::new();
    for (caller, deps) in instance_deps {
        for callee in &deps.callees {
            callers_of.entry(callee).or_default().push(caller);
        }
    }
    for (caller, callees) in schedule_deps {
        for callee in callees {
            callers_of.entry(callee).or_default().push(caller);
        }
    }

    while let Some(key) = worklist.pop_front() {
        if let Some(callers) = callers_of.get(&key) {
            for &caller in callers {
                if affected.insert(caller.clone()) {
                    worklist.push_back(caller.clone());
                }
            }
        }
    }
    affected
}

/// Partition `graph.functions` indices into bottom-up topological levels via
/// Tarjan SCC condensation so callees always run before their static callers.
/// Known Drop receiver destructors (`receiver_keys`) are scheduled in an
/// earlier bottom-up tier so their cleanup footprints are published before
/// caller bodies run even before `schedule_deps` is populated.
fn build_topo_levels(
    graph: &iir::Package,
    instance_deps: &std::collections::BTreeMap<
        elaboration::verification::memory::OrderedInstanceKey,
        InstanceDeps,
    >,
    schedule_deps: &std::collections::BTreeMap<
        elaboration::verification::memory::OrderedInstanceKey,
        std::collections::BTreeSet<elaboration::verification::memory::OrderedInstanceKey>,
    >,
    receiver_keys: &std::collections::HashMap<iir::InstanceKey, nir::Term>,
) -> Vec<Vec<usize>> {
    use elaboration::verification::memory::OrderedInstanceKey;
    let n = graph.functions.len();
    if n == 0 {
        return Vec::new();
    }
    let key_to_idx: std::collections::HashMap<&iir::InstanceKey, usize> = graph
        .functions
        .iter()
        .enumerate()
        .map(|(idx, inst)| (&inst.key, idx))
        .collect();

    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (idx, inst) in graph.functions.iter().enumerate() {
        let ordered = OrderedInstanceKey(inst.key.clone());
        if let Some(deps) = instance_deps.get(&ordered) {
            for callee in &deps.callees {
                if let Some(&cidx) = key_to_idx.get(&callee.0) {
                    edges[idx].push(cidx);
                }
            }
        }
        if let Some(sdeps) = schedule_deps.get(&ordered) {
            for callee in sdeps {
                if let Some(&cidx) = key_to_idx.get(&callee.0) {
                    edges[idx].push(cidx);
                }
            }
        }
        edges[idx].sort_unstable();
        edges[idx].dedup();
    }

    // Iterative Tarjan SCC algorithm (outputs SCCs in reverse topological order:
    // callees before callers).
    let mut index_counter = 0usize;
    let mut indices = vec![usize::MAX; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack = Vec::with_capacity(n);
    let mut sccs: Vec<Vec<usize>> = Vec::new();
    let mut node_scc = vec![usize::MAX; n];

    let mut dfs_stack: Vec<(usize, usize)> = Vec::new();
    for start in (0..n).rev() {
        if indices[start] != usize::MAX {
            continue;
        }
        indices[start] = index_counter;
        lowlink[start] = index_counter;
        index_counter += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;
        dfs_stack.push((start, 0));

        while let Some((v, next_edge)) = dfs_stack.pop() {
            if next_edge < edges[v].len() {
                dfs_stack.push((v, next_edge + 1));
                let w = edges[v][next_edge];
                if indices[w] == usize::MAX {
                    indices[w] = index_counter;
                    lowlink[w] = index_counter;
                    index_counter += 1;
                    tarjan_stack.push(w);
                    on_stack[w] = true;
                    dfs_stack.push((w, 0));
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(indices[w]);
                }
            } else {
                if lowlink[v] == indices[v] {
                    let scc_id = sccs.len();
                    let mut members = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        node_scc[w] = scc_id;
                        members.push(w);
                        if w == v {
                            break;
                        }
                    }
                    members.sort_unstable_by(|a, b| b.cmp(a));
                    sccs.push(members);
                }
                if let Some(&(parent, _)) = dfs_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[v]);
                }
            }
        }
    }

    // Compute SCC depths (0 = leaves). Since Tarjan emits SCCs in reverse
    // topological order, every cross-SCC callee `c_scc` has `c_scc < scc_id`.
    let mut scc_depth = vec![0usize; sccs.len()];
    let mut scc_is_drop_tier = vec![false; sccs.len()];
    for (scc_id, members) in sccs.iter().enumerate() {
        let mut depth = 0usize;
        let mut drop_tier = members
            .iter()
            .any(|&u| receiver_keys.contains_key(&graph.functions[u].key));
        for &u in members {
            for &w in &edges[u] {
                let c_scc = node_scc[w];
                if c_scc != scc_id {
                    depth = depth.max(scc_depth[c_scc] + 1);
                    // Any callee of a Drop destructor also belongs in the Drop
                    // tier so destructors see their helpers' footprints first.
                }
            }
        }
        scc_depth[scc_id] = depth;
        scc_is_drop_tier[scc_id] = drop_tier;
        let _ = &mut drop_tier;
    }
    // Propagate Drop tier downward to callees of Drop destructors.
    for scc_id in (0..sccs.len()).rev() {
        if !scc_is_drop_tier[scc_id] {
            continue;
        }
        for &u in &sccs[scc_id] {
            for &w in &edges[u] {
                scc_is_drop_tier[node_scc[w]] = true;
            }
        }
    }

    let max_drop_depth = sccs
        .iter()
        .enumerate()
        .filter(|(id, _)| scc_is_drop_tier[*id])
        .map(|(id, _)| scc_depth[id])
        .max();
    let non_drop_offset = max_drop_depth.map_or(0, |d| d + 1);
    let max_level = sccs
        .iter()
        .enumerate()
        .map(|(id, _)| {
            if scc_is_drop_tier[id] {
                scc_depth[id]
            } else {
                non_drop_offset + scc_depth[id]
            }
        })
        .max()
        .unwrap_or(0);

    let mut levels: Vec<Vec<usize>> = vec![Vec::new(); max_level + 1];
    for (scc_id, members) in sccs.into_iter().enumerate() {
        let lvl = if scc_is_drop_tier[scc_id] {
            scc_depth[scc_id]
        } else {
            non_drop_offset + scc_depth[scc_id]
        };
        levels[lvl].extend(members);
    }
    levels.retain(|lvl| !lvl.is_empty());
    levels
}

/// Find already-scheduled functions whose analysis epoch predates an updated
/// callee's `cleanup_accesses` publication epoch.
fn stale_scheduled_instances(
    updated_keys: &std::collections::BTreeMap<
        elaboration::verification::memory::OrderedInstanceKey,
        u64,
    >,
    scheduled_epochs: &std::collections::BTreeMap<
        elaboration::verification::memory::OrderedInstanceKey,
        u64,
    >,
    instance_deps: &std::collections::BTreeMap<
        elaboration::verification::memory::OrderedInstanceKey,
        InstanceDeps,
    >,
    schedule_deps: &std::collections::BTreeMap<
        elaboration::verification::memory::OrderedInstanceKey,
        std::collections::BTreeSet<elaboration::verification::memory::OrderedInstanceKey>,
    >,
    borrowed_callables: &[iir::InstanceKey],
    dynamic_targets: Option<&std::collections::HashSet<iir::InstanceKey>>,
) -> std::collections::BTreeSet<elaboration::verification::memory::OrderedInstanceKey> {
    use elaboration::verification::memory::OrderedInstanceKey;
    let mut stale = std::collections::BTreeSet::new();
    if updated_keys.is_empty() {
        return stale;
    }
    let max_update_epoch = updated_keys.values().copied().max().unwrap_or(0);
    let max_dynamic_epoch = match dynamic_targets {
        Some(targets) => updated_keys
            .iter()
            .filter(|(k, _)| targets.contains(&k.0))
            .map(|(_, &epoch)| epoch)
            .max()
            .unwrap_or(0),
        None => max_update_epoch,
    };

    // Build reverse dependency graph once for all updated keys.
    let mut callers_of: std::collections::BTreeMap<
        &OrderedInstanceKey,
        Vec<&OrderedInstanceKey>,
    > = std::collections::BTreeMap::new();
    for (caller, deps) in instance_deps {
        for callee in &deps.callees {
            callers_of.entry(callee).or_default().push(caller);
        }
    }
    for (caller, callees) in schedule_deps {
        for callee in callees {
            callers_of.entry(callee).or_default().push(caller);
        }
    }

    // Track the highest update epoch affecting each node (strict callers, plus
    // dynamic_or_unknown and borrowed_callable functions).
    let mut required_epoch: std::collections::BTreeMap<OrderedInstanceKey, u64> =
        std::collections::BTreeMap::new();
    let mut worklist: std::collections::VecDeque<(OrderedInstanceKey, u64)> =
        std::collections::VecDeque::new();

    for (changed_key, &epoch) in updated_keys {
        if let Some(callers) = callers_of.get(changed_key) {
            for &caller in callers {
                let entry = required_epoch.entry(caller.clone()).or_insert(0);
                if epoch > *entry {
                    *entry = epoch;
                    worklist.push_back((caller.clone(), epoch));
                }
            }
        }
    }
    for key in borrowed_callables {
        let ordered = OrderedInstanceKey(key.clone());
        let entry = required_epoch.entry(ordered.clone()).or_insert(0);
        if max_update_epoch > *entry {
            *entry = max_update_epoch;
            worklist.push_back((ordered, max_update_epoch));
        }
    }
    if max_dynamic_epoch > 0 {
        for (caller, deps) in instance_deps {
            if deps.dynamic_or_unknown {
                let entry = required_epoch.entry(caller.clone()).or_insert(0);
                if max_dynamic_epoch > *entry {
                    *entry = max_dynamic_epoch;
                    worklist.push_back((caller.clone(), max_dynamic_epoch));
                }
            }
        }
    }

    while let Some((node, epoch)) = worklist.pop_front() {
        if required_epoch.get(&node).copied().unwrap_or(0) > epoch {
            continue;
        }
        if let Some(callers) = callers_of.get(&node) {
            for &caller in callers {
                let entry = required_epoch.entry(caller.clone()).or_insert(0);
                if epoch > *entry {
                    *entry = epoch;
                    worklist.push_back((caller.clone(), epoch));
                }
            }
        }
    }

    for (node, req_epoch) in required_epoch {
        if scheduled_epochs
            .get(&node)
            .is_some_and(|&analyzed_epoch| analyzed_epoch < req_epoch)
        {
            stale.insert(node);
        }
    }
    stale
}

/// Publish schedules for every reachable concrete function, including captured
/// destructors. Unmapped responsibilities are rejected before execution.
fn field_borrows(
    session: &mut elaboration::verification::PackageSession<'_>,
    function: &nir::program::Function,
    text_provenance: elaboration::verification::memory::TextProvenance,
    fuel: &mut usize,
) -> Result<Vec<moves::BorrowedField>, String> {
    let nir::Term::Function { parameters, .. } = function.signature.callable_signature() else {
        return Err("field borrow analysis lacks a callable signature".into());
    };
    let mut fields = vec![];
    for (parameter, input) in parameters.iter().enumerate() {
        if input.sort != nir::Sort::Runtime
            && matches!(
                input.ty,
                nir::Term::Primitive(nir::Primitive::Type) | nir::Term::ClosureContextType
            )
        {
            continue;
        }
        // Closure code identity is supplied separately, but its owned
        // environment still needs parameter-relative pointee premises.
        for leaf in session.pointer_input_layout(&input.ty, text_provenance, fuel)? {
            let path = leaf.input_fields;
            let pointee = leaf.pointee;
            if !path.is_empty() {
                fields.push(moves::BorrowedField {
                    parameter,
                    fields: path,
                    pointee,
                });
            }
        }
    }
    for (offset, env) in function.env_parameters.iter().enumerate() {
        let parameter = parameters.len() + offset;
        for leaf in session.pointer_input_layout(&env.ty, text_provenance, fuel)? {
            let path = leaf.input_fields;
            let pointee = leaf.pointee;
            if !path.is_empty() {
                fields.push(moves::BorrowedField {
                    parameter,
                    fields: path,
                    pointee,
                });
            }
        }
    }
    Ok(fields)
}

fn register_missing_roots(
    missing: Vec<drop::RequiredDropInstance>,
    initial_roots_len: usize,
    roots: &mut Vec<iir::InstanceKey>,
    receivers: &mut Vec<(iir::InstanceKey, nir::Term)>,
) -> Result<bool, String> {
    if missing.is_empty() {
        return Ok(false);
    }
    for item in missing {
        let method = iir::InstanceKey {
            declaration: item.declaration,
            arguments: item.arguments.into(),
        };
        if roots[..initial_roots_len].contains(&method) {
            return Err("destructor runtime instance was not materialized".into());
        }
        if !roots.contains(&method) {
            roots.push(method.clone());
        }
        if let Some((_, subject)) = receivers.iter().find(|(key, _)| *key == method) {
            if subject != &item.subject {
                return Err("cleanup method has inconsistent receiver types".into());
            }
        } else {
            receivers.push((method, item.subject));
        }
    }
    Ok(true)
}

fn register_missing_roots_indexed(
    missing: Vec<drop::RequiredDropInstance>,
    initial_roots_len: usize,
    roots: &mut Vec<iir::InstanceKey>,
    roots_set: &mut std::collections::HashSet<iir::InstanceKey>,
    receivers: &mut Vec<(iir::InstanceKey, nir::Term)>,
    receivers_map: &mut std::collections::HashMap<iir::InstanceKey, nir::Term>,
) -> Result<bool, String> {
    if missing.is_empty() {
        return Ok(false);
    }
    for item in missing {
        let method = iir::InstanceKey {
            declaration: item.declaration,
            arguments: item.arguments.into(),
        };
        if roots_set.contains(&method) && roots[..initial_roots_len].contains(&method) {
            return Err("destructor runtime instance was not materialized".into());
        }
        if roots_set.insert(method.clone()) {
            roots.push(method.clone());
        }
        if let Some(subject) = receivers_map.get(&method) {
            if subject != &item.subject {
                return Err("cleanup method has inconsistent receiver types".into());
            }
        } else {
            receivers_map.insert(method.clone(), item.subject.clone());
            receivers.push((method, item.subject));
        }
    }
    Ok(true)
}

enum InstanceOutcome {
    HigherOrder,
    BorrowedCallable {
        key: iir::InstanceKey,
    },
    Deferred {
        missing: Vec<drop::RequiredDropInstance>,
        nested: bool,
        cleanup_accesses: Vec<(iir::InstanceKey, Vec<nir::program::RuntimeCleanupAccess>)>,
    },
    Completed {
        key: iir::InstanceKey,
        functions: Vec<iir::cleanup::FunctionSchedule>,
        closure_definitions: Vec<iir::cleanup::ClosureDefinition>,
        aliases: Vec<iir::cleanup::ContextAlias>,
        schedule_deps: Vec<elaboration::verification::memory::OrderedInstanceKey>,
        new_roots: Vec<iir::InstanceKey>,
        new_receivers: Vec<(iir::InstanceKey, nir::Term)>,
        new_types: Vec<nir::Term>,
        cleanup_accesses: Vec<(iir::InstanceKey, Vec<nir::program::RuntimeCleanupAccess>)>,
    },
}

#[allow(clippy::too_many_arguments)]
fn analyze_single_instance<'a, 'w>(
    instance: &iir::FunctionInstance,
    entry: &iir::InstanceKey,
    package: &'a Package,
    graph: &iir::Package,
    nominal_types_in_graph: &std::collections::HashSet<nir::Term>,
    receivers_map: &std::collections::HashMap<iir::InstanceKey, nir::Term>,
    world: &'a World<'w>,
    items: &intrinsic::LangItems,
    text_provenance: elaboration::verification::memory::TextProvenance,
    budget: Budget,
    verification_session: &mut elaboration::verification::PackageSession<'a>,
    mut cleanup_session: Option<&mut drop::CleanupSession<'a, 'w>>,
    copy_cache: &mut CopyCache,
    fuel: &mut usize,
    record_subtimings: bool,
) -> Result<InstanceOutcome, String> {
    use elaboration::verification::moves::{CleanupAction, CleanupReason};
    use iir::cleanup::{
        Action, Boundary, ContextKey, DiscardCleanup, FunctionSchedule, Site, Target,
    };
    use nir::program::ExprKind as K;

    // Higher-order bodies are verified against each call's concrete
    // inputs below, never published as an unconditional root schedule.
    let t_ho = record_subtimings.then(|| crate::timings::phase("host_prep_ho_check"));
    let env_parameter_types = instance
        .function
        .env_parameters
        .iter()
        .map(|env| env.ty.clone())
        .collect::<Vec<_>>();
    let is_ho = !verification_session
        .callable_parameter_paths(
            &instance.function.signature,
            fuel,
            instance.function.body.source,
        )
        .map_err(|error| error.to_string())?
        .is_empty()
        || !verification_session
            .effect_result_slots_for_function(&instance.function, &env_parameter_types, fuel)
            .map_err(|error| error.to_string())?
            .is_empty();
    drop(t_ho);
    if is_ho {
        if &instance.key == entry {
            return Err("higher-order entry requires callable input context".into());
        }
        return Ok(InstanceOutcome::HigherOrder);
    }
    *fuel = fuel
        .checked_sub(1)
        .ok_or("source cleanup function budget exhausted")?;
    let function = &instance.function;
    let mut borrows = vec![];
    let mut fields = vec![];
    let mut independent_report = None;
    if let Some(subject) = receivers_map.get(&instance.key) {
        borrows.push((0, subject.clone()));
        for (offset, env) in function.env_parameters.iter().enumerate() {
            if let Some((_, env_subject)) =
                verification_session.pointer_representation(&env.ty, fuel)?
            {
                borrows.push((1 + offset, env_subject));
            }
        }
    } else if &instance.key != entry {
        let nir::Term::Function { parameters, .. } = function.signature.callable_signature() else {
            return Err("cleanup function lacks a callable signature".into());
        };
        for (index, parameter) in parameters.iter().enumerate() {
            if let Some((_, subject)) =
                verification_session.pointer_representation(&parameter.ty, fuel)?
            {
                borrows.push((index, subject));
            }
        }
        for (offset, env) in function.env_parameters.iter().enumerate() {
            if let Some((_, subject)) =
                verification_session.pointer_representation(&env.ty, fuel)?
            {
                borrows.push((parameters.len() + offset, subject));
            }
        }
        fields = field_borrows(verification_session, function, text_provenance, fuel)?;
        let mut precomputed_memory: Option<Result<elaboration::verification::memory::Summary, String>> =
            None;
        let mut skip_speculative = false;
        if !fields.is_empty() {
            // Check the fast memory footprint first (~0.01ms): if the body
            // provably accesses a borrowed pointer field in `fields`, a
            // speculative pass with `fields = &[]` is guaranteed to fail and
            // can be skipped cleanly without losing precision for pass-through
            // functions that never dereference their pointer fields.
            let t_mem =
                record_subtimings.then(|| crate::timings::phase("host_prep_infer_memory"));
            let mem_res = verification_session.infer_memory(
                instance.key.declaration,
                &instance.key.arguments,
                text_provenance,
                fuel,
            );
            drop(t_mem);
            if let Ok(ref footprint) = mem_res {
                skip_speculative = footprint.accesses.iter().any(|access| {
                    fields.iter().any(|f| {
                        f.parameter == access.target.parameter
                            && f.fields == access.target.input_fields
                    })
                });
            }
            precomputed_memory = Some(mem_res);
        }
        if !fields.is_empty() && !skip_speculative {
            // Moving an aggregate need not borrow its pointees. Try an
            // unconditional plan before demanding field validity.
            let t_spec = record_subtimings
                .then(|| crate::timings::phase("host_prep_speculative_cleanup"));
            let allowance = (*fuel / 2).min(4096);
            let (result, missing) = analyze_cleanup_with_copy_cache(
                verification_session,
                cleanup_session.as_deref_mut(),
                copy_cache,
                world,
                items,
                function,
                allowance,
                budget,
                &borrows,
                &[],
                &[],
                vec![],
                &[],
                &[],
                text_provenance,
            );
            drop(t_spec);
            if !missing.is_empty() {
                return Ok(InstanceOutcome::Deferred {
                    missing,
                    nested: false,
                    cleanup_accesses: Vec::new(),
                });
            }
            match result {
                Ok(report) => {
                    fields.clear();
                    independent_report = Some(report);
                }
                Err(_) => *fuel -= allowance,
            }
        }
        if !borrows.is_empty() || !fields.is_empty() {
            // Non-entry pointer calls are checked by the caller's memory
            // analysis. Only supported, initialization-preserving body
            // footprints justify these conditional parameter roots.
            let mem_res = match precomputed_memory {
                Some(res) => res,
                None => {
                    let t_mem =
                        record_subtimings.then(|| crate::timings::phase("host_prep_infer_memory"));
                    let res = verification_session.infer_memory(
                        instance.key.declaration,
                        &instance.key.arguments,
                        text_provenance,
                        fuel,
                    );
                    drop(t_mem);
                    res
                }
            };
            let footprint = match mem_res {
                Ok(footprint) => footprint,
                // Like owned callbacks, borrowed callbacks need each
                // invocation's code premises, never a root schedule.
                Err(reason)
                    if reason.contains("dynamic call requires a richer memory contract") =>
                {
                    *fuel = fuel
                        .checked_sub(1)
                        .ok_or("borrowed callable schedule budget exhausted")?;
                    return Ok(InstanceOutcome::BorrowedCallable {
                        key: instance.key.clone(),
                    });
                }
                Err(reason) => {
                    return Err(format!("borrowed helper {}: {reason}", function.name));
                }
            };
            if &footprint.signature != function.signature.callable_signature() {
                return Err("borrowed helper signature disagrees with memory footprint".into());
            }
        }
    }
    let report = if let Some(report) = independent_report {
        report
    } else {
        let t_an =
            record_subtimings.then(|| crate::timings::phase("host_prep_analyze_cleanup"));
        let (result, missing) = analyze_cleanup_with_copy_cache(
            verification_session,
            cleanup_session.as_deref_mut(),
            copy_cache,
            world,
            items,
            function,
            *fuel,
            budget,
            &borrows,
            &[],
            &[],
            vec![],
            &fields,
            &[],
            text_provenance,
        );
        drop(t_an);
        if !missing.is_empty() {
            return Ok(InstanceOutcome::Deferred {
                missing,
                nested: false,
                cleanup_accesses: Vec::new(),
            });
        }
        result.map_err(|e| e.to_string())?
    };
    if cleanup_session.is_some() {
        let _ = moves::seed_return_result_in_session(
            verification_session,
            instance.key.declaration,
            &instance.key.arguments,
            text_provenance,
            true,
            function,
            &report,
            fuel,
        );
    }
    if report.borrowed_parameters != borrows || report.borrowed_fields != fields {
        return Err("cleanup report disagrees with borrowed entry premises".into());
    }

    let mut local_functions: Vec<FunctionSchedule> = Vec::new();
    let mut local_closures: Vec<iir::cleanup::ClosureDefinition> = Vec::new();
    let mut local_aliases: Vec<iir::cleanup::ContextAlias> = Vec::new();
    let mut local_schedule_deps: Vec<elaboration::verification::memory::OrderedInstanceKey> =
        Vec::new();
    let mut local_roots: Vec<iir::InstanceKey> = Vec::new();
    let mut local_receivers: Vec<(iir::InstanceKey, nir::Term)> = Vec::new();
    let mut local_types: Vec<nir::Term> = Vec::new();
    let mut local_cleanup_accesses: Vec<(
        iir::InstanceKey,
        Vec<nir::program::RuntimeCleanupAccess>,
    )> = Vec::new();
    let mut seen_contexts: std::collections::HashSet<Vec<ContextKey>> =
        std::collections::HashSet::new();

    let mut scopes = std::collections::VecDeque::from([(vec![], function.clone(), report, vec![])]);
    let mut named_contexts: Vec<(
        Vec<ContextKey>,
        iir::InstanceKey,
        Vec<moves::CallableParameter>,
        Vec<moves::EnumParameter>,
        Vec<moves::EffectResultInput>,
        Vec<moves::BorrowedCode>,
    )> = vec![];
    let t_scopes = record_subtimings.then(|| crate::timings::phase("host_prep_scopes_lower"));
    while let Some((context, scope, report, observations)) = scopes.pop_front() {
        let footprint_key = if context.is_empty() {
            Some(&instance.key)
        } else if let Some(ContextKey::Function { callee, .. }) = context.last() {
            Some(callee)
        } else {
            None
        };
        if let Some(footprint_key) = footprint_key
            .filter(|_| !report.borrowed_parameters.is_empty() || !report.borrowed_fields.is_empty())
        {
            let accesses = report
                .cleanup_memory_accesses(package, fuel)
                .map_err(|reason| format!("cleanup memory export for {}: {reason}", scope.name))?;
            if !accesses.is_empty() {
                let converted: Vec<nir::program::RuntimeCleanupAccess> = accesses
                    .into_iter()
                    .map(|access| nir::program::RuntimeCleanupAccess {
                        parameter: access.target.parameter,
                        input_fields: access.target.input_fields,
                        through: access.target.through,
                        conditions: access.target.conditions,
                        fields: access.target.fields,
                        ty: access.ty,
                        write: access.write,
                        read_value: access.read_value,
                    })
                    .collect();
                local_cleanup_accesses.push((footprint_key.clone(), converted));
            }
        }

        if let Some(ContextKey::Function { callee, .. }) = context.last() {
            named_contexts.push((
                context.clone(),
                callee.clone(),
                report.callable_parameters.clone(),
                report.enum_parameters.clone(),
                moves::copy_effect_inputs(&report.effect_parameters, fuel, scope.body.source)
                    .map_err(|e| e.to_string())?,
                moves::copy_borrowed_code(&report.borrowed_code, fuel, scope.body.source)
                    .map_err(|e| e.to_string())?,
            ));
        }
        if !report.deferred_calls.is_empty() {
            return Err("executable cleanup contains unresolved callable obligations".into());
        }
        *fuel = fuel
            .checked_sub(1)
            .ok_or("cleanup scope budget exhausted")?;
        if !seen_contexts.insert(context.clone()) {
            return Err("ambiguous repeated cleanup context".into());
        }
        let function = &scope;
        let mut default_roots = vec![];
        let mut hooks = if context.is_empty()
            || matches!(
                context.last(),
                Some(ContextKey::Closure { .. } | ContextKey::Function { .. })
            ) {
            vec![(function.body.source, Boundary::FunctionEnd)]
        } else if matches!(context.last(), Some(ContextKey::EffectHandler { .. })) {
            vec![(function.body.source, Boundary::HandlerEnd)]
        } else {
            vec![]
        };
        let mut discard_hooks = vec![];
        let mut projection_hooks =
            if matches!(context.last(), Some(ContextKey::EffectHandler { .. })) {
                vec![function.body.source]
            } else {
                vec![]
            };
        let mut callee_hooks = vec![];
        let mut prepared_hooks = vec![];
        let mut result_hooks = vec![function.body.source];
        hooks.extend(
            function
                .preconditions
                .iter()
                .map(|p| (p.source, Boundary::PredicateFailure)),
        );
        iir::visit::expressions_in_scope_with_observations(
            function,
            &observations,
            fuel,
            |expr, fuel| {
                if !matches!(expr.kind, K::CallPreparation { .. })
                    && !expr.shares_discard_temporary_boundary()
                {
                    hooks.push((expr.source, Boundary::TemporaryEnd));
                }
                if let K::Match { arms, .. } = &expr.kind {
                    for arm in arms {
                        projection_hooks.push(arm.body.source);
                        collect_pattern_then_hooks(
                            &arm.pattern,
                            &mut projection_hooks,
                            &mut hooks,
                            fuel,
                        )?;
                        if !arm.body.opens_block_scope() {
                            hooks.push((arm.body.source, Boundary::ScopeEnd));
                        }
                    }
                }
                if let K::EnumName(value) = &expr.kind {
                    projection_hooks.push(value.source);
                }
                if let K::LetPattern { pattern, value, .. } = &expr.kind {
                    projection_hooks.push(expr.source);
                    projection_hooks.push(value.source);
                    collect_pattern_then_hooks(pattern, &mut projection_hooks, &mut hooks, fuel)?;
                }
                if let K::AnonymousField { value, .. } | K::Field { value, .. } = &expr.kind {
                    if !matches!(
                        value.kind,
                        K::AnonymousField { .. } | K::Field { .. } | K::Local(_)
                    ) {
                        projection_hooks.push(value.source);
                    }
                }
                if matches!(expr.kind, K::Return(_)) {
                    result_hooks.push(expr.source);
                }
                if let K::Discard(value) = &expr.kind {
                    discard_hooks.push((expr.source, value.source));
                }
                match &expr.kind {
                    K::Tuple(fields)
                    | K::Object { fields, .. }
                    | K::AnonymousRecord { fields }
                    | K::Record { fields, .. }
                    | K::Variant { fields, .. } => {
                        for (slot, value) in fields.iter().enumerate() {
                            prepared_hooks.push((expr.source, slot, value.source));
                        }
                    }
                    K::ErrorConvert { value, .. } => {
                        prepared_hooks.push((expr.source, 0, value.source));
                    }
                    K::Closure { captures, .. } => {
                        for (slot, capture) in captures.iter().enumerate() {
                            prepared_hooks.push((
                                expr.source,
                                slot,
                                capture
                                    .value
                                    .as_ref()
                                    .map_or(expr.source, |value| value.source),
                            ));
                        }
                    }
                    K::Call {
                        callee, arguments, ..
                    } => {
                        callee_hooks.push(callee.source);
                        if !matches!(
                            callee.kind,
                            K::Local(_)
                                | K::Function(_)
                                | K::FunctionInstance { .. }
                                | K::TraitMethod { .. }
                        ) {
                            projection_hooks.push(callee.source);
                        }
                        hooks.push((expr.source, Boundary::InterfacePreconditionFailure));
                        if matches!(callee.kind, K::TraitMethod { .. }) {
                            hooks.push((expr.source, Boundary::InterfacePostconditionFailure));
                            let nir::Term::Function { parameters, .. } =
                                callee.ty.callable_signature()
                            else {
                                return Err(
                                    "interface result cleanup lacks a callable signature".into(),
                                );
                            };
                            prepared_hooks.push((expr.source, parameters.len(), expr.source));
                        }
                        for argument in arguments {
                            if argument.is_default {
                                hooks.push((
                                    expr.source,
                                    Boundary::DefaultFailure(argument.parameter),
                                ));
                                default_roots.push((
                                    ContextKey::Default {
                                        construction: expr.source,
                                        parameter: argument.parameter,
                                    },
                                    argument.value.clone(),
                                ));
                            }
                            prepared_hooks.push((
                                expr.source,
                                argument.parameter,
                                argument.value.source,
                            ));
                        }
                    }
                    _ => (),
                }
                if iir::effects::suspension_boundary(expr) {
                    hooks.push((expr.source, Boundary::EffectEscape));
                    hooks.push((expr.source, Boundary::EffectReturn));
                    result_hooks.push(expr.source);
                }
                if let K::EffectRequest { arguments, .. } = &expr.kind {
                    for (slot, argument) in arguments.iter().enumerate() {
                        prepared_hooks.push((expr.source, slot, argument.source));
                    }
                }
                if matches!(&expr.kind, K::EffectHandle { handlers, .. }
                if handlers.iter().any(|h| matches!(h.abi, nir::effects::Abi::DirectPassing | nir::effects::Abi::Capturing)))
                {
                    hooks.push((expr.source, Boundary::PredicateFailure));
                }
                let hook = match &expr.kind {
                    K::Block { .. } | K::CallPreparation { .. } => {
                        Some((expr.source, Boundary::ScopeEnd))
                    }
                    K::Return(_) => Some((expr.source, Boundary::Return)),
                    K::EffectResume(_) => Some((expr.source, Boundary::EffectResume)),
                    K::Break(_) => Some((expr.source, Boundary::Break)),
                    K::Continue(_) => Some((expr.source, Boundary::Continue)),
                    K::Assign { .. } => Some((expr.source, Boundary::Replacement)),
                    K::RequirePredicate(condition)
                    | K::EnsurePredicate(condition)
                    | K::CheckPredicate(condition) => {
                        Some((condition.source, Boundary::PredicateFailure))
                    }
                    K::Call { .. }
                    | K::Intrinsic { .. }
                    | K::EffectRequest {
                        abi: nir::effects::Abi::Direct
                            | nir::effects::Abi::Capturing
                            | nir::effects::Abi::Async,
                        ..
                    } => Some((expr.source, Boundary::PredicateFailure)),
                    _ => None,
                };
                if let Some(hook) = hook {
                    hooks.push(hook);
                }
                Ok(())
            },
        )?;
        for site in &report.cleanup_sites {
            let boundary = match site.reason {
                CleanupReason::EffectBreak(id) => Some(Boundary::EffectBreak(id)),
                CleanupReason::EffectContinue(id) => Some(Boundary::EffectContinue(id)),
                _ => None,
            };
            if let Some(boundary) = boundary {
                if !hooks.contains(&(site.source, Boundary::EffectEscape)) {
                    return Err("effect loop edge has no suspension boundary".into());
                }
                if !hooks.contains(&(site.source, boundary)) {
                    hooks.push((site.source, boundary));
                }
            }
        }
        if !function.postconditions.is_empty() {
            for origin in result_hooks {
                if function.result_binding.is_none() {
                    prepared_hooks.push((origin, 0, origin));
                }
                for condition in &function.postconditions {
                    hooks.push((condition.source, Boundary::PostconditionFailure(origin)));
                }
            }
        }
        for call in report.named_calls {
            let key = match &call.callee.kind {
                K::Function(declaration) => iir::InstanceKey {
                    declaration: *declaration,
                    arguments: vec![].into(),
                },
                K::FunctionInstance {
                    declaration,
                    arguments,
                } => iir::InstanceKey {
                    declaration: *declaration,
                    arguments: arguments.clone().into(),
                },
                _ => return Err("named callable context lacks a static instance".into()),
            };
            let child = graph
                .function(&key)
                .ok_or("named callable instance is missing")?
                .function
                .clone();
            if child.signature.callable_signature() != call.callee.ty.callable_signature() {
                return Err("named callable context signature mismatch".into());
            }
            let mut recursive_target = None;
            for (ancestor, callee, callables, enums, effects, borrowed_code) in &named_contexts {
                *fuel = fuel
                    .checked_sub(ancestor.len() + 1)
                    .ok_or("recursive cleanup context budget exhausted")?;
                if callee == &key
                    && context.starts_with(ancestor)
                    && callables == &call.callables
                    && enums == &call.enums
                    && effects == &call.effects
                    && borrowed_code == &call.borrowed_code
                {
                    recursive_target = Some(ancestor.clone());
                    break;
                }
            }
            if let Some(target) = recursive_target {
                local_schedule_deps.push(
                    elaboration::verification::memory::OrderedInstanceKey(key.clone()),
                );
                let mut recursive_context = context.clone();
                recursive_context.push(ContextKey::Function {
                    call: call.source,
                    callee: key.clone(),
                });
                let alias = iir::cleanup::ContextAlias {
                    instance: instance.key.clone(),
                    context: recursive_context,
                    target,
                };
                if let Some(previous) = local_aliases.iter().find(|previous| {
                    previous.instance == alias.instance && previous.context == alias.context
                }) {
                    if previous != &alias {
                        return Err("ambiguous recursive cleanup context".into());
                    }
                } else {
                    local_aliases.push(alias);
                }
                continue;
            }
            if context.len() >= 128 {
                return Err("named callable context depth exhausted".into());
            }
            let mut borrows = vec![];
            if let nir::Term::Function { parameters, .. } = child.signature.callable_signature() {
                for (slot, parameter) in parameters.iter().enumerate() {
                    if let Some((_, subject)) =
                        verification_session.pointer_representation(&parameter.ty, fuel)?
                    {
                        borrows.push((slot, subject));
                    }
                }
                for (offset, env) in child.env_parameters.iter().enumerate() {
                    if let Some((_, subject)) =
                        verification_session.pointer_representation(&env.ty, fuel)?
                    {
                        borrows.push((parameters.len() + offset, subject));
                    }
                }
            }
            let mut fields = field_borrows(verification_session, &child, text_provenance, fuel)?;
            let mut independent_invocation = None;
            if !fields.is_empty() && call.borrowed_code.is_empty() {
                let effects = moves::copy_effect_inputs(&call.effects, fuel, call.source)
                    .map_err(|e| e.to_string())?;
                let allowance = (*fuel / 2).min(4096);
                let (result, missing) = analyze_cleanup_with_copy_cache(
                    verification_session,
                    cleanup_session.as_deref_mut(),
                    copy_cache,
                    world,
                    items,
                    &child,
                    allowance,
                    budget,
                    &borrows,
                    &call.callables,
                    &call.enums,
                    effects,
                    &[],
                    &[],
                    text_provenance,
                );
                if !missing.is_empty() {
                    return Ok(InstanceOutcome::Deferred {
                        missing,
                        nested: true,
                        cleanup_accesses: local_cleanup_accesses,
                    });
                }
                match result {
                    Ok(report) => {
                        fields.clear();
                        independent_invocation = Some(report);
                    }
                    Err(_) => *fuel -= allowance,
                }
            }
            if !borrows.is_empty() || !fields.is_empty() {
                let (result, missing) = crate::protocols::infer_borrowed_callable_memory_in_session(
                    verification_session,
                    cleanup_session.as_deref_mut(),
                    key.declaration,
                    &key.arguments,
                    &call.callables,
                    &call.enums,
                    &call.effects,
                    &call.borrowed_code,
                    text_provenance,
                    fuel,
                    call.source,
                );
                if !missing.is_empty() {
                    return Ok(InstanceOutcome::Deferred {
                        missing,
                        nested: true,
                        cleanup_accesses: local_cleanup_accesses,
                    });
                }
                let footprint = result?;
                if footprint.signature != child.signature {
                    return Err(
                        "contextual helper signature disagrees with memory footprint".into(),
                    );
                }
            }
            let invocation = if let Some(report) = independent_invocation {
                report
            } else {
                let effects = moves::copy_effect_inputs(&call.effects, fuel, call.source)
                    .map_err(|e| e.to_string())?;
                let (result, missing) = analyze_cleanup_with_copy_cache(
                    verification_session,
                    cleanup_session.as_deref_mut(),
                    copy_cache,
                    world,
                    items,
                    &child,
                    *fuel,
                    budget,
                    &borrows,
                    &call.callables,
                    &call.enums,
                    effects,
                    &fields,
                    &call.borrowed_code,
                    text_provenance,
                );
                if !missing.is_empty() {
                    return Ok(InstanceOutcome::Deferred {
                        missing,
                        nested: true,
                        cleanup_accesses: local_cleanup_accesses,
                    });
                }
                result.map_err(|e| e.to_string())?
            };
            if invocation.borrowed_parameters != borrows || invocation.borrowed_fields != fields {
                return Err("contextual cleanup report disagrees with borrowed premises".into());
            }
            if invocation.callable_parameters != call.callables
                || invocation.enum_parameters != call.enums
                || invocation.effect_parameters != call.effects
                || invocation.borrowed_code != call.borrowed_code
            {
                return Err("named callable context lost its input premises".into());
            }
            local_schedule_deps.push(elaboration::verification::memory::OrderedInstanceKey(
                key.clone(),
            ));
            let mut child_context = context.clone();
            child_context.push(ContextKey::Function {
                call: call.source,
                callee: key,
            });
            scopes.push_back((child_context, child, invocation, vec![]));
        }
        for handler in report.handlers {
            let mut child = scope.clone();
            child.body = handler.definition.body;
            child.signature = nir::Term::Function {
                parameters: vec![],
                result: Box::new(handler.result),
            };
            child.parameters.clear();
            child.defaults.clear();
            let mut observations =
                nir::visit::into_pattern_observations(handler.definition.pattern, fuel)?;
            observations.extend(handler.definition.guard);
            child.preconditions.clear();
            child.postconditions.clear();
            child.entry_snapshots.clear();
            child.result_binding = None;
            let mut child_context = context.clone();
            child_context.push(ContextKey::EffectHandler {
                installation: handler.installation,
                handler: handler.handler,
                arm: handler.arm,
            });
            scopes.push_back((child_context, child, handler.invocation, observations));
        }
        for closure in report.closures.into_iter().filter(|closure| closure.invoked) {
            let K::Closure {
                parameters, body, ..
            } = &closure.definition.kind
            else {
                return Err("closure report has no definition".into());
            };
            let mut child = scope.clone();
            child.body = body.as_ref().clone();
            child.signature = closure.definition.ty.callable_signature().clone();
            child.parameters = parameters.clone();
            child.defaults.clear();
            child.preconditions.clear();
            child.postconditions.clear();
            child.entry_snapshots.clear();
            child.result_binding = None;
            let mut child_context = context.clone();
            child_context.push(ContextKey::Closure {
                call: closure.source,
                definition: closure.definition.source,
            });
            local_closures.push(iir::cleanup::ClosureDefinition {
                instance: instance.key.clone(),
                context: child_context.clone(),
                definition: closure.definition,
            });
            scopes.push_back((child_context, child, closure.invocation, vec![]));
        }
        for default in report.defaults {
            let key = ContextKey::Default {
                construction: default.construction,
                parameter: default.parameter,
            };
            let mut matches = default_roots
                .iter()
                .filter(|(candidate, _)| candidate == &key);
            let body = matches
                .next()
                .ok_or("default report has no runtime expression")?
                .1
                .clone();
            if matches.next().is_some() {
                return Err("default report has ambiguous runtime expressions".into());
            }
            let mut child = scope.clone();
            child.body = body;
            child.defaults.clear();
            child.preconditions.clear();
            child.postconditions.clear();
            let mut child_context = context.clone();
            child_context.push(key);
            scopes.push_back((child_context, child, default.evaluation, vec![]));
        }
        hooks.sort_unstable_by_key(|&(sr, _)| (sr.start, sr.end));
        let hook_count = |target: nir::program::SourceRange, boundary: Boundary| -> usize {
            let key = (target.start, target.end);
            let idx = hooks.partition_point(|&(sr, _)| (sr.start, sr.end) < key);
            hooks[idx..]
                .iter()
                .take_while(|&&(sr, _)| (sr.start, sr.end) == key)
                .filter(|&&(_, kind)| kind == boundary)
                .count()
        };
        let mut sites: Vec<Site> = vec![];
        let mut discards: Vec<DiscardCleanup> = vec![];
        for mut site in report.cleanup_sites {
            let mut boundary = match site.reason {
                CleanupReason::EffectEscape => Boundary::EffectEscape,
                CleanupReason::EffectReturn => Boundary::EffectReturn,
                CleanupReason::EffectBreak(id) => Boundary::EffectBreak(id),
                CleanupReason::EffectContinue(id) => Boundary::EffectContinue(id),
                CleanupReason::HandlerEnd => Boundary::HandlerEnd,
                CleanupReason::EffectResume => Boundary::EffectResume,
                CleanupReason::ScopeEnd => Boundary::ScopeEnd,
                CleanupReason::FunctionEnd => Boundary::FunctionEnd,
                CleanupReason::Return => Boundary::Return,
                CleanupReason::Break => Boundary::Break,
                CleanupReason::Continue => Boundary::Continue,
                CleanupReason::Replacement => Boundary::Replacement,
                CleanupReason::PredicateFailure => Boundary::PredicateFailure,
                CleanupReason::PatternFailure => Boundary::PatternFailure,
                CleanupReason::TemporaryEnd => Boundary::TemporaryEnd,
            };
            if site.interface_precondition {
                boundary = Boundary::InterfacePreconditionFailure;
            }
            if site.interface_postcondition {
                boundary = Boundary::InterfacePostconditionFailure;
            }
            if let Some(origin) = site.result_origin {
                boundary = Boundary::PostconditionFailure(origin);
            }
            if let Some((construction, parameter)) = site.default_origin {
                site.source = construction;
                boundary = Boundary::DefaultFailure(parameter);
            }
            let mut actions = vec![];
            for action in site.actions {
                let CleanupAction::Planned { candidate, plan } = action else {
                    return Err("unplanned resource candidate".into());
                };
                let candidate = match *candidate {
                    CleanupAction::Alternatives(mut candidates) => {
                        let Some(CleanupAction::Temporary {
                            identity,
                            temporary,
                            presence,
                            ..
                        }) = candidates.first()
                        else {
                            return Err(
                                "residual alternatives need one retained temporary target".into(),
                            );
                        };
                        for candidate in &candidates {
                            *fuel = fuel
                                .checked_sub(1)
                                .ok_or("residual target validation budget exhausted")?;
                            if !matches!(candidate, CleanupAction::Temporary { identity: other_id, temporary: other, presence: other_presence, .. }
                                if identity == other_id && temporary == other && presence == other_presence)
                            {
                                return Err("residual alternatives change cleanup storage".into());
                            }
                        }
                        candidates.remove(0)
                    }
                    candidate => candidate,
                };
                let (ty, target) = match candidate {
                    CleanupAction::Owned { ty, remaining }
                        if report
                            .callee_temporaries
                            .iter()
                            .any(|(root, _)| *root == remaining.place.root) =>
                    {
                        let mut origins = report
                            .callee_temporaries
                            .iter()
                            .filter(|(root, _)| *root == remaining.place.root);
                        let (_, origin) = origins.next().unwrap();
                        if origins.next().is_some()
                            || !remaining.place.fields.is_empty()
                            || callee_hooks.iter().filter(|source| *source == origin).count() != 1
                        {
                            return Err("temporary callee has no unique runtime storage".into());
                        }
                        (
                            ty,
                            Target::Temporary {
                                source: *origin,
                                optional: false,
                            },
                        )
                    }
                    CleanupAction::Owned { ty, remaining } => (
                        ty,
                        Target::Local {
                            binding: nir::program::LocalId {
                                owner: u32::try_from(remaining.place.root.owner).map_err(|_| {
                                    "cleanup local identity exceeds runtime representation"
                                })?,
                                index: remaining.place.root.local,
                            },
                            fields: remaining.place.fields,
                        },
                    ),
                    CleanupAction::Prepared {
                        construction,
                        value,
                    } => {
                        if prepared_hooks
                            .iter()
                            .filter(|(source, slot, expr)| {
                                *source == construction
                                    && *slot == value.slot
                                    && *expr == value.source
                            })
                            .count()
                            != 1
                        {
                            return Err("prepared cleanup has no unique runtime slot".into());
                        }
                        (
                            value.ty,
                            Target::Prepared {
                                construction,
                                slot: value.slot,
                                value_source: value.source,
                            },
                        )
                    }
                    CleanupAction::Temporary {
                        temporary,
                        presence,
                        ..
                    } if site.reason == CleanupReason::TemporaryEnd
                        && presence == elaboration::verification::ownership::Availability::Present
                        && temporary.fields.is_empty()
                        && temporary.scope.boundary
                            == elaboration::verification::moves::TemporaryBoundary::FullExpression
                        && temporary.scope.source == site.source
                        && discard_hooks
                            .iter()
                            .filter(|(source, value)| {
                                *source == site.source && *value == temporary.source
                            })
                            .count()
                            == 1 =>
                    {
                        if discards.iter().any(|d| d.source == site.source) {
                            return Err(
                                "multiple temporary owners cannot map to one discarded result"
                                    .into(),
                            );
                        }
                        let mut methods = vec![];
                        let steps = lower(
                            &plan.steps,
                            &plan.receiver,
                            &mut methods,
                            &mut local_receivers,
                            fuel,
                            0,
                        )?;
                        for method in methods {
                            local_schedule_deps.push(
                                elaboration::verification::memory::OrderedInstanceKey(
                                    method.clone(),
                                ),
                            );
                            if !local_roots.contains(&method) {
                                local_roots.push(method);
                            }
                        }
                        if !type_already_in_graph_in_set(nominal_types_in_graph, &temporary.ty, 0)
                            && !local_types.contains(&temporary.ty)
                        {
                            local_types.push(temporary.ty.clone());
                        }
                        discards.push(DiscardCleanup {
                            source: site.source,
                            value_source: temporary.source,
                            program: iir::cleanup::Program {
                                ty: temporary.ty,
                                guards: plan
                                    .variants
                                    .iter()
                                    .map(|v| (v.fields.clone(), v.index))
                                    .collect(),
                                steps,
                            },
                        });
                        continue;
                    }
                    CleanupAction::Temporary {
                        temporary,
                        presence,
                        ..
                    } if temporary.fields.is_empty()
                        && projection_hooks
                            .iter()
                            .filter(|source| **source == temporary.source)
                            .count()
                            == 1 =>
                    {
                        (
                            temporary.ty,
                            Target::Temporary {
                                source: temporary.source,
                                optional: presence
                                    != elaboration::verification::ownership::Availability::Present,
                            },
                        )
                    }
                    other => {
                        let ty = match &other {
                            CleanupAction::Temporary { temporary, .. } => &temporary.ty,
                            CleanupAction::Prepared { value, .. } => &value.ty,
                            _ => return Err("nested cleanup wrapper".into()),
                        };
                        // Plain scalar/pointer representations have no runtime
                        // teardown when the captured plan contains only releases.
                        if (nir::program::intrinsic_pointer_value(ty)
                            || (text_provenance
                                == elaboration::verification::memory::TextProvenance::VerifiedByRegionAnalysis
                                && *ty == nir::Term::Primitive(nir::Primitive::Str)))
                            && plan
                                .steps
                                .iter()
                                .all(|s| matches!(s, CleanupStep::Release { .. }))
                        {
                            continue;
                        }
                        let kind_desc = match &other {
                            CleanupAction::Temporary { temporary, .. } => format!(
                                "temporary at {}..{}",
                                temporary.source.start, temporary.source.end
                            ),
                            CleanupAction::Prepared { .. } => "prepared value".to_string(),
                            _ => "nested cleanup wrapper".to_string(),
                        };
                        return Err(format!(
                            "temporary/prepared ownership needs runtime cleanup storage mapping ({kind_desc})"
                        ));
                    }
                };
                let matched_hooks = hook_count(site.source, boundary);
                if matched_hooks != 1 {
                    return Err(format!(
                        "cleanup site has no unique runtime boundary in {} at {}..{} ({boundary:?}, {matched_hooks} matches)",
                        function.name, site.source.start, site.source.end,
                    ));
                }
                let mut methods = vec![];
                let steps = lower(
                    &plan.steps,
                    &plan.receiver,
                    &mut methods,
                    &mut local_receivers,
                    fuel,
                    0,
                )?;
                for method in methods {
                    local_schedule_deps.push(
                        elaboration::verification::memory::OrderedInstanceKey(method.clone()),
                    );
                    if !local_roots.contains(&method) {
                        local_roots.push(method);
                    }
                }
                if !type_already_in_graph_in_set(nominal_types_in_graph, &ty, 0)
                    && !local_types.contains(&ty)
                {
                    local_types.push(ty.clone());
                }
                actions.push(Action {
                    target,
                    program: iir::cleanup::Program {
                        ty,
                        guards: plan
                            .variants
                            .iter()
                            .map(|v| (v.fields.clone(), v.index))
                            .collect(),
                        steps,
                    },
                });
            }
            if boundary == Boundary::InterfacePostconditionFailure
                && hook_count(site.source, boundary) != 1
            {
                return Err("interface result cleanup lacks a unique runtime boundary".into());
            }
            if actions.is_empty() && boundary != Boundary::InterfacePostconditionFailure {
                continue;
            }
            if let Some(existing) = sites
                .iter_mut()
                .find(|s| s.source == site.source && s.boundary == boundary)
            {
                // Distinct failing exits of one invocation can leave
                // the exact same ordered cleanup at its caller boundary.
                // Publish it once; differing programs or order still
                // require explicit path discrimination.
                let failure_alternatives = matches!(
                    boundary,
                    Boundary::PatternFailure
                        | Boundary::DefaultFailure(_)
                        | Boundary::InterfacePreconditionFailure
                        | Boundary::InterfacePostconditionFailure
                );
                if (boundary == Boundary::PredicateFailure || failure_alternatives)
                    && existing.actions.len() == actions.len()
                    && existing
                        .actions
                        .iter()
                        .zip(&actions)
                        .all(|(a, b)| a.target == b.target && a.program == b.program)
                {
                    continue;
                }
                if failure_alternatives {
                    return Err(format!(
                        "failure cleanup differs across alternatives in {} at {} ({boundary})",
                        scope.name, site.source
                    ));
                }
                if actions.iter().any(|a| {
                    existing
                        .actions
                        .iter()
                        .any(|b| match (&a.target, &b.target) {
                            (
                                Target::Temporary { source: a, .. },
                                Target::Temporary { source: b, .. },
                            ) => a == b,
                            _ => a.target == b.target,
                        })
                }) {
                    return Err(format!(
                        "ambiguous repeated cleanup owner at one runtime boundary: function {} at {:?} {:?}, context {:?}",
                        scope.name, site.source, boundary, context
                    ));
                }
                existing.actions.extend(actions);
            } else {
                sites.push(Site {
                    source: site.source,
                    boundary,
                    actions,
                });
            }
        }
        let mut transfers = vec![];
        let mut seen_transfers = std::collections::BTreeSet::new();
        for (source, place) in report.transfers {
            *fuel = fuel
                .checked_sub(place.fields.len().saturating_add(1))
                .ok_or("cleanup transfer publication budget exhausted")?;
            let transfer = iir::cleanup::Transfer {
                source,
                binding: nir::program::LocalId {
                    owner: u32::try_from(place.root.owner)
                        .map_err(|_| "transfer local identity exceeds runtime representation")?,
                    index: place.root.local,
                },
                fields: place.fields,
            };
            if seen_transfers.insert((
                source.start,
                source.end,
                transfer.binding,
                transfer.fields.clone(),
            )) {
                transfers.push(transfer);
            }
        }
        let mut copies = vec![];
        let mut seen_copies = std::collections::BTreeSet::new();
        for (source, place) in report.copies {
            *fuel = fuel
                .checked_sub(place.fields.len().saturating_add(1))
                .ok_or("copy delivery publication budget exhausted")?;
            let copy = iir::cleanup::Transfer {
                source,
                binding: nir::program::LocalId {
                    owner: u32::try_from(place.root.owner)
                        .map_err(|_| "copy local identity exceeds runtime representation")?,
                    index: place.root.local,
                },
                fields: place.fields,
            };
            if seen_copies.insert((source.start, source.end, copy.binding, copy.fields.clone())) {
                copies.push(copy);
            }
        }
        let mut pattern_transfers = vec![];
        let mut seen_patterns = std::collections::BTreeSet::new();
        for (source, binding, fields) in report.pattern_transfers {
            *fuel = fuel
                .checked_sub(fields.len().saturating_add(1))
                .ok_or("pattern transfer publication budget exhausted")?;
            if seen_patterns.insert((source.start, source.end, binding, fields.clone())) {
                pattern_transfers.push(iir::cleanup::Transfer {
                    source,
                    binding,
                    fields,
                });
            }
        }
        let mut pattern_orders = vec![];
        for (source, alternatives) in report.pattern_orders {
            for order in &alternatives {
                *fuel = fuel
                    .checked_sub(order.len().saturating_add(1))
                    .ok_or("pattern order publication budget exhausted")?;
            }
            let order = iir::cleanup::BindingOrder {
                source,
                alternatives,
            };
            if !pattern_orders.contains(&order) {
                pattern_orders.push(order);
            }
        }
        local_functions.push(FunctionSchedule {
            instance: instance.key.clone(),
            context,
            sites,
            discards,
            transfers,
            copies,
            pattern_transfers,
            pattern_orders,
        });
    }
    drop(t_scopes);

    Ok(InstanceOutcome::Completed {
        key: instance.key.clone(),
        functions: local_functions,
        closure_definitions: local_closures,
        aliases: local_aliases,
        schedule_deps: local_schedule_deps,
        new_roots: local_roots,
        new_receivers: local_receivers,
        new_types: local_types,
        cleanup_accesses: local_cleanup_accesses,
    })
}

pub fn prepare_source(
    package: &Package,
    world: &World<'_>,
    items: &intrinsic::LangItems,
    entry: iir::InstanceKey,
    fuel: &mut usize,
    budget: Budget,
) -> Result<Executable, String> {
    let mut scratch_package = None;
    let source = DeclarationSource::Borrowed(package);
    let mut instantiation = elaboration::materialization::InstantiationSession::new(source);
    prepare_source_impl(
        source,
        world,
        items,
        entry,
        fuel,
        budget,
        false,
        &mut scratch_package,
        &mut instantiation,
    )
}

/// Resource-checked source execution also checks contracts exposed by staging.
/// The public low-level planner remains usable to test rejection cleanup on
/// deliberately malformed NIR, without claiming source verification.
pub(crate) fn prepare_checked_source(
    protocols: &crate::resources::ProtocolContext,
    entry: iir::InstanceKey,
    fuel: &mut usize,
    budget: Budget,
) -> Result<Executable, String> {
    let mut scratch_package = None;
    let mut instantiation =
        elaboration::materialization::InstantiationSession::new(protocols.source());
    prepare_checked_source_with_scratch(
        protocols,
        entry,
        fuel,
        budget,
        &mut scratch_package,
        &mut instantiation,
    )
}

/// Variant of [`prepare_checked_source`] that reuses a single cloned `Package`
/// scratch overlay and a single `InstantiationSession` across multiple roots
/// from the same immutable base package, avoiding repeated full-package clones
/// and redundant reachable-phase verification when checking many primary functions.
pub(crate) fn prepare_checked_source_with_scratch<'a>(
    protocols: &'a crate::resources::ProtocolContext,
    entry: iir::InstanceKey,
    fuel: &mut usize,
    budget: Budget,
    scratch_package: &mut Option<Package>,
    instantiation: &mut elaboration::materialization::InstantiationSession<'a>,
) -> Result<Executable, String> {
    prepare_source_impl(
        protocols.source(),
        &protocols.world(),
        &protocols.items,
        entry,
        fuel,
        budget,
        true,
        scratch_package,
        instantiation,
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_source_impl<'a>(
    source: DeclarationSource<'a>,
    world: &World<'_>,
    items: &intrinsic::LangItems,
    entry: iir::InstanceKey,
    fuel: &mut usize,
    budget: Budget,
    validate_contracts: bool,
    owned_layouts: &mut Option<Package>,
    instantiation: &mut elaboration::materialization::InstantiationSession<'a>,
) -> Result<Executable, String> {
    let package = source.package();
    if let Some(scratch) = owned_layouts.as_mut() {
        scratch.enums.truncate(package.enums.len());
        scratch.runtime_instances.clear();
    }
    use elaboration::verification::memory::OrderedInstanceKey;
    use iir::cleanup::{ContextKey, Schedule};
    use nir::program::ExprKind as K;
    let mut roots = vec![entry.clone()];
    let mut roots_set: std::collections::HashSet<iir::InstanceKey> =
        std::collections::HashSet::from([entry.clone()]);
    let mut types: Vec<nir::Term> = vec![];
    let mut types_set: std::collections::HashSet<nir::Term> = std::collections::HashSet::new();
    let mut receivers: Vec<(iir::InstanceKey, nir::Term)> = vec![];
    let mut receivers_map: std::collections::HashMap<iir::InstanceKey, nir::Term> =
        std::collections::HashMap::new();
    let mut schedule = Schedule::default();
    let mut scheduled_contexts: std::collections::HashSet<(iir::InstanceKey, Vec<ContextKey>)> =
        std::collections::HashSet::new();
    let mut borrowed_callables_set: std::collections::HashSet<iir::InstanceKey> =
        std::collections::HashSet::new();
    let mut generated_layouts = std::collections::BTreeSet::new();
    let mut cleanup_accesses_map: std::collections::HashMap<
        iir::InstanceKey,
        Vec<nir::program::RuntimeCleanupAccess>,
    > = std::collections::HashMap::new();
    // Graph construction and resource planning are distinct bounded stages.
    // Rebuilding for new destructor roots consumes the same graph allowance;
    // it must not receive a fresh budget on each pass through the loop.
    let mut construction_budget = budget;
    let mut verified_text_roots = std::collections::BTreeSet::new();
    let mut validated_instances = std::collections::BTreeSet::new();
    let mut instance_deps: std::collections::BTreeMap<OrderedInstanceKey, InstanceDeps> =
        std::collections::BTreeMap::new();
    let mut schedule_deps: std::collections::BTreeMap<
        OrderedInstanceKey,
        std::collections::BTreeSet<OrderedInstanceKey>,
    > = std::collections::BTreeMap::new();
    let mut scheduled_roots: std::collections::BTreeSet<OrderedInstanceKey> =
        std::collections::BTreeSet::new();
    let mut scheduled_epochs: std::collections::BTreeMap<OrderedInstanceKey, u64> =
        std::collections::BTreeMap::new();
    let mut current_epoch: u64 = 1;
    let mut graph_has_text = false;
    let mut retained_caches = elaboration::verification::SessionCaches::default();
    let mut retained_cleanup_caches = drop::CleanupCaches::default();
    let mut copy_cache = CopyCache::default();
    let mut fn_weights: std::collections::HashMap<iir::InstanceKey, usize> =
        std::collections::HashMap::new();
    let mut cached_graph: Option<(Vec<iir::InstanceKey>, Vec<nir::Term>, iir::Package)> = None;
    let mut nominal_types_in_graph: std::collections::HashSet<nir::Term> =
        std::collections::HashSet::new();
    let mut seen_nominals_len: usize = 0;
    let mut local_runtime_instances: Vec<nir::program::RuntimeInstance> = Vec::new();
    let mut local_instance_slot: std::collections::HashMap<iir::InstanceKey, usize> =
        std::collections::HashMap::new();
    let mut shared_dispatch: Option<elaboration::verification::memory::MethodCallees> = None;
    let mut runtime_instance_index: Option<elaboration::verification::RuntimeInstanceIndex> = None;
    let mut dynamic_targets: std::collections::HashSet<iir::InstanceKey> =
        std::collections::HashSet::new();
    let mut has_unmatched_trait_method = false;
    let parallel_jobs = default_cleanup_parallel_jobs();

    loop {
        *fuel = fuel
            .checked_sub(1)
            .ok_or("source cleanup publication budget exhausted")?;
        // Generated return storage is recreated by its owning function, not
        // an independently materializable source type root.
        let source_types = types
            .iter()
            .filter(|ty| {
                !generated_layouts.contains(&elaboration::verification::memory::OrderedTerm(
                    (*ty).clone(),
                ))
            })
            .cloned()
            .collect::<Vec<_>>();
        let graph_changed = !matches!(
            &cached_graph,
            Some((cached_roots, cached_types, _))
                if cached_roots == &roots && cached_types == &source_types
        );
        if graph_changed {
            let _t_mat = crate::timings::phase("host_prep_materialize");
            let graph = elaboration::materialization::extend_with_types_in_session(
                instantiation,
                &roots,
                &source_types,
                Default::default(),
                &mut construction_budget,
            )?;
            cached_graph = Some((roots.clone(), source_types, graph));
        }
        let graph = &cached_graph.as_ref().unwrap().2;
        if graph_changed {
            let _t_scan = crate::timings::phase("host_prep_graph_scan");
            if seen_nominals_len > graph.nominals.len() {
                nominal_types_in_graph.clear();
                seen_nominals_len = 0;
            }
            for nominal in &graph.nominals[seen_nominals_len..] {
                nominal_types_in_graph.insert(nominal.ty.clone());
            }
            seen_nominals_len = graph.nominals.len();

            let active_enums = owned_layouts
                .as_ref()
                .map_or(&package.enums, |view| &view.enums);
            let active_enum_decls: std::collections::HashSet<nir::DeclarationId> = active_enums
                .iter()
                .map(|source| source.declaration)
                .collect();
            let generated = graph
                .nominals
                .iter()
                .filter_map(|nominal| match &nominal.definition {
                    iir::NominalDefinition::Enum(definition)
                        if !active_enum_decls.contains(&definition.declaration) =>
                    {
                        Some((nominal.ty.clone(), definition.clone()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !generated.is_empty() {
                // New roots can change the traversal order of late expansions.
                // Recompute schedules against this graph's identities and sources.
                // Keep `graph_has_text` monotone across extensions: adding generated
                // enum layouts never removes text provenance from existing functions.
                schedule = Schedule::default();
                scheduled_contexts.clear();
                borrowed_callables_set.clear();
                copy_cache.clear();
                retained_caches = Default::default();
                retained_cleanup_caches = Default::default();
                verified_text_roots.clear();
                validated_instances.clear();
                fn_weights.clear();
                instance_deps.clear();
                schedule_deps.clear();
                scheduled_roots.clear();
                scheduled_epochs.clear();
                current_epoch = 1;
                local_runtime_instances.clear();
                local_instance_slot.clear();
                runtime_instance_index = None;
                shared_dispatch = None;
                dynamic_targets.clear();
                has_unmatched_trait_method = false;
                let view = owned_layouts.get_or_insert_with(|| package.clone());
                for (ty, definition) in generated {
                    nir::type_computations::charge_term(&ty, fuel).map_err(|e| e.to_string())?;
                    if !graph_has_text && term_contains_str(&ty, fuel)? {
                        graph_has_text = true;
                    }
                    *fuel = fuel
                        .checked_sub(definition.variants.len().saturating_add(1))
                        .ok_or("generated enum layout budget exhausted")?;
                    for variant in &definition.variants {
                        for field in &variant.fields {
                            nir::type_computations::charge_term(field, fuel)
                                .map_err(|e| e.to_string())?;
                            if !graph_has_text && term_contains_str(field, fuel)? {
                                graph_has_text = true;
                            }
                        }
                    }
                    generated_layouts.insert(elaboration::verification::memory::OrderedTerm(ty));
                    view.enums.push(definition);
                }
            } else {
                retained_caches.on_graph_extended();
                retained_cleanup_caches.on_graph_extended();
            }
            let has_unvalidated = validated_instances.len() < graph.functions.len();
            let dispatch_index: std::collections::HashMap<
                (nir::DeclarationId, &[nir::Term], &nir::Term),
                Vec<&nir::program::DispatchInstance>,
            > = if has_unvalidated {
                let mut map: std::collections::HashMap<
                    (nir::DeclarationId, &[nir::Term], &nir::Term),
                    Vec<&nir::program::DispatchInstance>,
                > = std::collections::HashMap::with_capacity(graph.dispatch.len());
                for dispatch in &graph.dispatch {
                    map.entry((
                        dispatch.interface,
                        dispatch.interface_arguments.as_slice(),
                        &dispatch.subject,
                    ))
                    .or_default()
                    .push(dispatch);
                }
                map
            } else {
                std::collections::HashMap::new()
            };
            for vtable in &graph.dyn_vtables {
                for method in &vtable.methods {
                    dynamic_targets.insert(iir::InstanceKey {
                        declaration: method.body,
                        arguments: method.arguments.clone().into(),
                    });
                }
            }
            for instance in &graph.functions {
                let ordered_key = OrderedInstanceKey(instance.key.clone());
                if !validated_instances.insert(ordered_key.clone()) {
                    continue;
                }
                nir::type_computations::charge_term(&instance.function.signature, fuel)
                    .map_err(|e| e.to_string())?;
                if !graph_has_text && term_contains_str(&instance.function.signature, fuel)? {
                    graph_has_text = true;
                }
                for argument in instance.key.arguments.iter() {
                    nir::type_computations::charge_term(argument, fuel)
                        .map_err(|e| e.to_string())?;
                    if !graph_has_text && term_contains_str(argument, fuel)? {
                        graph_has_text = true;
                    }
                }
                let mut deps = InstanceDeps::default();
                let mut direct_callee_ptrs: std::collections::HashSet<usize> =
                    std::collections::HashSet::new();
                let mut expr_nodes = 0usize;
                nir::visit::expressions(&instance.function, fuel, |expr, fuel| {
                    expr_nodes += 1;
                    graph.validate_cleanup_control_expr(expr, fuel)?;
                    nir::type_computations::charge_term(&expr.ty, fuel)
                        .map_err(|e| e.to_string())?;
                    if !graph_has_text && term_contains_str(&expr.ty, fuel)? {
                        graph_has_text = true;
                    }
                    let expr_ptr = expr as *const nir::program::Expr as usize;
                    match &expr.kind {
                        K::Function(declaration) => {
                            let key = iir::InstanceKey {
                                declaration: *declaration,
                                arguments: vec![].into(),
                            };
                            if !direct_callee_ptrs.contains(&expr_ptr) {
                                dynamic_targets.insert(key.clone());
                            }
                            deps.callees.insert(OrderedInstanceKey(key));
                        }
                        K::FunctionInstance {
                            declaration,
                            arguments,
                        } => {
                            let key = iir::InstanceKey {
                                declaration: *declaration,
                                arguments: arguments.clone().into(),
                            };
                            if !direct_callee_ptrs.contains(&expr_ptr) {
                                dynamic_targets.insert(key.clone());
                            }
                            deps.callees.insert(OrderedInstanceKey(key));
                        }
                        K::TraitMethod {
                            interface,
                            interface_arguments,
                            subject,
                            member,
                            method_arguments,
                        } => {
                            let mut matched = false;
                            if let Some(entries) = dispatch_index.get(&(
                                *interface,
                                interface_arguments.as_slice(),
                                subject,
                            )) {
                                for dispatch in entries {
                                    for method in &dispatch.methods {
                                        if method.member == *member
                                            && method.method_arguments == *method_arguments
                                        {
                                            let key = iir::InstanceKey {
                                                declaration: method.body,
                                                arguments: method.arguments.clone().into(),
                                            };
                                            if !direct_callee_ptrs.contains(&expr_ptr) {
                                                dynamic_targets.insert(key.clone());
                                            }
                                            deps.callees.insert(OrderedInstanceKey(key));
                                            matched = true;
                                        }
                                    }
                                }
                            }
                            if !matched {
                                deps.dynamic_or_unknown = true;
                                has_unmatched_trait_method = true;
                            }
                        }
                        K::Call { callee, .. } => {
                            if matches!(
                                callee.kind,
                                K::Function(_) | K::FunctionInstance { .. } | K::TraitMethod { .. }
                            ) {
                                direct_callee_ptrs
                                    .insert(callee.as_ref() as *const nir::program::Expr as usize);
                            } else {
                                deps.dynamic_or_unknown = true;
                            }
                        }
                        K::EffectHandle { .. } | K::EffectRequest { .. } | K::Closure { .. } => {
                            deps.dynamic_or_unknown = true;
                        }
                        _ => {}
                    }
                    Ok(())
                })?;
                instance_deps.insert(ordered_key, deps);
                fn_weights.insert(instance.key.clone(), expr_nodes);
            }
        }
        let t_overlay = crate::timings::phase("host_prep_runtime_overlay");
        if graph_changed || local_runtime_instances.len() != graph.functions.len() {
            // Preserve the matching prefix of `local_runtime_instances` so warm
            // extensions only clone newly materialized `Function` ASTs.
            let mut prefix_len = 0usize;
            while prefix_len < local_runtime_instances.len()
                && prefix_len < graph.functions.len()
            {
                let g = &graph.functions[prefix_len];
                let l = &local_runtime_instances[prefix_len];
                if g.key.declaration == l.declaration
                    && g.key.arguments.as_ref() == l.arguments.as_slice()
                {
                    prefix_len += 1;
                } else {
                    break;
                }
            }
            if prefix_len < local_runtime_instances.len() {
                local_runtime_instances.truncate(prefix_len);
                local_instance_slot.clear();
                for (slot, inst) in local_runtime_instances.iter().enumerate() {
                    local_instance_slot.insert(
                        iir::InstanceKey {
                            declaration: inst.declaration,
                            arguments: inst.arguments.clone().into(),
                        },
                        slot,
                    );
                }
            }
            for (slot, instance) in graph.functions.iter().enumerate().skip(prefix_len) {
                local_instance_slot.insert(instance.key.clone(), slot);
                local_runtime_instances.push(nir::program::RuntimeInstance {
                    declaration: instance.key.declaration,
                    arguments: instance.key.arguments.to_vec(),
                    function: instance.function.clone(),
                    cleanup_accesses: cleanup_accesses_map
                        .get(&instance.key)
                        .cloned()
                        .unwrap_or_default(),
                });
            }
            shared_dispatch = Some(elaboration::verification::memory::MethodCallees::with_dispatch(
                &graph.dispatch,
            ));
            runtime_instance_index = None;
        }
        let active_package: &Package = if generated_layouts.is_empty() {
            package
        } else {
            owned_layouts.as_ref().unwrap_or(package)
        };
        let dispatch_catalog;
        let dispatch_source = if generated_layouts.is_empty() {
            source
        } else {
            dispatch_catalog = elaboration::materialization::BorrowedCatalog::new(active_package);
            elaboration::materialization::DeclarationSource::Prepared(&dispatch_catalog)
        };
        let shared_dispatch_ref: &elaboration::verification::memory::MethodCallees =
            &*shared_dispatch.get_or_insert_with(|| {
                elaboration::verification::memory::MethodCallees::with_dispatch(&graph.dispatch)
            });
        drop(t_overlay);

        let need_text_roots = graph_has_text
            && roots
                .iter()
                .any(|root| !verified_text_roots.contains(&OrderedInstanceKey(root.clone())));
        if runtime_instance_index.is_none() || need_text_roots {
            let mut setup_session = elaboration::verification::PackageSession::new(active_package)
                .with_runtime_instances(&local_runtime_instances)
                .with_source(dispatch_source)
                .with_shared_dispatch(shared_dispatch_ref)
                .with_global_runtime_deliveries(&graph.global_runtime_deliveries)
                .with_caches(std::mem::take(&mut retained_caches));
            if let Some(ref rt_index) = runtime_instance_index {
                setup_session = setup_session.with_runtime_instance_index(rt_index);
            } else {
                setup_session.warm_indexes(fuel);
                runtime_instance_index = Some(setup_session.export_runtime_instance_index());
            }
            if need_text_roots {
                let _t_text = crate::timings::phase("host_prep_text_regions");
                for root in &roots {
                    let ordered_root = OrderedInstanceKey(root.clone());
                    if !verified_text_roots.contains(&ordered_root) {
                        setup_session.infer_text_regions(root.declaration, &root.arguments, fuel)?;
                        verified_text_roots.insert(ordered_root);
                    }
                }
            }
            retained_caches = setup_session.into_caches();
        }
        let text_provenance = if graph_has_text {
            elaboration::verification::memory::TextProvenance::VerifiedByRegionAnalysis
        } else {
            elaboration::verification::memory::TextProvenance::Unchecked
        };
        let rt_index = runtime_instance_index
            .as_ref()
            .expect("runtime instance index warmed");
        let drop_protocol = match items.get(intrinsic::LangItem::Drop) {
            Some(intrinsic::LangItemDef::UserDef(protocol)) => Some(protocol),
            _ => None,
        };

        let previous = (roots.len(), types.len());
        let initial_roots_len = roots.len();
        let mut deferred = false;
        let mut deferred_nested = false;
        let mut updated_epochs: std::collections::BTreeMap<OrderedInstanceKey, u64> =
            std::collections::BTreeMap::new();

        let levels = build_topo_levels(graph, &instance_deps, &schedule_deps, &receivers_map);
        let log_cleanup_timings = cleanup_timings_enabled();
        let mut slow_fn_samples: Vec<(std::time::Duration, usize, String)> = Vec::new();
        for (level_idx, level) in levels.iter().enumerate() {
            let mut pending: Vec<usize> = level
                .iter()
                .copied()
                .filter(|&idx| {
                    !scheduled_roots.contains(&OrderedInstanceKey(graph.functions[idx].key.clone()))
                })
                .collect();
            if pending.is_empty() {
                continue;
            }
            // LPT scheduling: dispatch heaviest functions first to minimize level
            // tail straggler latency.
            pending.sort_unstable_by(|&a, &b| {
                let wa = fn_weights.get(&graph.functions[a].key).copied().unwrap_or(1);
                let wb = fn_weights.get(&graph.functions[b].key).copied().unwrap_or(1);
                wb.cmp(&wa).then_with(|| a.cmp(&b))
            });
            let total_weight: usize = pending
                .iter()
                .map(|&idx| {
                    fn_weights
                        .get(&graph.functions[idx].key)
                        .copied()
                        .unwrap_or(1)
                })
                .sum();

            let outcomes: Vec<(usize, InstanceOutcome)> = if parallel_jobs > 1
                && pending.len() >= 2
                && total_weight >= 96
                && *fuel >= 1_000_000
            {
                let _t_par = crate::timings::phase("host_prep_parallel_level");
                let t_setup = crate::timings::phase("host_prep_par_setup");
                let level_start = log_cleanup_timings.then(std::time::Instant::now);
                retained_caches.freeze_for_workers();
                retained_cleanup_caches.freeze_for_workers();
                copy_cache.freeze_base();
                let worker_count = (total_weight / 48)
                    .clamp(2, parallel_jobs)
                    .min(pending.len());
                let next_pos = std::sync::atomic::AtomicUsize::new(0);
                let start_fuel = *fuel;
                let local_rt_ref = local_runtime_instances.as_slice();
                let nominal_ref = &nominal_types_in_graph;
                let receivers_ref = &receivers_map;
                let base_caches = &retained_caches;
                let base_cleanup_caches = &retained_cleanup_caches;
                let base_copy_cache = &copy_cache;
                let entry_ref = &entry;
                let pending_ref = &pending;
                drop(t_setup);

                let t_work = crate::timings::phase("host_prep_par_work");
                let worker_results: Vec<(
                    Vec<(usize, Result<InstanceOutcome, String>)>,
                    usize,
                    elaboration::verification::SessionCaches,
                    Option<drop::CleanupCaches>,
                    CopyCache,
                    Vec<(std::time::Duration, usize, String)>,
                )> = std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(worker_count);
                    for _ in 0..worker_count {
                        let next_pos = &next_pos;
                        let handle = std::thread::Builder::new()
                            .stack_size(8 * 1024 * 1024)
                            .spawn_scoped(scope, move || {
                                let mut worker_session =
                                    elaboration::verification::PackageSession::new(active_package)
                                        .with_runtime_instances(local_rt_ref)
                                        .with_source(dispatch_source)
                                        .with_shared_dispatch(shared_dispatch_ref)
                                        .with_runtime_instance_index(rt_index)
                                        .with_global_runtime_deliveries(
                                            &graph.global_runtime_deliveries,
                                        )
                                        .with_caches(base_caches.clone_for_worker());
                                let mut worker_cleanup = drop_protocol.map(|protocol| {
                                    worker_session
                                        .cleanup_session(world, protocol, budget)
                                        .require_runtime_instances()
                                        .with_text_provenance(text_provenance)
                                        .with_caches(base_cleanup_caches.fork_for_worker())
                                });
                                let mut worker_copy = base_copy_cache.fork_for_worker();
                                let mut local_fuel = start_fuel;
                                let mut local_out = Vec::new();
                                let mut local_slow = Vec::new();
                                loop {
                                    let pos =
                                        next_pos.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    if pos >= pending_ref.len() {
                                        break;
                                    }
                                    let idx = pending_ref[pos];
                                    let fn_start =
                                        log_cleanup_timings.then(std::time::Instant::now);
                                    let res = analyze_single_instance(
                                        &graph.functions[idx],
                                        entry_ref,
                                        active_package,
                                        graph,
                                        nominal_ref,
                                        receivers_ref,
                                        world,
                                        items,
                                        text_provenance,
                                        budget,
                                        &mut worker_session,
                                        worker_cleanup.as_mut(),
                                        &mut worker_copy,
                                        &mut local_fuel,
                                        false,
                                    );
                                    if let Some(st) = fn_start {
                                        let dur = st.elapsed();
                                        if dur.as_millis() >= 10 {
                                            local_slow.push((
                                                dur,
                                                level_idx,
                                                graph.functions[idx].function.name.clone(),
                                            ));
                                        }
                                    }
                                    local_out.push((pos, res));
                                }
                                let spent = start_fuel.saturating_sub(local_fuel);
                                let exported_cleanup = worker_cleanup.map(|c| c.into_caches());
                                let exported_session = worker_session.into_caches();
                                (
                                    local_out,
                                    spent,
                                    exported_session,
                                    exported_cleanup,
                                    worker_copy,
                                    local_slow,
                                )
                            })
                            .expect("failed to spawn cleanup verification worker");
                        handles.push(handle);
                    }
                    handles
                        .into_iter()
                        .map(|h| h.join().expect("cleanup verification worker panicked"))
                        .collect()
                });
                drop(t_work);

                let t_merge = crate::timings::phase("host_prep_par_merge");
                let mut flat_results: Vec<(usize, Result<InstanceOutcome, String>)> =
                    Vec::with_capacity(pending.len());
                let mut total_spent: usize = 0;
                for (w_out, spent, w_caches, w_cleanup, w_copy, w_slow) in worker_results {
                    total_spent = total_spent.saturating_add(spent);
                    retained_caches.merge_worker_caches(w_caches);
                    if let Some(c) = w_cleanup {
                        retained_cleanup_caches.merge_worker_delta(c);
                    }
                    copy_cache.merge_delta(w_copy);
                    slow_fn_samples.extend(w_slow);
                    flat_results.extend(w_out);
                }
                flat_results.sort_unstable_by_key(|(pos, _)| *pos);
                let mut ok_outcomes = Vec::with_capacity(flat_results.len());
                for (pos, res) in flat_results {
                    let outcome = res?;
                    ok_outcomes.push((pending[pos], outcome));
                }
                *fuel = fuel
                    .checked_sub(total_spent)
                    .ok_or("source cleanup function budget exhausted")?;
                drop(t_merge);
                if let Some(st) = level_start {
                    let ms = st.elapsed().as_secs_f64() * 1000.0;
                    if ms >= 15.0 {
                        eprintln!(
                            "[cleanup] level {level_idx}: {ms:.1} ms (pending={}, workers={worker_count}, weight={total_weight})",
                            pending.len()
                        );
                    }
                }
                ok_outcomes
            } else {
                let mut verification_session =
                    elaboration::verification::PackageSession::new(active_package)
                        .with_runtime_instances(&local_runtime_instances)
                        .with_source(dispatch_source)
                        .with_shared_dispatch(shared_dispatch_ref)
                        .with_runtime_instance_index(rt_index)
                        .with_global_runtime_deliveries(&graph.global_runtime_deliveries)
                        .with_caches(std::mem::take(&mut retained_caches));
                let mut cleanup_session = drop_protocol.map(|protocol| {
                    verification_session
                        .cleanup_session(world, protocol, budget)
                        .require_runtime_instances()
                        .with_text_provenance(text_provenance)
                        .with_caches(std::mem::take(&mut retained_cleanup_caches))
                });
                let mut seq_outcomes = Vec::with_capacity(pending.len());
                let mut first_err: Option<String> = None;
                for &idx in &pending {
                    match analyze_single_instance(
                        &graph.functions[idx],
                        &entry,
                        active_package,
                        graph,
                        &nominal_types_in_graph,
                        &receivers_map,
                        world,
                        items,
                        text_provenance,
                        budget,
                        &mut verification_session,
                        cleanup_session.as_mut(),
                        &mut copy_cache,
                        fuel,
                        true,
                    ) {
                        Ok(outcome) => seq_outcomes.push((idx, outcome)),
                        Err(err) => {
                            first_err = Some(err);
                            break;
                        }
                    }
                }
                if let Some(c) = cleanup_session {
                    retained_cleanup_caches = c.into_caches();
                }
                retained_caches = verification_session.into_caches();
                if let Some(err) = first_err {
                    return Err(err);
                }
                seq_outcomes
            };

            let mut level_changed_keys: std::collections::BTreeSet<OrderedInstanceKey> =
                std::collections::BTreeSet::new();
            let mut merge_cleanup_accesses =
                |batch: Vec<(iir::InstanceKey, Vec<nir::program::RuntimeCleanupAccess>)>,
                 fuel: &mut usize|
                 -> Result<(), String> {
                    for (footprint_key, accesses) in batch {
                        let effects = cleanup_accesses_map
                            .entry(footprint_key.clone())
                            .or_default();
                        for access in accesses {
                            *fuel = fuel
                                .checked_sub(effects.len() + 1)
                                .ok_or("cleanup footprint publication budget exhausted")?;
                            if !effects.contains(&access) {
                                let cost = access.through.iter().fold(
                                    access
                                        .input_fields
                                        .len()
                                        .saturating_add(access.fields.len())
                                        .saturating_add(1),
                                    |cost, path| cost.saturating_add(path.len()).saturating_add(1),
                                );
                                *fuel = fuel
                                    .checked_sub(cost)
                                    .ok_or("cleanup footprint overlay budget exhausted")?;
                                nir::type_computations::charge_term(&access.ty, fuel)
                                    .map_err(|e| e.to_string())?;
                                effects.push(access);
                                level_changed_keys
                                    .insert(OrderedInstanceKey(footprint_key.clone()));
                            }
                        }
                    }
                    Ok(())
                };

            for (_idx, outcome) in outcomes {
                match outcome {
                    InstanceOutcome::HigherOrder => {}
                    InstanceOutcome::BorrowedCallable { key } => {
                        *fuel = fuel
                            .checked_sub(schedule.borrowed_callable_functions.len())
                            .ok_or("borrowed callable schedule budget exhausted")?;
                        if borrowed_callables_set.insert(key.clone()) {
                            schedule.borrowed_callable_functions.push(key);
                        }
                    }
                    InstanceOutcome::Deferred {
                        missing,
                        nested,
                        cleanup_accesses,
                    } => {
                        merge_cleanup_accesses(cleanup_accesses, fuel)?;
                        if register_missing_roots_indexed(
                            missing,
                            initial_roots_len,
                            &mut roots,
                            &mut roots_set,
                            &mut receivers,
                            &mut receivers_map,
                        )? {
                            if nested {
                                deferred_nested = true;
                            } else {
                                deferred = true;
                            }
                        }
                    }
                    InstanceOutcome::Completed {
                        key,
                        functions,
                        closure_definitions,
                        aliases,
                        schedule_deps: local_sdeps,
                        new_roots,
                        new_receivers,
                        new_types,
                        cleanup_accesses,
                    } => {
                        merge_cleanup_accesses(cleanup_accesses, fuel)?;
                        for (rkey, rsubject) in new_receivers {
                            if let Some(existing) = receivers_map.get(&rkey) {
                                if existing != &rsubject {
                                    return Err(
                                        "cleanup method has inconsistent receiver types".into()
                                    );
                                }
                            } else {
                                receivers_map.insert(rkey.clone(), rsubject.clone());
                                receivers.push((rkey, rsubject));
                            }
                        }
                        for method in new_roots {
                            if roots_set.insert(method.clone()) {
                                roots.push(method);
                            }
                        }
                        for ty in new_types {
                            if types_set.insert(ty.clone()) {
                                types.push(ty);
                            }
                        }
                        for func_sched in functions {
                            if !scheduled_contexts
                                .insert((func_sched.instance.clone(), func_sched.context.clone()))
                            {
                                return Err("ambiguous repeated cleanup context".into());
                            }
                            schedule.functions.push(func_sched);
                        }
                        schedule.closure_definitions.extend(closure_definitions);
                        for alias in aliases {
                            if let Some(previous) = schedule.aliases.iter().find(|previous| {
                                previous.instance == alias.instance
                                    && previous.context == alias.context
                            }) {
                                if previous != &alias {
                                    return Err("ambiguous recursive cleanup context".into());
                                }
                            } else {
                                schedule.aliases.push(alias);
                            }
                        }
                        let ordered_key = OrderedInstanceKey(key);
                        if !local_sdeps.is_empty() {
                            schedule_deps
                                .entry(ordered_key.clone())
                                .or_default()
                                .extend(local_sdeps);
                        }
                        scheduled_roots.insert(ordered_key.clone());
                        scheduled_epochs.insert(ordered_key, current_epoch);
                    }
                }
            }

            // Live inter-level propagation: update `local_runtime_instances` in-place
            // and advance `current_epoch` so callers in higher topological levels
            // immediately observe their callees' final `cleanup_accesses`.
            if !level_changed_keys.is_empty() {
                current_epoch += 1;
                let changed_set: std::collections::HashSet<iir::InstanceKey> = level_changed_keys
                    .iter()
                    .map(|k| k.0.clone())
                    .collect();
                for changed_key in &level_changed_keys {
                    updated_epochs.insert(changed_key.clone(), current_epoch);
                    if let Some(&slot) = local_instance_slot.get(&changed_key.0) {
                        if let Some(accesses) = cleanup_accesses_map.get(&changed_key.0) {
                            local_runtime_instances[slot].cleanup_accesses = accesses.clone();
                        }
                    }
                }
                retain_caches_for_changed(&mut retained_caches, &level_changed_keys);
                retained_cleanup_caches.retain_unaffected(&changed_set);
            }
        }
        if log_cleanup_timings && !slow_fn_samples.is_empty() {
            slow_fn_samples.sort_by(|a, b| b.0.cmp(&a.0));
            eprintln!(
                "[cleanup] round summary: {} levels, deferred={deferred}, deferred_nested={deferred_nested}, updated_epochs={}",
                levels.len(),
                updated_epochs.len()
            );
            for (dur, lvl, name) in slow_fn_samples.iter().take(15) {
                eprintln!(
                    "  [cleanup-fn] {:7.1} ms  L{lvl:<2} {name}",
                    dur.as_secs_f64() * 1000.0
                );
            }
        }

        if deferred_nested {
            // Every caller must be rechecked against the grown transitive footprint.
            // No schedule from a provisional body-only round is published.
            schedule = Schedule::default();
            scheduled_contexts.clear();
            borrowed_callables_set.clear();
            scheduled_roots.clear();
            scheduled_epochs.clear();
            schedule_deps.clear();
            continue;
        }
        let stale = stale_scheduled_instances(
            &updated_epochs,
            &scheduled_epochs,
            &instance_deps,
            &schedule_deps,
            &schedule.borrowed_callable_functions,
            (!has_unmatched_trait_method).then_some(&dynamic_targets),
        );
        if !stale.is_empty() {
            // Evict only instances whose analysis epoch predates an updated callee's
            // cleanup_accesses publication epoch.
            schedule.functions.retain(|item| {
                let keep = !stale.contains(&OrderedInstanceKey(item.instance.clone()));
                if !keep {
                    scheduled_contexts.remove(&(item.instance.clone(), item.context.clone()));
                }
                keep
            });
            schedule
                .closure_definitions
                .retain(|item| !stale.contains(&OrderedInstanceKey(item.instance.clone())));
            schedule
                .aliases
                .retain(|item| !stale.contains(&OrderedInstanceKey(item.instance.clone())));
            schedule.borrowed_callable_functions.retain(|key| {
                let keep = !stale.contains(&OrderedInstanceKey(key.clone()));
                if !keep {
                    borrowed_callables_set.remove(key);
                }
                keep
            });
            scheduled_roots.retain(|key| !stale.contains(key));
            scheduled_epochs.retain(|key, _| !stale.contains(key));
            schedule_deps.retain(|key, _| !stale.contains(key));
            continue;
        }
        if deferred {
            continue;
        }
        if previous == (roots.len(), types.len()) {
            let verification_session =
                elaboration::verification::PackageSession::new(active_package)
                    .with_runtime_instances(&local_runtime_instances)
                    .with_source(dispatch_source)
                    .with_shared_dispatch(shared_dispatch_ref)
                    .with_runtime_instance_index(rt_index)
                    .with_global_runtime_deliveries(&graph.global_runtime_deliveries)
                    .with_caches(std::mem::take(&mut retained_caches));
            let mut cleanup_session = drop_protocol.map(|protocol| {
                verification_session
                    .cleanup_session(world, protocol, budget)
                    .require_runtime_instances()
                    .with_text_provenance(text_provenance)
                    .with_caches(std::mem::take(&mut retained_cleanup_caches))
            });
            let t_dyn = crate::timings::phase("host_prep_dyn_cleanups");
            let prev_receivers_len = receivers.len();
            let dyn_cleanups = collect_dyn_cleanups(
                active_package,
                graph,
                &mut cleanup_session,
                initial_roots_len,
                &mut roots,
                &mut receivers,
                &mut types,
                fuel,
            )?;
            drop(t_dyn);
            if let Some(c) = cleanup_session {
                retained_cleanup_caches = c.into_caches();
            }
            if previous != (roots.len(), types.len()) {
                for r in &roots[previous.0..] {
                    roots_set.insert(r.clone());
                }
                for t in &types[previous.1..] {
                    types_set.insert(t.clone());
                }
                for (rk, rs) in &receivers[prev_receivers_len..] {
                    receivers_map.insert(rk.clone(), rs.clone());
                }
                retained_caches = verification_session.into_caches();
                continue;
            }
            // Contract proofs use the final runtime-instance and cleanup-access
            // overlay. Provisional rounds are never published, and repeating
            // these proofs while dependencies grow provides no reusable evidence.
            // Include higher-order bodies even if they have no root schedule.
            if validate_contracts {
                let _t_contracts = crate::timings::phase("host_prep_residual_contracts");
                let total_fns = graph.functions.len();
                if parallel_jobs > 1 && total_fns >= 16 && *fuel >= 1_000_000 {
                    retained_caches = verification_session.into_caches();
                    let worker_count = (total_fns / 8).clamp(2, parallel_jobs);
                    let next_idx = std::sync::atomic::AtomicUsize::new(0);
                    let start_fuel = *fuel;
                    let local_rt_ref = local_runtime_instances.as_slice();
                    let pkg_indexes = retained_caches.package_indexes();
                    let worker_res: Vec<(Option<(usize, String)>, usize)> =
                        std::thread::scope(|scope| {
                            let mut handles = Vec::with_capacity(worker_count);
                            for _ in 0..worker_count {
                                let next_idx = &next_idx;
                                let handle = std::thread::Builder::new()
                                    .stack_size(8 * 1024 * 1024)
                                    .spawn_scoped(scope, move || {
                                        let session =
                                            elaboration::verification::PackageSession::new(
                                                active_package,
                                            )
                                            .with_runtime_instances(local_rt_ref)
                                            .with_source(dispatch_source)
                                            .with_package_indexes(pkg_indexes)
                                            .with_runtime_instance_index(rt_index);
                                        let mut local_fuel = start_fuel;
                                        let mut first_err: Option<(usize, String)> = None;
                                        loop {
                                            let idx = next_idx
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            if idx >= total_fns {
                                                break;
                                            }
                                            let instance = &graph.functions[idx];
                                            let mut contract_limits =
                                                elaboration::verification::Limits::default();
                                            contract_limits.arithmetic.steps = local_fuel;
                                            let checked = session.validate_residual_contracts(
                                                &instance.function,
                                                &mut contract_limits,
                                            );
                                            local_fuel = contract_limits.arithmetic.steps;
                                            if let Err(mut error) = checked {
                                                error.source = error
                                                    .source
                                                    .original(&graph.expansion_sources)
                                                    .unwrap_or(error.source);
                                                let msg = format!(
                                                    "residual program contract: {}: {error}",
                                                    instance.function.name
                                                );
                                                if first_err
                                                    .as_ref()
                                                    .is_none_or(|(prev_idx, _)| idx < *prev_idx)
                                                {
                                                    first_err = Some((idx, msg));
                                                }
                                                break;
                                            }
                                        }
                                        (first_err, start_fuel.saturating_sub(local_fuel))
                                    })
                                    .expect("failed to spawn residual contract worker");
                                handles.push(handle);
                            }
                            handles
                                .into_iter()
                                .map(|h| h.join().expect("residual contract worker panicked"))
                                .collect()
                        });
                    let mut earliest_err: Option<(usize, String)> = None;
                    let mut total_spent: usize = 0;
                    for (err, spent) in worker_res {
                        total_spent = total_spent.saturating_add(spent);
                        if let Some((idx, msg)) = err
                            && earliest_err
                                .as_ref()
                                .is_none_or(|(prev_idx, _)| idx < *prev_idx)
                        {
                            earliest_err = Some((idx, msg));
                        }
                    }
                    if let Some((_, msg)) = earliest_err {
                        return Err(msg);
                    }
                    *fuel = fuel
                        .checked_sub(total_spent)
                        .ok_or("residual program contract budget exhausted")?;
                } else {
                    for instance in &graph.functions {
                        let mut contract_limits = elaboration::verification::Limits::default();
                        contract_limits.arithmetic.steps = *fuel;
                        let checked = verification_session
                            .validate_residual_contracts(&instance.function, &mut contract_limits);
                        *fuel = contract_limits.arithmetic.steps;
                        checked.map_err(|mut error| {
                            error.source = error
                                .source
                                .original(&graph.expansion_sources)
                                .unwrap_or(error.source);
                            format!(
                                "residual program contract: {}: {error}",
                                instance.function.name
                            )
                        })?;
                    }
                    drop(verification_session);
                }
            } else {
                drop(verification_session);
            }
            let order: std::collections::HashMap<iir::InstanceKey, usize> = graph
                .functions
                .iter()
                .enumerate()
                .map(|(index, instance)| (instance.key.clone(), index))
                .collect();
            schedule.functions.sort_by_key(|item| {
                order.get(&item.instance).copied().unwrap_or(usize::MAX)
            });
            let (_, _, mut graph) = cached_graph.take().unwrap();
            let t_erase = crate::timings::phase("host_prep_runtime_id_erasure");
            let mut dyn_pinned = Vec::new();
            fn collect_dyn_invoke_methods(
                steps: &[iir::cleanup::Step],
                out: &mut Vec<iir::InstanceKey>,
            ) {
                for step in steps {
                    match step {
                        iir::cleanup::Step::Invoke { method, .. } => out.push(method.clone()),
                        iir::cleanup::Step::IfConstructed { steps, .. } => {
                            collect_dyn_invoke_methods(steps, out);
                        }
                        iir::cleanup::Step::Switch { branches, .. } => {
                            for branch in branches {
                                collect_dyn_invoke_methods(branch, out);
                            }
                        }
                        iir::cleanup::Step::Select { cases } => {
                            for case in cases {
                                collect_dyn_invoke_methods(&case.steps, out);
                            }
                        }
                        iir::cleanup::Step::Release { .. }
                        | iir::cleanup::Step::DropTraitObject { .. } => {}
                    }
                }
            }
            for dc in &dyn_cleanups {
                collect_dyn_invoke_methods(&dc.program.steps, &mut dyn_pinned);
            }
            let mut erase_fuel = (*fuel).max(250_000).min(10_000_000);
            let _ = iir::runtime_erasure::erase_runtime_id_monomorphizations(
                &mut graph,
                Some(&mut schedule),
                Some(&entry),
                &dyn_pinned,
                &mut erase_fuel,
            )?;
            drop(t_erase);
            let t_cert = crate::timings::phase("host_prep_certify_behavior");
            let mut cert_fuel = (*fuel).max(250_000).min(2_000_000);
            elaboration::verification::behavior::certify_iir_package(
                &mut graph,
                Some(&schedule),
                &mut cert_fuel,
            );
            drop(t_cert);
            return Ok(Executable {
                entry,
                graph,
                schedule,
                dyn_cleanups,
            });
        }
    }
}

fn collect_pattern_then_hooks(
    pattern: &nir::program::Pattern,
    projection_hooks: &mut Vec<nir::program::SourceRange>,
    hooks: &mut Vec<(nir::program::SourceRange, iir::cleanup::Boundary)>,
    fuel: &mut usize,
) -> Result<(), String> {
    use iir::cleanup::Boundary;
    use nir::program::Pattern;
    let mut pending = vec![pattern];
    while let Some(pattern) = pending.pop() {
        *fuel = fuel
            .checked_sub(1)
            .ok_or("pattern cleanup hook budget exhausted")?;
        match pattern {
            Pattern::Then { first, value, next } => {
                projection_hooks.push(value.source);
                hooks.push((value.source, Boundary::PatternFailure));
                pending.push(next);
                pending.push(first);
            }
            Pattern::OptionalPresent(inner)
            | Pattern::ErrorResult { inner, .. }
            | Pattern::Observe { inner, .. }
            | Pattern::Guard { pattern: inner, .. }
            | Pattern::Remap { pattern: inner, .. }
            | Pattern::Binding { inner, .. } => pending.push(inner),
            Pattern::Tuple(fields)
            | Pattern::TypeTuple(fields)
            | Pattern::Or(fields)
            | Pattern::NominalType { fields, .. }
            | Pattern::Record { fields, .. }
            | Pattern::AnonymousRecord { fields, .. }
            | Pattern::Variant { fields, .. }
            | Pattern::NormalForm {
                arguments: fields, ..
            } => {
                *fuel = fuel
                    .checked_sub(fields.len())
                    .ok_or("pattern cleanup hook field budget exhausted")?;
                pending.extend(fields.iter().rev());
            }
            Pattern::CodeEvidence { .. }
            | Pattern::OptionalAbsent
            | Pattern::Wild
            | Pattern::Unit
            | Pattern::Literal(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        InstanceDeps, affected_cleanup_instances, build_topo_levels, stale_scheduled_instances,
    };
    use elaboration::verification::memory::OrderedInstanceKey;
    use nir::DeclarationId;
    use std::collections::{BTreeMap, BTreeSet, HashMap};

    #[test]
    fn build_topo_levels_places_drop_tier_and_callees_before_callers() {
        let mk_fn = |local| iir::FunctionInstance {
            key: iir::InstanceKey {
                declaration: DeclarationId { package: 1, local },
                arguments: vec![].into(),
            },
            function: nir::program::Function {
                interface: nir::program::FunctionDeclaration {
                    source: nir::program::SourceRange::generated(local),
                    phase: nir::program::FunctionPhase::Runtime,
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
                    declaration: DeclarationId { package: 1, local },
                    name: format!("f{local}"),
                    signature: nir::Term::Function {
                        parameters: vec![],
                        result: Box::new(nir::Term::Primitive(nir::Primitive::Void)),
                    },
                    parameters: vec![],
                    env_parameters: vec![],
                    defaults: vec![],
                },
                body: nir::program::Expr {
                    kind: nir::program::ExprKind::Unit,
                    ty: nir::Term::Primitive(nir::Primitive::Void),
                    source: nir::program::SourceRange::generated(local),
                },
                runtime_deliveries: BTreeMap::new(),
            },
            behavior: None,
            callsite_behaviors: vec![],
            separated_params: vec![],
        };
        let key = |local| {
            OrderedInstanceKey(iir::InstanceKey {
                declaration: DeclarationId { package: 1, local },
                arguments: vec![].into(),
            })
        };
        let mut graph = iir::Package::default();
        // 0: main -> calls 1 (mid)
        // 1: mid -> calls 2 (leaf)
        // 2: leaf
        // 3: drop_fn -> calls 4 (drop_helper)
        // 4: drop_helper
        for local in 0..5 {
            graph.functions.push(mk_fn(local));
        }
        let mut instance_deps = BTreeMap::new();
        instance_deps.insert(
            key(0),
            InstanceDeps {
                callees: BTreeSet::from([key(1)]),
                dynamic_or_unknown: false,
            },
        );
        instance_deps.insert(
            key(1),
            InstanceDeps {
                callees: BTreeSet::from([key(2)]),
                dynamic_or_unknown: false,
            },
        );
        instance_deps.insert(key(2), InstanceDeps::default());
        instance_deps.insert(
            key(3),
            InstanceDeps {
                callees: BTreeSet::from([key(4)]),
                dynamic_or_unknown: false,
            },
        );
        instance_deps.insert(key(4), InstanceDeps::default());

        let mut receivers = HashMap::new();
        receivers.insert(key(3).0, nir::Term::Primitive(nir::Primitive::U8));

        let levels = build_topo_levels(&graph, &instance_deps, &BTreeMap::new(), &receivers);
        let level_of = |idx: usize| levels.iter().position(|lvl| lvl.contains(&idx)).unwrap();
        // Drop helper (4) < drop_fn (3) < normal leaf (2) < mid (1) < main (0)
        assert!(level_of(4) < level_of(3));
        assert!(level_of(3) < level_of(2));
        assert!(level_of(2) < level_of(1));
        assert!(level_of(1) < level_of(0));
    }

    #[test]
    fn stale_scheduled_instances_skips_callers_analyzed_after_callee_update_epoch() {
        let key = |local| {
            OrderedInstanceKey(iir::InstanceKey {
                declaration: DeclarationId { package: 1, local },
                arguments: vec![].into(),
            })
        };
        let callee = key(1);
        let fresh_caller = key(2);
        let stale_caller = key(3);
        let disjoint = key(4);

        let mut instance_deps = BTreeMap::new();
        instance_deps.insert(callee.clone(), InstanceDeps::default());
        instance_deps.insert(
            fresh_caller.clone(),
            InstanceDeps {
                callees: BTreeSet::from([callee.clone()]),
                dynamic_or_unknown: false,
            },
        );
        instance_deps.insert(
            stale_caller.clone(),
            InstanceDeps {
                callees: BTreeSet::from([callee.clone()]),
                dynamic_or_unknown: false,
            },
        );
        instance_deps.insert(disjoint.clone(), InstanceDeps::default());

        // Callee published its updated cleanup_accesses at epoch 2.
        // `fresh_caller` ran at epoch 2 (after callee's live update) -> NOT stale.
        // `stale_caller` ran at epoch 1 (before callee's update) -> STALE.
        let updated_epochs = BTreeMap::from([(callee.clone(), 2)]);
        let scheduled_epochs = BTreeMap::from([
            (callee.clone(), 1),
            (fresh_caller.clone(), 2),
            (stale_caller.clone(), 1),
            (disjoint.clone(), 1),
        ]);

        let stale = stale_scheduled_instances(
            &updated_epochs,
            &scheduled_epochs,
            &instance_deps,
            &BTreeMap::new(),
            &[],
            None,
        );
        assert!(stale.contains(&stale_caller));
        assert!(!stale.contains(&fresh_caller));
        assert!(!stale.contains(&disjoint));
        assert!(!stale.contains(&callee));

        // Direct-only updated callees do not evict unrelated dynamic callers,
        // while address-taken updated callees do.
        let dyn_caller = key(5);
        instance_deps.insert(
            dyn_caller.clone(),
            InstanceDeps {
                callees: BTreeSet::new(),
                dynamic_or_unknown: true,
            },
        );
        let mut scheduled_with_dyn = scheduled_epochs;
        scheduled_with_dyn.insert(dyn_caller.clone(), 1);
        let empty_targets = std::collections::HashSet::new();
        let stale_direct = stale_scheduled_instances(
            &updated_epochs,
            &scheduled_with_dyn,
            &instance_deps,
            &BTreeMap::new(),
            &[],
            Some(&empty_targets),
        );
        assert!(!stale_direct.contains(&dyn_caller));
        let addr_taken = std::collections::HashSet::from([callee.0.clone()]);
        let stale_dyn = stale_scheduled_instances(
            &updated_epochs,
            &scheduled_with_dyn,
            &instance_deps,
            &BTreeMap::new(),
            &[],
            Some(&addr_taken),
        );
        assert!(stale_dyn.contains(&dyn_caller));
    }

    #[test]
    fn affected_cleanup_instances_evicts_transitive_dynamic_drop_and_borrowed_keeps_disjoint() {
        let key = |local| {
            OrderedInstanceKey(iir::InstanceKey {
                declaration: DeclarationId { package: 1, local },
                arguments: vec![].into(),
            })
        };
        let leaf_changed = key(1);
        let direct_caller = key(2);
        let transitive_caller = key(3);
        let drop_caller = key(4);
        let dynamic_fn = key(5);
        let borrowed_fn = key(6);
        let disjoint_fn = key(7);

        let mut instance_deps = BTreeMap::new();
        instance_deps.insert(leaf_changed.clone(), InstanceDeps::default());
        instance_deps.insert(
            direct_caller.clone(),
            InstanceDeps {
                callees: BTreeSet::from([leaf_changed.clone()]),
                dynamic_or_unknown: false,
            },
        );
        instance_deps.insert(
            transitive_caller.clone(),
            InstanceDeps {
                callees: BTreeSet::from([direct_caller.clone()]),
                dynamic_or_unknown: false,
            },
        );
        instance_deps.insert(drop_caller.clone(), InstanceDeps::default());
        instance_deps.insert(
            dynamic_fn.clone(),
            InstanceDeps {
                callees: BTreeSet::new(),
                dynamic_or_unknown: true,
            },
        );
        instance_deps.insert(disjoint_fn.clone(), InstanceDeps::default());

        let schedule_deps =
            BTreeMap::from([(drop_caller.clone(), BTreeSet::from([leaf_changed.clone()]))]);
        let borrowed_callables = vec![borrowed_fn.0.clone()];
        let changed = BTreeSet::from([leaf_changed.clone()]);

        let affected = affected_cleanup_instances(
            &changed,
            &instance_deps,
            &schedule_deps,
            &borrowed_callables,
        );
        assert!(affected.contains(&leaf_changed));
        assert!(affected.contains(&direct_caller));
        assert!(affected.contains(&transitive_caller));
        assert!(affected.contains(&drop_caller));
        assert!(affected.contains(&dynamic_fn));
        assert!(affected.contains(&OrderedInstanceKey(borrowed_fn.0)));
        assert!(!affected.contains(&disjoint_fn));
    }

    #[test]
    fn type_already_in_graph_recognizes_primitives_and_materialized_nominals_conservatively() {
        let mut graph = iir::Package::default();
        let present_nominal = nir::Term::Nominal {
            declaration: DeclarationId {
                package: 1,
                local: 10,
            },
            arguments: vec![],
        };
        let missing_nominal = nir::Term::Nominal {
            declaration: DeclarationId {
                package: 1,
                local: 11,
            },
            arguments: vec![],
        };
        graph.nominals.push(iir::NominalInstance {
            ty: present_nominal.clone(),
            definition: iir::NominalDefinition::Struct(nir::program::Struct {
                parameter_types: vec![],
                capabilities: vec![],
                requirements: vec![],
                type_parameters: vec![],
                declaration: DeclarationId {
                    package: 1,
                    local: 10,
                },
                name: "Present".into(),
                fields: vec![],
                packed: nir::program::PackedMode::None,
            }),
        });

        assert!(super::type_already_in_graph(
            &graph,
            &nir::Term::Primitive(nir::Primitive::U32),
            0
        ));
        assert!(super::type_already_in_graph(&graph, &present_nominal, 0));
        assert!(super::type_already_in_graph(
            &graph,
            &nir::Term::Optional(Box::new(present_nominal.clone())),
            0
        ));
        assert!(super::type_already_in_graph(
            &graph,
            &nir::Term::ErrorResult {
                errors: vec![present_nominal.clone()],
                result: Box::new(nir::Term::Primitive(nir::Primitive::U64)),
            },
            0
        ));
        assert!(super::type_already_in_graph(
            &graph,
            &nir::Term::Tuple(vec![
                present_nominal.clone(),
                nir::Term::Pointer(Box::new(nir::Term::Primitive(nir::Primitive::U8))),
            ]),
            0
        ));
        assert!(!super::type_already_in_graph(&graph, &missing_nominal, 0));
        assert!(!super::type_already_in_graph(
            &graph,
            &nir::Term::Optional(Box::new(missing_nominal)),
            0
        ));
        assert!(!super::type_already_in_graph(
            &graph,
            &nir::Term::NormalForm {
                head: DeclarationId {
                    package: 1,
                    local: 12,
                },
                sort: nir::Sort::Type,
                arguments: vec![],
            },
            0
        ));
    }
}
