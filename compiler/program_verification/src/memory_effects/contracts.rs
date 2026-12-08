//! Interface visibility boundary enforcement, conditional `outcomes` checking,
//! `&r T` return reachability verification with fix-it generation, and trait
//! `impl` conformance checking.
use super::two_graph::{
    Analyzer, AnalyzerIndex, BodyAnalysis, DepEdge, EffectFootprint, TwoGraphState,
    is_constant_view,
};
use super::view_algebra::{
    ExportedViewContainment, ResourceInstanceId, TriBool, ViewIdentity, ViewRecord, view_subset,
};
use super::{Error, ErrorKind, FunctionSummary, PackageReport};
use crate::Limits;
use nir::program::{
    ContractBoundary, Expr, ExprKind as K, Function, FunctionPhase, LocalId, MethodContract,
    OutcomeContract, Package, ReachabilityTarget, SourceRange,
};
use nir::{DeclarationId, Term};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// Resolved callee contract exposed to callers (strictly obeying visibility boundaries).
#[derive(Clone, Debug)]
pub struct EffectiveCallContract {
    pub declaration: DeclarationId,
    pub name: String,
    pub boundary: ContractBoundary,
    pub pure: bool,
    pub parameter_locals: Vec<LocalId>,
    pub env_parameter_locals: Vec<LocalId>,
    pub parameter_types: Vec<Term>,
    pub preconditions: Vec<Expr>,
    pub outcomes: Option<OutcomeContract>,
    pub result_reachability: Vec<ReachabilityTarget>,
    /// Populated ONLY for `Private` callees (or concrete `Drop` impls); never
    /// used to bypass `Public`/`CaseDef`/`TraitMethod` boundaries.
    pub inferred_footprint: EffectFootprint,
    pub inferred_return_deps: Vec<DepEdge>,
    /// When calling a `K::TraitMethod`, maps the trait's `self_parameter` to the
    /// call-site `subject` term so associated `spec fn`s (`Self.as(Trait).xxx_view`)
    /// resolve against the concrete receiver type.
    pub trait_self_binding: Option<(DeclarationId, Term)>,
}

/// Oracle resolving callee contracts during two-graph analysis.
pub trait ContractOracle {
    fn resolve_call_contract(
        &self,
        callee: &Expr,
        limits: &mut Limits,
    ) -> Result<Option<EffectiveCallContract>, Error>;

    fn resolve_decl_contract(
        &self,
        declaration: DeclarationId,
        limits: &mut Limits,
    ) -> Result<Option<EffectiveCallContract>, Error>;

    fn exported_containments(&self) -> &Arc<BTreeSet<ExportedViewContainment>>;

    fn parameter_names(&self, _declaration: DeclarationId) -> Option<&[String]> {
        None
    }
}

struct PackageOracle<'a> {
    package: &'a Package,
    analyzer_index: AnalyzerIndex<'a>,
    functions_by_id: HashMap<DeclarationId, &'a Function>,
    traits_by_id: HashMap<DeclarationId, &'a nir::program::Trait>,
    trait_methods_by_id: HashMap<(DeclarationId, DeclarationId), &'a MethodContract>,
    trait_self_params: HashMap<DeclarationId, DeclarationId>,
    method_impls: HashMap<DeclarationId, (&'a nir::program::Implementation, DeclarationId)>,
    exported_containments: Arc<BTreeSet<ExportedViewContainment>>,
    parameter_names: Option<&'a BTreeMap<DeclarationId, Vec<String>>>,
    summaries: RwLock<HashMap<DeclarationId, Arc<FunctionSummary>>>,
}

impl<'a> PackageOracle<'a> {
    fn new(
        package: &'a Package,
        parameter_names: Option<&'a BTreeMap<DeclarationId, Vec<String>>>,
    ) -> Self {
        let analyzer_index = AnalyzerIndex::new(package);
        let functions_by_id: HashMap<DeclarationId, &'a Function> = package
            .functions
            .iter()
            .map(|f| (f.declaration, f))
            .collect();
        let mut trait_methods_by_id = HashMap::new();
        let mut traits_by_id = HashMap::with_capacity(package.traits.len());
        let mut trait_self_params = HashMap::with_capacity(package.traits.len());
        for tr in &package.traits {
            traits_by_id.insert(tr.declaration, tr);
            trait_self_params.insert(tr.declaration, tr.self_parameter);
            for m in &tr.methods {
                trait_methods_by_id.insert((tr.declaration, m.declaration), m);
            }
        }
        let mut method_impls = HashMap::new();
        for imp in &package.implementations {
            if let Some(interface) = imp.interface
                && let Some(tr) = traits_by_id.get(&interface).copied()
            {
                for (method_name, body_decl) in &imp.methods {
                    if tr
                        .methods
                        .iter()
                        .find(|m| m.name == *method_name)
                        .is_some_and(|m| m.default != Some(*body_decl))
                    {
                        method_impls.insert(*body_decl, (imp, tr.self_parameter));
                    }
                }
            }
        }
        Self {
            package,
            analyzer_index,
            functions_by_id,
            traits_by_id,
            trait_methods_by_id,
            trait_self_params,
            method_impls,
            exported_containments: Arc::new(BTreeSet::new()),
            parameter_names,
            summaries: RwLock::new(HashMap::with_capacity(package.functions.len())),
        }
    }

    fn boundary_of(&self, decl: DeclarationId) -> ContractBoundary {
        self.package
            .contract_boundaries
            .get(&decl)
            .copied()
            .unwrap_or(ContractBoundary::Private)
    }

    fn record_summary(&self, summary: FunctionSummary) -> Arc<FunctionSummary> {
        let decl = summary.declaration;
        let summary = Arc::new(summary);
        self.summaries
            .write()
            .expect("memory_effects summary lock poisoned")
            .insert(decl, Arc::clone(&summary));
        summary
    }

    fn summary_of(&self, decl: DeclarationId) -> Option<Arc<FunctionSummary>> {
        self.summaries
            .read()
            .expect("memory_effects summary lock poisoned")
            .get(&decl)
            .cloned()
    }
}

/// Per-worker view over a shared `PackageOracle`, keeping cycle-detection state
/// thread-local so independent functions verify in parallel without holding any
/// lock during analysis.
struct WorkerOracle<'o, 'a> {
    shared: &'o PackageOracle<'a>,
    in_progress: RefCell<BTreeSet<DeclarationId>>,
}

impl<'o, 'a> WorkerOracle<'o, 'a> {
    fn new(shared: &'o PackageOracle<'a>) -> Self {
        Self {
            shared,
            in_progress: RefCell::new(BTreeSet::new()),
        }
    }

    fn ensure_private_summary(
        &self,
        function: &Function,
        limits: &mut Limits,
    ) -> Result<Option<Arc<FunctionSummary>>, Error> {
        if let Some(existing) = self.shared.summary_of(function.declaration) {
            return Ok(Some(existing));
        }
        if !self.in_progress.borrow_mut().insert(function.declaration) {
            // Recursive private cycle: return None so caller falls back conservatively.
            return Ok(None);
        }
        let result = verify_function_inner(self.shared.package, self, function, limits);
        self.in_progress.borrow_mut().remove(&function.declaration);
        let summary = result?;
        Ok(Some(self.shared.record_summary(summary)))
    }
}

impl ContractOracle for WorkerOracle<'_, '_> {
    fn resolve_call_contract(
        &self,
        callee: &Expr,
        limits: &mut Limits,
    ) -> Result<Option<EffectiveCallContract>, Error> {
        match &callee.kind {
            K::Function(decl)
            | K::FunctionInstance {
                declaration: decl, ..
            }
            | K::PlannedFunctionInstance {
                declaration: decl, ..
            } => self.resolve_decl_contract(*decl, limits),
            K::TraitMethod {
                interface,
                member,
                subject,
                ..
            } => {
                let Some(method) = self
                    .shared
                    .trait_methods_by_id
                    .get(&(*interface, *member))
                    .copied()
                else {
                    return Ok(None);
                };
                let param_types = match method.signature.callable_signature() {
                    Ok(Term::Function { parameters, .. }) => {
                        parameters.iter().map(|p| p.ty.clone()).collect()
                    }
                    _ => vec![],
                };
                let trait_self_binding = self
                    .shared
                    .trait_self_params
                    .get(interface)
                    .map(|&self_param| (self_param, subject.clone()));
                Ok(Some(EffectiveCallContract {
                    declaration: method.declaration,
                    name: method.name.clone(),
                    boundary: ContractBoundary::TraitMethod,
                    pure: method.pure,
                    parameter_locals: method.parameter_bindings.clone(),
                    env_parameter_locals: Vec::new(),
                    parameter_types: param_types,
                    preconditions: method.program.preconditions.clone(),
                    outcomes: method.program.outcomes.clone(),
                    result_reachability: method.program.result_reachability.clone(),
                    inferred_footprint: EffectFootprint::default(),
                    inferred_return_deps: Vec::new(),
                    trait_self_binding,
                }))
            }
            _ => Ok(None),
        }
    }

    fn resolve_decl_contract(
        &self,
        declaration: DeclarationId,
        limits: &mut Limits,
    ) -> Result<Option<EffectiveCallContract>, Error> {
        let Some(func) = self.shared.functions_by_id.get(&declaration).copied() else {
            return Ok(None);
        };
        let boundary = self.shared.boundary_of(declaration);
        let param_types = match func.signature.callable_signature() {
            Term::Function { parameters, .. } => parameters.iter().map(|p| p.ty.clone()).collect(),
            _ => vec![],
        };
        let (inferred_footprint, inferred_return_deps) =
            if boundary == ContractBoundary::Private && func.outcomes.is_none() && !func.pure {
                match self.ensure_private_summary(func, limits)? {
                    Some(summary) => (summary.footprint.clone(), summary.return_deps.clone()),
                    None => {
                        let mut conservative = EffectFootprint::default();
                        conservative.record_system(func.source);
                        (conservative, Vec::new())
                    }
                }
            } else if func.name == "drop" {
                // Concrete `Drop.drop` body summary is allowed for implicit cleanup inclusion.
                let summary = self.shared.summary_of(declaration);
                match summary {
                    Some(s) => (s.footprint.clone(), s.return_deps.clone()),
                    None => (EffectFootprint::default(), Vec::new()),
                }
            } else {
                (EffectFootprint::default(), Vec::new())
            };
        Ok(Some(EffectiveCallContract {
            declaration,
            name: func.name.clone(),
            boundary,
            pure: func.pure,
            parameter_locals: func.parameters.clone(),
            env_parameter_locals: func.env_parameters.iter().map(|e| e.binding).collect(),
            parameter_types: param_types,
            preconditions: func.preconditions.clone(),
            outcomes: func.outcomes.clone(),
            result_reachability: func.result_reachability.clone(),
            inferred_footprint,
            inferred_return_deps,
            trait_self_binding: None,
        }))
    }

    fn exported_containments(&self) -> &Arc<BTreeSet<ExportedViewContainment>> {
        &self.shared.exported_containments
    }

    fn parameter_names(&self, declaration: DeclarationId) -> Option<&[String]> {
        self.shared
            .parameter_names
            .and_then(|map| map.get(&declaration).map(Vec::as_slice))
    }
}

fn function_lpt_weight(function: &Function) -> usize {
    let span = function
        .body
        .source
        .end
        .saturating_sub(function.body.source.start) as usize;
    let body_hint = match &function.body.kind {
        K::Block { statements, .. } => statements.len().saturating_mul(128),
        _ => 16,
    };
    span.max(body_hint) + function.parameters.len() * 32
}

/// Verify all runtime functions and trait implementations in `package`.
pub fn verify_package(package: &Package, limits: &mut Limits) -> Result<PackageReport, Error> {
    verify_package_incremental(package, &BTreeSet::new(), limits)
}

/// Incremental verification skipping already-verified upstream packages while
/// keeping their declared contracts available to callers in the primary package.
pub fn verify_package_incremental(
    package: &Package,
    verified_packages: &BTreeSet<u64>,
    limits: &mut Limits,
) -> Result<PackageReport, Error> {
    verify_package_incremental_with_param_names(package, verified_packages, None, limits)
}

/// Incremental verification with source-level parameter names for diagnostic
/// messages and actionable reachability fix-it suggestions (`-> &a &b str`).
pub fn verify_package_incremental_with_param_names(
    package: &Package,
    verified_packages: &BTreeSet<u64>,
    parameter_names: Option<&BTreeMap<DeclarationId, Vec<String>>>,
    limits: &mut Limits,
) -> Result<PackageReport, Error> {
    let mut oracle = PackageOracle::new(package, parameter_names);
    let mut report = PackageReport::default();

    // 1. Pre-derive exported `spec fn` containment summaries within this package
    //    and make them available to all functions verified in this pass.
    let containments = derive_spec_view_containments(package, &oracle, limits)?;
    oracle.exported_containments = Arc::new(containments.clone());
    report.exported_containments = containments;

    // 2. Verify every runtime non-`spec` function body not in `verified_packages`.
    let targets: Vec<&Function> = package
        .functions
        .iter()
        .filter(|function| {
            !verified_packages.contains(&function.declaration.package)
                && function.phase == FunctionPhase::Runtime
                && !package.safety_contracts.is_spec(function.declaration)
        })
        .collect();

    let jobs = crate::default_parallel_jobs();
    let use_parallel =
        jobs > 1 && targets.len() >= 8 && limits.arithmetic.steps >= 500_000;

    if !use_parallel {
        let worker_oracle = WorkerOracle::new(&oracle);
        for function in &targets {
            if let Some(existing) = oracle.summary_of(function.declaration) {
                report
                    .summaries
                    .insert(function.declaration, (*existing).clone());
                continue;
            }
            let summary = verify_function_inner(package, &worker_oracle, function, limits)?;
            let summary = oracle.record_summary(summary);
            report
                .summaries
                .insert(function.declaration, (*summary).clone());
        }
    } else {
        // Verify concrete `Drop.drop` bodies first so their summaries are
        // available for implicit cleanup checks regardless of parallel
        // scheduling order, while still reporting errors strictly in source
        // (`targets`) index order.
        let mut drop_indices = Vec::new();
        let mut rest_indices = Vec::new();
        for (idx, function) in targets.iter().enumerate() {
            if function.name == "drop" {
                drop_indices.push(idx);
            } else {
                rest_indices.push(idx);
            }
        }
        drop_indices.sort_unstable_by(|&a, &b| {
            function_lpt_weight(targets[b])
                .cmp(&function_lpt_weight(targets[a]))
                .then_with(|| a.cmp(&b))
        });
        rest_indices.sort_unstable_by(|&a, &b| {
            function_lpt_weight(targets[b])
                .cmp(&function_lpt_weight(targets[a]))
                .then_with(|| a.cmp(&b))
        });

        let results: Mutex<Vec<Option<Result<Arc<FunctionSummary>, Error>>>> =
            Mutex::new(vec![None; targets.len()]);
        let total_spent = AtomicUsize::new(0);
        let initial_steps = limits.arithmetic.steps;
        let max_limbs = limits.arithmetic.max_limbs;
        let max_terms = limits.max_terms;
        let oracle_ref = &oracle;
        let targets_ref = &targets;

        let run_batch = |batch: &[usize]| {
            if batch.is_empty() {
                return;
            }
            let worker_count = jobs.min(batch.len());
            if worker_count <= 1 {
                let worker_oracle = WorkerOracle::new(oracle_ref);
                let mut local_limits = Limits {
                    arithmetic: comptime_runtime::Budget {
                        steps: initial_steps,
                        max_limbs,
                    },
                    max_terms,
                };
                let mut local_results = Vec::with_capacity(batch.len());
                for &idx in batch {
                    let function = targets_ref[idx];
                    let res = if let Some(existing) = oracle_ref.summary_of(function.declaration) {
                        Ok(existing)
                    } else {
                        verify_function_inner(package, &worker_oracle, function, &mut local_limits)
                            .map(|summary| oracle_ref.record_summary(summary))
                    };
                    local_results.push((idx, res));
                }
                let spent = initial_steps.saturating_sub(local_limits.arithmetic.steps);
                total_spent.fetch_add(spent, Ordering::Relaxed);
                let mut guard = results.lock().expect("memory_effects results lock poisoned");
                for (idx, res) in local_results {
                    guard[idx] = Some(res);
                }
                return;
            }
            let cursor = AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for _ in 0..worker_count {
                    let cursor = &cursor;
                    let results = &results;
                    let total_spent = &total_spent;
                    std::thread::Builder::new()
                        .name("luna-mem-effects".into())
                        .stack_size(16 * 1024 * 1024)
                        .spawn_scoped(scope, move || {
                            let worker_oracle = WorkerOracle::new(oracle_ref);
                            let mut local_limits = Limits {
                                arithmetic: comptime_runtime::Budget {
                                    steps: initial_steps,
                                    max_limbs,
                                },
                                max_terms,
                            };
                            let mut local_results = Vec::new();
                            loop {
                                let pos = cursor.fetch_add(1, Ordering::Relaxed);
                                if pos >= batch.len() {
                                    break;
                                }
                                let idx = batch[pos];
                                let function = targets_ref[idx];
                                let res = if let Some(existing) =
                                    oracle_ref.summary_of(function.declaration)
                                {
                                    Ok(existing)
                                } else {
                                    verify_function_inner(
                                        package,
                                        &worker_oracle,
                                        function,
                                        &mut local_limits,
                                    )
                                    .map(|summary| oracle_ref.record_summary(summary))
                                };
                                local_results.push((idx, res));
                            }
                            let spent =
                                initial_steps.saturating_sub(local_limits.arithmetic.steps);
                            total_spent.fetch_add(spent, Ordering::Relaxed);
                            let mut guard =
                                results.lock().expect("memory_effects results lock poisoned");
                            for (idx, res) in local_results {
                                guard[idx] = Some(res);
                            }
                        })
                        .expect("failed to spawn memory_effects verification worker");
                }
            });
        };

        run_batch(&drop_indices);
        run_batch(&rest_indices);

        let spent = total_spent.load(Ordering::Relaxed);
        limits.arithmetic.steps = limits.arithmetic.steps.saturating_sub(spent);

        let slots = results
            .into_inner()
            .expect("memory_effects results lock poisoned");
        for (idx, slot) in slots.into_iter().enumerate() {
            let summary = slot.expect("every target function must be verified")?;
            report
                .summaries
                .insert(targets[idx].declaration, (*summary).clone());
        }
    }

    // 3. Verify trait `impl` conformance for `outcomes` and `&r T` reachability.
    verify_trait_impl_conformance(package, &oracle, verified_packages, limits)?;

    Ok(report)
}

/// Verify a single function inside `package`.
pub fn verify_single_function(
    package: &Package,
    function: &Function,
    limits: &mut Limits,
) -> Result<FunctionSummary, Error> {
    let oracle = PackageOracle::new(package, None);
    let worker_oracle = WorkerOracle::new(&oracle);
    verify_function_inner(package, &worker_oracle, function, limits)
}

fn verify_function_inner(
    package: &Package,
    oracle: &WorkerOracle<'_, '_>,
    function: &Function,
    limits: &mut Limits,
) -> Result<FunctionSummary, Error> {
    let boundary = oracle.shared.boundary_of(function.declaration);
    let mut analyzer = Analyzer::with_index(
        package,
        &oracle.shared.analyzer_index,
        oracle,
        function.declaration.package,
    );
    if let Some(&(imp, self_param)) = oracle.shared.method_impls.get(&function.declaration) {
        analyzer = analyzer.with_active_impl(imp, self_param);
    }
    let (entry_state, required_separations) = analyzer.build_entry_state(function, limits)?;

    // Analyze body against explicit `outcomes` (unconditional or per-case conditional).
    let primary_body = match &function.outcomes {
        Some(OutcomeContract::Unconditional { effect, source }) => {
            let allowed = analyzer.eval_effect_expr(&entry_state, effect, limits, 0)?;
            let body = analyzer.analyze_body(
                function,
                entry_state.clone(),
                required_separations.clone(),
                limits,
            )?;
            check_footprint_within_bound(
                &body.external_footprint,
                &allowed,
                &body.entry_state.facts,
                &function.name,
                None,
                *source,
            )?;
            body
        }
        Some(OutcomeContract::Conditional { cases, source }) => {
            let mut merged_body: Option<BodyAnalysis> = None;
            let mut prior_conditions: Vec<&Expr> = Vec::new();
            for case in cases {
                let mut arm_state = entry_state.clone();
                let mut ignored = Vec::new();
                // Negate all preceding case conditions (source-order `else` complement).
                for prev in &prior_conditions {
                    analyzer.assume_predicate(
                        &mut arm_state,
                        prev,
                        false,
                        &mut ignored,
                        limits,
                        0,
                    )?;
                }
                if let Some(cond) = &case.condition {
                    analyzer.assume_predicate(
                        &mut arm_state,
                        cond,
                        true,
                        &mut ignored,
                        limits,
                        0,
                    )?;
                    prior_conditions.push(cond);
                }
                let allowed = analyzer.eval_effect_expr(&arm_state, &case.effect, limits, 0)?;
                let arm_body = analyzer.analyze_body(
                    function,
                    arm_state,
                    required_separations.clone(),
                    limits,
                )?;
                check_footprint_within_bound(
                    &arm_body.external_footprint,
                    &allowed,
                    &arm_body.entry_state.facts,
                    &function.name,
                    case.label.as_deref(),
                    case.source,
                )?;
                merged_body = Some(match merged_body {
                    None => arm_body,
                    Some(mut acc) => {
                        acc.external_footprint
                            .union_with(&arm_body.external_footprint);
                        for dep in arm_body.return_deps {
                            if !acc.return_deps.contains(&dep) {
                                acc.return_deps.push(dep);
                            }
                        }
                        acc
                    }
                });
            }
            match merged_body {
                Some(b) => b,
                None => {
                    return Err(Error::new(
                        ErrorKind::OutcomeFootprintExceeded,
                        *source,
                        "conditional outcomes must have at least one arm",
                    ));
                }
            }
        }
        None => {
            let body = analyzer.analyze_body(
                function,
                entry_state.clone(),
                required_separations.clone(),
                limits,
            )?;
            // `pure fn` locks to P4: no external write/kill/system effects allowed.
            if function.pure {
                let empty_allowed = EffectFootprint::default();
                check_pure_no_external_mutation(
                    &body.external_footprint,
                    &empty_allowed,
                    &function.name,
                    function.source,
                )?;
            }
            body
        }
    };

    // Strict return reachability checking (`docs/resource-management/reachability.md`):
    // - On interface boundaries (`Public`, `CaseDef`, `TraitMethod`), NEVER infer
    //   return reachability from the body and NEVER apply single-param `&self` elision!
    // - On private functions, verify if explicit `&...` was written; otherwise publish
    //   body-inferred exact `return_deps`.
    let enforce_declared_reachability =
        boundary.is_interface_boundary() || !function.result_reachability.is_empty();
    let published_return_deps = if enforce_declared_reachability {
        let mut declared_views = Vec::with_capacity(function.result_reachability.len());
        for target in &function.result_reachability {
            declared_views.push(analyzer.eval_view_expr(&entry_state, &target.view, limits, 0)?);
        }
        let declared_union = ViewIdentity::union(declared_views.iter().map(|v| v.identity.clone()));
        let mut uncovered: Vec<&DepEdge> = Vec::new();
        for dep in &primary_body.return_deps {
            if is_constant_view(&dep.target) {
                continue;
            }
            if view_subset(&dep.target, &declared_union, &entry_state.facts) != TriBool::True {
                uncovered.push(dep);
            }
        }
        if !uncovered.is_empty() {
            let fix_it = format_reachability_fix_it(
                package,
                &entry_state,
                &primary_body.return_deps,
                &function.signature,
            );
            let mut err = Error::new(
                ErrorKind::UndeclaredReturnReachability,
                function.source,
                format!(
                    "function `{}` returns a view depending on `{}` which is not declared in its return type reachability qualifiers",
                    function.name,
                    uncovered
                        .iter()
                        .map(|d| d.provenance.description.as_str())
                        .collect::<Vec<_>>()
                        .join("`, `")
                ),
            )
            .with_fix_it(fix_it);
            for dep in uncovered {
                err = err.with_note(
                    dep.provenance.source,
                    format!(
                        "returned dependency `{}` originates here",
                        dep.provenance.description
                    ),
                );
            }
            if !declared_views.is_empty() {
                let declared_desc = declared_views
                    .iter()
                    .map(|v| format!("`{}`", v.provenance.description))
                    .collect::<Vec<_>>()
                    .join(", ");
                err = err.with_note(
                    function.source,
                    format!("declared return reachability covers: {declared_desc}"),
                );
            }
            return Err(err);
        }
        declared_views
            .into_iter()
            .map(|v| DepEdge {
                target: v.identity,
                kind: super::two_graph::DepKind::Alive,
                provenance: v.provenance,
            })
            .collect()
    } else {
        primary_body.return_deps.clone()
    };

    // Publish summary respecting visibility boundary!
    let (published_footprint, is_precise) =
        if function.outcomes.is_some() || function.pure || boundary == ContractBoundary::Private {
            (primary_body.external_footprint.clone(), true)
        } else {
            // Unannotated non-`pure` interface boundary -> conservative signature upper bound.
            let mut conservative = EffectFootprint::default();
            conservative.record_system(function.source);
            (conservative, false)
        };

    let is_read_only = published_footprint.is_read_only();
    let is_effect_free = published_footprint.is_empty();
    Ok(FunctionSummary {
        declaration: function.declaration,
        boundary,
        footprint: published_footprint,
        return_deps: published_return_deps,
        required_separations,
        is_precise,
        is_read_only,
        is_effect_free,
    })
}

/// Check `actual <= allowed` for all six orthogonal memory effects.
fn check_footprint_within_bound(
    actual: &EffectFootprint,
    allowed: &EffectFootprint,
    facts: &super::view_algebra::AlgebraFacts,
    fn_name: &str,
    case_label: Option<&str>,
    contract_source: SourceRange,
) -> Result<(), Error> {
    let arm_desc = case_label
        .map(|l| format!(" (outcomes case:{l})"))
        .unwrap_or_default();

    let allowed_reads = ViewIdentity::union(allowed.reads.iter().map(|v| v.identity.clone()));
    for r in &actual.reads {
        if view_subset(&r.identity, &allowed_reads, facts) != TriBool::True {
            return Err(Error::new(
                ErrorKind::OutcomeFootprintExceeded,
                r.provenance.source,
                format!(
                    "function `{fn_name}` reads `{}` which is not permitted by its declared `outcomes`{arm_desc}",
                    r.provenance.description
                ),
            )
            .with_note(contract_source, format!("declared `outcomes`{arm_desc} here")));
        }
    }

    let allowed_writes = ViewIdentity::union(allowed.writes.iter().map(|v| v.identity.clone()));
    for w in &actual.writes {
        if view_subset(&w.identity, &allowed_writes, facts) != TriBool::True {
            return Err(Error::new(
                ErrorKind::OutcomeFootprintExceeded,
                w.provenance.source,
                format!(
                    "function `{fn_name}` writes `{}` which is not permitted by its declared `outcomes`{arm_desc}",
                    w.provenance.description
                ),
            )
            .with_note(contract_source, format!("declared `outcomes`{arm_desc} here")));
        }
    }

    let allowed_kills = ViewIdentity::union(allowed.kills.iter().map(|v| v.identity.clone()));
    for k in &actual.kills {
        if view_subset(&k.identity, &allowed_kills, facts) != TriBool::True {
            return Err(Error::new(
                ErrorKind::OutcomeFootprintExceeded,
                k.provenance.source,
                format!(
                    "function `{fn_name}` kills `{}` which is not permitted by its declared `outcomes`{arm_desc}",
                    k.provenance.description
                ),
            )
            .with_note(contract_source, format!("declared `outcomes`{arm_desc} here")));
        }
    }

    let allowed_moves = ViewIdentity::union(allowed.moves.iter().map(|v| v.identity.clone()));
    for m in &actual.moves {
        if view_subset(&m.identity, &allowed_moves, facts) != TriBool::True {
            return Err(Error::new(
                ErrorKind::OutcomeFootprintExceeded,
                m.provenance.source,
                format!(
                    "function `{fn_name}` moves `{}` which is not permitted by its declared `outcomes`{arm_desc}",
                    m.provenance.description
                ),
            )
            .with_note(contract_source, format!("declared `outcomes`{arm_desc} here")));
        }
    }

    for (holder, target) in &actual.connects {
        let allowed_targets = ViewIdentity::union(
            allowed
                .connects
                .iter()
                .filter(|(ah, _)| view_subset(&holder.identity, &ah.identity, facts) == TriBool::True)
                .map(|(_, at)| at.identity.clone()),
        );
        if view_subset(&target.identity, &allowed_targets, facts) != TriBool::True {
            return Err(Error::new(
                ErrorKind::OutcomeFootprintExceeded,
                holder.provenance.source,
                format!(
                    "function `{fn_name}` connects `{}` -> `{}` which is not permitted by its declared `outcomes`{arm_desc}",
                    holder.provenance.description, target.provenance.description
                ),
            )
            .with_note(contract_source, format!("declared `outcomes`{arm_desc} here")));
        }
    }

    if actual.has_system && !allowed.has_system {
        let offending = actual
            .system_sources
            .first()
            .copied()
            .unwrap_or(contract_source);
        return Err(Error::new(
            ErrorKind::OutcomeFootprintExceeded,
            offending,
            format!(
                "function `{fn_name}` performs a `system()` effect (including implicit `Drop` cleanup) not permitted by its declared `outcomes`{arm_desc}"
            ),
        )
        .with_note(contract_source, format!("declared `outcomes`{arm_desc} here")));
    }

    Ok(())
}

fn check_pure_no_external_mutation(
    actual: &EffectFootprint,
    _empty: &EffectFootprint,
    fn_name: &str,
    fn_source: SourceRange,
) -> Result<(), Error> {
    if let Some(w) = actual.writes.first() {
        return Err(Error::new(
            ErrorKind::OutcomeFootprintExceeded,
            w.provenance.source,
            format!(
                "pure function `{fn_name}` writes external memory `{}` (violates P4 contract)",
                w.provenance.description
            ),
        )
        .with_note(fn_source, "function declared `pure` here"));
    }
    if let Some(k) = actual.kills.first() {
        return Err(Error::new(
            ErrorKind::OutcomeFootprintExceeded,
            k.provenance.source,
            format!(
                "pure function `{fn_name}` kills external resource `{}` (violates P4 contract)",
                k.provenance.description
            ),
        )
        .with_note(fn_source, "function declared `pure` here"));
    }
    if actual.has_system {
        let offending = actual.system_sources.first().copied().unwrap_or(fn_source);
        return Err(Error::new(
            ErrorKind::OutcomeFootprintExceeded,
            offending,
            format!(
                "pure function `{fn_name}` performs a `system()` effect (violates P4 contract)"
            ),
        )
        .with_note(fn_source, "function declared `pure` here"));
    }
    Ok(())
}

struct PackageSurfaceNames<'a>(&'a Package);

impl nir::surface_fmt::SurfaceNames for PackageSurfaceNames<'_> {
    fn declaration_name(&self, id: DeclarationId) -> Option<String> {
        if let Some(p) = self.0.declaration_paths.get(&id) {
            return Some(p.name.clone());
        }
        if let Some(s) = self.0.structs.iter().find(|s| s.declaration == id) {
            return Some(s.name.clone());
        }
        if let Some(e) = self.0.enums.iter().find(|e| e.declaration == id) {
            return Some(e.name.clone());
        }
        if let Some(t) = self.0.traits.iter().find(|t| t.declaration == id) {
            return Some(t.name.clone());
        }
        if let Some(n) = self.0.newtypes.iter().find(|n| n.declaration == id) {
            return Some(n.name.clone());
        }
        None
    }
}

/// Compute an actionable fix-it suggestion from the function body's inferred
/// return dependencies (e.g., `consider annotating the return type with -> &a &b ...`).
fn format_reachability_fix_it(
    package: &Package,
    entry_state: &TwoGraphState,
    return_deps: &[DepEdge],
    signature: &Term,
) -> String {
    let mut qualifiers = Vec::new();
    for dep in return_deps {
        if is_constant_view(&dep.target) {
            continue;
        }
        let spelling =
            format_view_for_fix_it(entry_state, &dep.target, &dep.provenance.description);
        if !qualifiers.contains(&spelling) {
            qualifiers.push(spelling);
        }
    }
    let prefix = qualifiers
        .iter()
        .map(|q| format!("&{q}"))
        .collect::<Vec<_>>()
        .join(" ");
    let names = PackageSurfaceNames(package);
    let ret_ty = match signature.callable_signature() {
        Term::Function { result, .. } => nir::surface_fmt::fmt_term(result, &names),
        other => nir::surface_fmt::fmt_term(other, &names),
    };
    if prefix.is_empty() {
        format!("add explicit `&...` reachability qualifiers to the return type `{ret_ty}`")
    } else {
        format!("consider annotating the return type with `-> {prefix} {ret_ty}`")
    }
}

fn format_view_for_fix_it(
    entry_state: &TwoGraphState,
    identity: &ViewIdentity,
    fallback: &str,
) -> String {
    match identity {
        ViewIdentity::Grounded { instance, .. } => match instance {
            ResourceInstanceId::ParamPointee { param, deref_depth } => {
                let base = entry_state
                    .param_labels
                    .get(param)
                    .cloned()
                    .unwrap_or_else(|| format!("arg{param}"));
                if *deref_depth <= 1 {
                    base
                } else {
                    let mut s = base;
                    for _ in 1..*deref_depth {
                        s.push_str(".*");
                    }
                    s
                }
            }
            ResourceInstanceId::ParamOwnedHeap { param, .. } => {
                let base = entry_state
                    .param_labels
                    .get(param)
                    .cloned()
                    .unwrap_or_else(|| format!("arg{param}"));
                format!("{base}.buffer()")
            }
            ResourceInstanceId::ParamSlot(param) => {
                let base = entry_state
                    .param_labels
                    .get(param)
                    .cloned()
                    .unwrap_or_else(|| format!("arg{param}"));
                format!("{base}'cell")
            }
            _ => fallback.to_string(),
        },
        _ => fallback.to_string(),
    }
}

/// Check that every trait `impl` method conforms to its trait's `outcomes` and
/// `&r T` return reachability contract (`ErrorKind::TraitContractViolation` — E7308).
fn verify_trait_impl_conformance(
    package: &Package,
    oracle: &PackageOracle<'_>,
    verified_packages: &BTreeSet<u64>,
    limits: &mut Limits,
) -> Result<(), Error> {
    let mut items: Vec<(
        &nir::program::Implementation,
        &nir::program::Trait,
        &MethodContract,
        &Function,
    )> = Vec::new();
    for imp in &package.implementations {
        if verified_packages.contains(&imp.declaration.package) {
            continue;
        }
        let Some(interface) = imp.interface else {
            continue;
        };
        let Some(tr) = oracle.traits_by_id.get(&interface).copied() else {
            continue;
        };
        for (method_name, body_decl) in &imp.methods {
            let Some(trait_method) = tr.methods.iter().find(|m| m.name == *method_name) else {
                continue;
            };
            if trait_method.default == Some(*body_decl) || trait_method.is_spec {
                continue;
            }
            let Some(impl_fn) = oracle.functions_by_id.get(body_decl).copied() else {
                continue;
            };
            if impl_fn.phase != FunctionPhase::Runtime {
                continue;
            }
            if trait_method.program.outcomes.is_none() && impl_fn.result_reachability.is_empty() {
                continue;
            }
            items.push((imp, tr, trait_method, impl_fn));
        }
    }

    if items.is_empty() {
        return Ok(());
    }

    let jobs = crate::default_parallel_jobs();
    let use_parallel = jobs > 1 && items.len() >= 16 && limits.arithmetic.steps >= 500_000;
    if !use_parallel {
        let worker_oracle = WorkerOracle::new(oracle);
        for (imp, tr, trait_method, impl_fn) in items {
            verify_single_trait_impl_method(
                package,
                &worker_oracle,
                imp,
                tr,
                trait_method,
                impl_fn,
                limits,
            )?;
        }
        return Ok(());
    }

    let worker_count = jobs.min(items.len());
    let cursor = AtomicUsize::new(0);
    let total_spent = AtomicUsize::new(0);
    let errors: Mutex<Vec<(usize, Error)>> = Mutex::new(Vec::new());
    let initial_steps = limits.arithmetic.steps;
    let max_limbs = limits.arithmetic.max_limbs;
    let max_terms = limits.max_terms;
    let items_ref = &items;

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let cursor = &cursor;
            let total_spent = &total_spent;
            let errors = &errors;
            std::thread::Builder::new()
                .name("luna-mem-effects-impl".into())
                .stack_size(16 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let worker_oracle = WorkerOracle::new(oracle);
                    let mut local_limits = Limits {
                        arithmetic: comptime_runtime::Budget {
                            steps: initial_steps,
                            max_limbs,
                        },
                        max_terms,
                    };
                    let mut local_errors = Vec::new();
                    loop {
                        let idx = cursor.fetch_add(1, Ordering::Relaxed);
                        if idx >= items_ref.len() {
                            break;
                        }
                        let (imp, tr, trait_method, impl_fn) = items_ref[idx];
                        if let Err(err) = verify_single_trait_impl_method(
                            package,
                            &worker_oracle,
                            imp,
                            tr,
                            trait_method,
                            impl_fn,
                            &mut local_limits,
                        ) {
                            local_errors.push((idx, err));
                        }
                    }
                    let spent = initial_steps.saturating_sub(local_limits.arithmetic.steps);
                    total_spent.fetch_add(spent, Ordering::Relaxed);
                    if !local_errors.is_empty() {
                        errors
                            .lock()
                            .expect("memory_effects impl errors lock poisoned")
                            .extend(local_errors);
                    }
                })
                .expect("failed to spawn memory_effects impl conformance worker");
        }
    });

    let spent = total_spent.load(Ordering::Relaxed);
    limits.arithmetic.steps = limits.arithmetic.steps.saturating_sub(spent);

    let mut collected = errors
        .into_inner()
        .expect("memory_effects impl errors lock poisoned");
    if !collected.is_empty() {
        collected.sort_by_key(|(idx, _)| *idx);
        return Err(collected.into_iter().next().unwrap().1);
    }
    Ok(())
}

fn verify_single_trait_impl_method(
    package: &Package,
    worker_oracle: &WorkerOracle<'_, '_>,
    imp: &nir::program::Implementation,
    tr: &nir::program::Trait,
    trait_method: &MethodContract,
    impl_fn: &Function,
    limits: &mut Limits,
) -> Result<(), Error> {
    let oracle = worker_oracle.shared;
    let analyzer = Analyzer::with_index(
        package,
        &oracle.analyzer_index,
        worker_oracle,
        impl_fn.declaration.package,
    )
    .with_active_impl(imp, tr.self_parameter);
    let (entry_state, _) = analyzer.build_entry_state(impl_fn, limits)?;
    // Map trait parameter bindings onto impl parameter locals in a snapshot state.
    let mut trait_state = entry_state.clone();
    for (&trait_param, &impl_param) in trait_method
        .parameter_bindings
        .iter()
        .zip(&impl_fn.parameters)
    {
        if let Some(views) = entry_state.local_views.get(&impl_param) {
            trait_state.local_views.insert(trait_param, views.clone());
        }
        if let Some(&p_idx) = entry_state.param_by_local.get(&impl_param) {
            trait_state.param_by_local.insert(trait_param, p_idx);
        }
    }

    // 1. Outcomes conformance: if trait specifies `outcomes` (unconditional or
    //    conditional), impl's explicit `outcomes` (unconditional or conditional)
    //    OR its actual analyzed body footprint (when `outcomes` is omitted on a
    //    non-`pure` impl) must be `<=` the trait's `outcomes`!
    if let Some(trait_outcomes) = &trait_method.program.outcomes {
        let check_impl_against_trait_bound = |impl_state: &TwoGraphState,
                                              trait_allowed: &EffectFootprint,
                                              trait_src: SourceRange,
                                              case_label: Option<&str>,
                                              limits: &mut Limits|
         -> Result<(), Error> {
            let map_err = |impl_src: SourceRange, inner: Error| {
                Error::new(
                    ErrorKind::TraitContractViolation,
                    impl_src,
                    format!(
                        "impl method `{}` violates trait `{}.{}` `outcomes` contract: {}",
                        impl_fn.name, tr.name, trait_method.name, inner.message
                    ),
                )
                .with_note(trait_src, "trait `outcomes` declared here")
            };
            match &impl_fn.outcomes {
                Some(OutcomeContract::Unconditional {
                    effect: impl_eff,
                    source: impl_src,
                }) => {
                    let impl_declared =
                        analyzer.eval_effect_expr(impl_state, impl_eff, limits, 0)?;
                    check_footprint_within_bound(
                        &impl_declared,
                        trait_allowed,
                        &impl_state.facts,
                        &impl_fn.name,
                        case_label,
                        trait_src,
                    )
                    .map_err(|inner| map_err(*impl_src, inner))?;
                }
                Some(OutcomeContract::Conditional {
                    cases: impl_cases,
                    source: impl_src,
                }) => {
                    for impl_case in impl_cases {
                        let verdict = match &impl_case.condition {
                            Some(cond) => {
                                analyzer.eval_bool_condition(impl_state, cond, limits, 0)?
                            }
                            None => TriBool::True,
                        };
                        if verdict == TriBool::False {
                            continue;
                        }
                        let mut sub_state = impl_state.clone();
                        if let Some(cond) = &impl_case.condition {
                            let mut ignored = Vec::new();
                            analyzer.assume_predicate(
                                &mut sub_state,
                                cond,
                                true,
                                &mut ignored,
                                limits,
                                0,
                            )?;
                        }
                        let impl_declared = analyzer.eval_effect_expr(
                            &sub_state,
                            &impl_case.effect,
                            limits,
                            0,
                        )?;
                        check_footprint_within_bound(
                            &impl_declared,
                            trait_allowed,
                            &sub_state.facts,
                            &impl_fn.name,
                            impl_case.label.as_deref().or(case_label),
                            trait_src,
                        )
                        .map_err(|inner| map_err(*impl_src, inner))?;
                    }
                }
                None => {
                    if !impl_fn.pure {
                        let actual_footprint = oracle
                            .summary_of(impl_fn.declaration)
                            .map(|s| s.footprint.clone())
                            .unwrap_or_else(|| {
                                let mut conservative = EffectFootprint::default();
                                conservative.record_system(impl_fn.source);
                                conservative
                            });
                        check_footprint_within_bound(
                            &actual_footprint,
                            trait_allowed,
                            &impl_state.facts,
                            &impl_fn.name,
                            case_label,
                            trait_src,
                        )
                        .map_err(|inner| map_err(impl_fn.source, inner))?;
                    }
                }
            }
            Ok(())
        };

        match trait_outcomes {
            OutcomeContract::Unconditional {
                effect: trait_eff,
                source: trait_src,
            } => {
                let trait_allowed =
                    analyzer.eval_effect_expr(&trait_state, trait_eff, limits, 0)?;
                check_impl_against_trait_bound(
                    &entry_state,
                    &trait_allowed,
                    *trait_src,
                    None,
                    limits,
                )?;
            }
            OutcomeContract::Conditional {
                cases: trait_cases,
                source: trait_src,
            } => {
                for trait_case in trait_cases {
                    let mut case_trait_state = trait_state.clone();
                    let mut case_impl_state = entry_state.clone();
                    if let Some(cond) = &trait_case.condition {
                        let mut ignored = Vec::new();
                        analyzer.assume_predicate(
                            &mut case_trait_state,
                            cond,
                            true,
                            &mut ignored,
                            limits,
                            0,
                        )?;
                        for (a, b) in &case_trait_state.facts.separated_pairs {
                            case_impl_state.facts.add_separated(a.clone(), b.clone());
                        }
                        for rel in &case_trait_state.facts.int_relations {
                            case_impl_state.facts.add_relation(rel.clone());
                        }
                    }
                    let trait_allowed = analyzer.eval_effect_expr(
                        &case_trait_state,
                        &trait_case.effect,
                        limits,
                        0,
                    )?;
                    check_impl_against_trait_bound(
                        &case_impl_state,
                        &trait_allowed,
                        *trait_src,
                        trait_case.label.as_deref(),
                        limits,
                    )?;
                }
            }
        }
    }

    // 2. Reachability conformance: impl's declared `&r T` must be `<=` trait's `&r T`.
    if !impl_fn.result_reachability.is_empty() {
        let mut trait_views = Vec::new();
        for t in &trait_method.program.result_reachability {
            trait_views.push(analyzer.eval_view_expr(&trait_state, &t.view, limits, 0)?);
        }
        let trait_union = ViewIdentity::union(trait_views.iter().map(|v| v.identity.clone()));
        for impl_t in &impl_fn.result_reachability {
            let impl_view = analyzer.eval_view_expr(&entry_state, &impl_t.view, limits, 0)?;
            if is_constant_view(&impl_view.identity) {
                continue;
            }
            if view_subset(&impl_view.identity, &trait_union, &entry_state.facts) != TriBool::True {
                return Err(Error::new(
                    ErrorKind::TraitContractViolation,
                    impl_t.source,
                    format!(
                        "impl method `{}` declares return reachability `{}` exceeding trait `{}.{}` contract",
                        impl_fn.name,
                        impl_view.provenance.description,
                        tr.name,
                        trait_method.name
                    ),
                )
                .with_note(trait_method.source, "trait method signature declared here"));
            }
        }
    }
    Ok(())
}

/// Derive exported `spec fn` view containment relationships inside the package
/// (e.g., `at_view ⊆ buffer`, `sub_view ⊆ buffer`) by unfolding inside the
/// defining package so cross-package callers can reason symbolically.
fn derive_spec_view_containments(
    package: &Package,
    oracle: &PackageOracle<'_>,
    limits: &mut Limits,
) -> Result<BTreeSet<ExportedViewContainment>, Error> {
    let mut out = BTreeSet::new();
    let spec_view_fns: Vec<&Function> = package
        .functions
        .iter()
        .filter(|f| {
            package.safety_contracts.is_spec(f.declaration)
                && matches!(
                    f.signature.callable_signature(),
                    Term::Function { result, .. } if matches!(result.as_ref(), Term::Primitive(nir::Primitive::MemoryView))
                )
        })
        .collect();
    if spec_view_fns.len() < 2 {
        return Ok(out);
    }
    let worker_oracle = WorkerOracle::new(oracle);
    let mut evaluated: Vec<(DeclarationId, ViewRecord)> = Vec::new();
    for f in &spec_view_fns {
        let analyzer = Analyzer::with_index(
            package,
            &oracle.analyzer_index,
            &worker_oracle,
            f.declaration.package,
        );
        let (state, _) = analyzer.build_entry_state(f, limits)?;
        match analyzer.eval_view_expr(&state, &f.body, limits, 0) {
            Ok(view) => evaluated.push((f.declaration, view)),
            Err(err) if err.kind == ErrorKind::BudgetExceeded => return Err(err),
            Err(_) => {}
        }
    }
    let empty_facts = super::view_algebra::AlgebraFacts::default();
    for (id1, v1) in &evaluated {
        for (id2, v2) in &evaluated {
            if id1 == id2 {
                continue;
            }
            if view_subset(&v1.identity, &v2.identity, &empty_facts) == TriBool::True {
                out.insert(ExportedViewContainment {
                    sub_spec: *id1,
                    sup_spec: *id2,
                });
            }
        }
    }
    Ok(out)
}
